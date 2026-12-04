//! Follows the newest hourly file under one node output directory and hands
//! out whole lines, each stamped when the `read` that completed it returned.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use hl_capture::{hourly_key, newest_hourly_file, LineSink, LineSplitter};

/// Read buffer: 256 KiB, larger than almost every line the node writes.
const BUF: usize = 256 * 1024;

/// Most `read` calls one [`Follower::poll`] makes, so one busy file cannot
/// starve the other directory.
const MAX_READS_PER_POLL: usize = 16;

#[derive(Debug)]
struct Current {
    file: File,
    key: (u32, u8),
    path: PathBuf,
}

/// Follows `{root}/.../{YYYYMMDD}/{H}` files, newest by date and hour.
#[derive(Debug)]
pub struct Follower {
    root: PathBuf,
    current: Option<Current>,
    splitter: LineSplitter,
    buf: Vec<u8>,
    /// False until the first look for a file has been made.
    looked: bool,
    from_start: bool,
    rotations: u64,
    reads: u64,
    abandoned: u64,
}

impl Follower {
    /// A follower over `root`. The file that exists at the first
    /// [`Self::rescan`] is read from its end (history is not live data)
    /// unless `from_start`; every file found later is read from its start.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, from_start: bool) -> Self {
        Self {
            root: root.into(),
            current: None,
            splitter: LineSplitter::with_max_line(16 * 1024 * 1024),
            buf: vec![0; BUF],
            looked: false,
            from_start,
            rotations: 0,
            reads: 0,
            abandoned: 0,
        }
    }

    /// Walks the directory for a newer hourly file and switches to it. The
    /// old file is read to its end first, so nothing the node wrote before
    /// the switch is lost. This is a directory walk: call it when idle, not
    /// per poll. Returns whether it switched.
    pub fn rescan<S: LineSink + ?Sized>(
        &mut self,
        clock: &mut dyn FnMut() -> u64,
        sink: &mut S,
    ) -> std::io::Result<bool> {
        let first = !std::mem::replace(&mut self.looked, true);
        let Some(path) = newest_hourly_file(&self.root)? else {
            return Ok(false);
        };
        let Some(key) = hourly_key(&path) else {
            return Ok(false);
        };
        if self.current.as_ref().is_some_and(|c| key <= c.key) {
            return Ok(false);
        }
        // Finish the old file before leaving it.
        while self.poll(clock, sink)? > 0 {}
        if self.splitter.clear() {
            self.abandoned += 1;
        }
        let mut file = File::open(&path)?;
        let position = if first && !self.from_start {
            file.seek(SeekFrom::End(0))?
        } else {
            0
        };
        self.splitter.set_position(position);
        if self.current.is_some() {
            self.rotations += 1;
        }
        self.current = Some(Current { file, key, path });
        Ok(true)
    }

    /// Reads what the current file has now and hands each complete line to
    /// `sink`. `clock` is called once right after each `read` that returned
    /// data, before the data is looked at. Returns the bytes read; 0 means
    /// the reader is at the end of the file (or has no file yet).
    pub fn poll<S: LineSink + ?Sized>(
        &mut self,
        clock: &mut dyn FnMut() -> u64,
        sink: &mut S,
    ) -> std::io::Result<usize> {
        let Some(current) = self.current.as_mut() else {
            return Ok(0);
        };
        let mut total = 0;
        for _ in 0..MAX_READS_PER_POLL {
            let n = match current.file.read(&mut self.buf) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if n == 0 {
                break;
            }
            let stamp = clock();
            self.reads += 1;
            total += n;
            self.splitter
                .push(self.buf.get(..n).unwrap_or_default(), stamp, sink);
            if n < self.buf.len() {
                // A short read of a regular file ended at its current end.
                break;
            }
        }
        Ok(total)
    }

    /// The file being read, if any.
    #[must_use]
    pub fn current_file(&self) -> Option<&Path> {
        self.current.as_ref().map(|c| c.path.as_path())
    }

    /// Switches to a newer hourly file so far.
    #[must_use]
    pub fn rotations(&self) -> u64 {
        self.rotations
    }

    /// `read` calls that returned data.
    #[must_use]
    pub fn reads(&self) -> u64 {
        self.reads
    }

    /// Unfinished last lines left behind at a switch.
    #[must_use]
    pub fn abandoned_lines(&self) -> u64 {
        self.abandoned
    }

    /// Lines dropped for being longer than 16 MiB.
    #[must_use]
    pub fn oversized_lines(&self) -> u64 {
        self.splitter.oversized()
    }
}
