//! Looking for a newer hourly file, off the reader thread.
//!
//! The look is a directory walk, and a thread that walks cannot read. So the
//! walk runs on the writer thread ([`Scout`]) and the reader only takes what
//! it found ([`Arrivals`]): one wait-free pop from a one-slot ring when the
//! file it follows is at its end. The scout opens the file too, so the
//! reader's side of a rotation makes no directory or `open` call.
//!
//! The scout looks on a coarse timer, and at once when the reader asks
//! ([`NodeTailer::request_rescan`](crate::NodeTailer::request_rescan), an
//! atomic store). What it hands over is the oldest file newer than the last
//! one it handed over (at first: than the file the reader started on), so
//! every hour is read, in order, also when several appear between two looks.
//! While the slot is still full it hands over nothing; as soon as the reader
//! has taken that file, the scout looks again without waiting for its timer.
//!
//! Once the reader has a file to read, a look that fails (a directory it
//! cannot list, a file it cannot open) does not end the capture: it is
//! counted ([`Scout::look_errors`]), described ([`Scout::take_problem`]) and
//! tried again at the next look. After three failed looks in a row the scout
//! goes on with a later file that does open, and counts the ones it left out
//! ([`Scout::files_skipped`]): one unreadable hour must not cost every hour
//! after it. Files inside a directory that cannot be listed are unknown, so
//! they are not in that count: only the look errors tell of them.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::tail::{hourly_files_after, Key};

/// Longest gap between looks while the scout has found no file yet.
const NO_FILE: Duration = Duration::from_millis(10);

/// Failed looks in a row after which a file that cannot be opened, or a
/// directory that cannot be listed, no longer holds back later files.
const GIVE_UP: u32 = 3;

/// [`Shared::start`] before the reader's first poll.
const NOT_STARTED: u64 = 0;
/// [`Shared::start`] when the reader's first poll found no file. Any other
/// value is `date * 100 + hour` of the file it found plus [`KEY_BASE`].
const NO_START_FILE: u64 = 1;
const KEY_BASE: u64 = 2;

/// An hourly file the scout found and opened.
#[derive(Debug)]
pub(crate) struct Found {
    pub(crate) path: PathBuf,
    pub(crate) key: Key,
    pub(crate) file: File,
}

/// What the two ends share: how many looks the reader has asked for, the
/// request count the scout's latest finished look had seen, and the file the
/// reader started on.
#[derive(Debug, Default)]
struct Shared {
    asked: AtomicU64,
    answered: AtomicU64,
    start: AtomicU64,
}

/// The walking end: lives on the writer thread.
#[derive(Debug)]
pub struct Scout {
    root: PathBuf,
    tx: rtrb::Producer<Found>,
    shared: Arc<Shared>,
    /// Key of the last file handed over, or of the file the reader started
    /// on: everything up to it is done with.
    last: Option<Key>,
    /// A newer file is known to wait for the slot.
    behind: bool,
    /// Looks in a row that failed.
    failed: u32,
    look_errors: u64,
    files_skipped: u64,
    /// The last failure, until a look succeeds.
    problem: Option<String>,
    problem_is_new: bool,
    every: Duration,
    next: Option<Instant>,
    answered: u64,
    looks: u64,
}

/// The reader's end: takes the files the [`Scout`] found.
#[derive(Debug)]
pub struct Arrivals {
    rx: rtrb::Consumer<Found>,
    shared: Arc<Shared>,
    asked: u64,
}

/// A scout over `root` that looks every `every` (every 10 ms at most until
/// it has found a first file) and whenever asked, and the reader's end to
/// give to [`NodeTailer::with_scout`](crate::NodeTailer::with_scout).
#[must_use]
pub fn scout(root: impl Into<PathBuf>, every: Duration) -> (Scout, Arrivals) {
    let (tx, rx) = rtrb::RingBuffer::new(1);
    let shared = Arc::new(Shared::default());
    (
        Scout {
            root: root.into(),
            tx,
            shared: Arc::clone(&shared),
            last: None,
            behind: false,
            failed: 0,
            look_errors: 0,
            files_skipped: 0,
            problem: None,
            problem_is_new: false,
            every,
            next: None,
            answered: 0,
            looks: 0,
        },
        Arrivals {
            rx,
            shared,
            asked: 0,
        },
    )
}

impl Scout {
    /// Looks if the reader asked since the last look, the timer is due, or
    /// a file that waited for the slot can go now. Returns whether it looked.
    /// Otherwise one atomic load (two while a file waits).
    ///
    /// An error is returned only while the reader has no file to read; after
    /// that see [`Self::look_errors`].
    pub fn tick(&mut self, now: Instant) -> std::io::Result<bool> {
        let asked = self.shared.asked.load(Ordering::Acquire);
        let due = self.next.is_none_or(|at| now >= at) || (self.behind && !self.tx.is_full());
        if asked == self.answered && !due {
            return Ok(false);
        }
        let looked = self.look();
        // After the hand-over, so a reader that sees the answer also sees
        // the file in the slot.
        self.answered = asked;
        self.shared.answered.store(asked, Ordering::Release);
        let every = if self.last.is_some() {
            self.every
        } else {
            self.every.min(NO_FILE)
        };
        self.next = now.checked_add(every);
        looked.map(|()| true)
    }

    /// Walks the directory once and hands the reader the oldest file newer
    /// than the last one, if the slot is free. Before the reader's first
    /// poll it does nothing: what is history is not known yet.
    pub fn look(&mut self) -> std::io::Result<()> {
        if self.last.is_none() {
            match self.shared.start.load(Ordering::Acquire) {
                NOT_STARTED => return Ok(()),
                NO_START_FILE => {}
                n => {
                    let n = n - KEY_BASE;
                    self.last = u32::try_from(n / 100).ok().zip(u8::try_from(n % 100).ok());
                }
            }
        }
        self.looks += 1;
        self.behind = false;
        let (files, unread) = hourly_files_after(&self.root, self.last);
        let mut ok = true;
        if let Some((dir, e)) = unread {
            ok = false;
            // Files may be hidden in there: later ones wait a few looks.
            if self.fail(&dir, e)? {
                return Ok(());
            }
        }
        if self.tx.is_full() {
            // The reader has not taken the last one yet: that one stays
            // queued and these are found again once it has.
            self.behind = !files.is_empty();
            return Ok(());
        }
        let count = files.len();
        for (i, (key, path)) in files.into_iter().enumerate() {
            match File::open(&path) {
                Ok(file) => {
                    if self.tx.push(Found { path, key, file }).is_ok() {
                        self.last = Some(key);
                        self.behind = i + 1 < count;
                        self.files_skipped += u64::try_from(i).unwrap_or(u64::MAX);
                    }
                    break;
                }
                Err(e) => {
                    // One look counts as one failure, however many files.
                    let wait = if ok {
                        self.fail(&path, e)?
                    } else {
                        self.failed < GIVE_UP
                    };
                    ok = false;
                    if wait {
                        return Ok(());
                    }
                }
            }
        }
        if ok {
            self.failed = 0;
            self.problem = None;
        }
        Ok(())
    }

    /// Takes note of a failed look. Returns whether later files should still
    /// wait for what failed, or the error itself while the reader has no
    /// file to read: then there is no capture to keep alive.
    fn fail(&mut self, path: &Path, e: std::io::Error) -> std::io::Result<bool> {
        if self.last.is_none() && e.kind() != std::io::ErrorKind::NotFound {
            return Err(e);
        }
        self.look_errors += 1;
        self.failed = self.failed.saturating_add(1);
        let problem = format!("{}: {e}", path.display());
        if self.problem.as_ref() != Some(&problem) {
            self.problem = Some(problem);
            self.problem_is_new = true;
        }
        Ok(self.failed < GIVE_UP)
    }

    /// What the latest look failed on, once per problem: the same failure
    /// again at the next look is only counted.
    pub fn take_problem(&mut self) -> Option<&str> {
        if !std::mem::take(&mut self.problem_is_new) {
            return None;
        }
        self.problem.as_deref()
    }

    /// Looks that failed while the reader had a file to read.
    #[must_use]
    pub fn look_errors(&self) -> u64 {
        self.look_errors
    }

    /// Newer files left out because they could not be opened.
    #[must_use]
    pub fn files_skipped(&self) -> u64 {
        self.files_skipped
    }

    /// Directory walks so far.
    #[must_use]
    pub fn looks(&self) -> u64 {
        self.looks
    }

    /// The directory searched.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Arrivals {
    /// Tells the scout which file the reader's first poll found.
    pub(crate) fn started(&self, key: Option<Key>) {
        let start = key.map_or(NO_START_FILE, |(date, hour)| {
            u64::from(date) * 100 + u64::from(hour) + KEY_BASE
        });
        self.shared.start.store(start, Ordering::Release);
    }

    /// Asks the scout to look now. One atomic store.
    pub(crate) fn ask(&mut self) {
        self.asked = self.asked.wrapping_add(1);
        self.shared.asked.store(self.asked, Ordering::Release);
    }

    /// True while a look that was asked for has not finished. One atomic
    /// load.
    pub(crate) fn pending(&self) -> bool {
        self.shared.answered.load(Ordering::Acquire) != self.asked
    }

    /// The next file the scout found, if any. Wait-free.
    pub(crate) fn pop(&mut self) -> Option<Found> {
        self.rx.pop().ok()
    }
}
