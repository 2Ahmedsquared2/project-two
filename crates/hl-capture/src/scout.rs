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
//! counted ([`Scout::look_errors`]), described ([`Scout::take_problems`]) and
//! tried again at the next look. After three failed tries in a row the scout
//! gives a directory or a file up: once it has no other to wait for, it goes
//! on with a later file that does open, and counts and names the ones it left
//! out ([`Scout::files_skipped`], [`Scout::take_skipped`]): one unreadable
//! hour must not cost every hour after it. Looks less than one
//! timer interval apart are one try, so a burst of directory events does not
//! use the tries up, and every directory and every file has its own three.
//! A directory that is listed again starts afresh; so that several failing in
//! turn do not hold later files back for ever, the ninth look in a row that
//! would wait for directories goes on instead.
//! Newer files not read when the capture ends are added to the skipped ones:
//! those the reader had not started by [`Scout::hand_back`], those still not
//! opened by [`Scout::finish`]. Files inside a directory that cannot be
//! listed are unknown, so they are not in that count: only the look errors
//! tell of them.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::tail::{hourly_files_after, Key};

/// Longest gap between looks while the scout has found no file yet.
const NO_FILE: Duration = Duration::from_millis(10);

/// Failed tries in a row after which a file that cannot be opened, or a
/// directory that cannot be listed, no longer holds back later files.
const GIVE_UP: u32 = 3;

/// Looks that may wait for directories before the next file is handed over
/// all the same. A directory that is listed again gets new tries, so without
/// this bound two that fail in turn would hold later files back for ever.
const GIVE_UP_WAITING: u32 = 3 * GIVE_UP;

/// Failed tries in a row, see [`GIVE_UP`] and [`GIVE_UP_WAITING`].
#[derive(Debug, Default)]
struct Tries {
    failed: u32,
    /// When the last one was counted.
    at: Option<Instant>,
}

impl Tries {
    /// Takes note of a failed look at `now`. It is a new try only `every`
    /// after the last one: the reader can ask for many looks at once.
    /// Returns whether later files should still wait, which is until the
    /// try number `give_up`.
    fn fail(&mut self, now: Instant, every: Duration, give_up: u32) -> bool {
        if self
            .at
            .is_none_or(|at| now.saturating_duration_since(at) >= every)
        {
            self.failed = self.failed.saturating_add(1);
            self.at = Some(now);
        }
        self.failed < give_up
    }
}

/// A directory or a file that looks keep failing on.
#[derive(Debug, Default)]
struct Fault {
    /// What the last failure was, `None` before the first.
    kind: Option<ErrorKind>,
    tries: Tries,
}

impl Fault {
    /// Takes note of a failed look, and describes it in `problems` unless
    /// the one before failed the same way. Returns whether later files should
    /// still wait.
    fn fail(
        &mut self,
        path: &Path,
        e: &std::io::Error,
        (now, every): (Instant, Duration),
        problems: &mut Vec<String>,
    ) -> bool {
        if self.kind.replace(e.kind()) != Some(e.kind()) {
            problems.push(format!("{}: {e}", path.display()));
        }
        self.tries.fail(now, every, GIVE_UP)
    }
}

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
    /// Every directory the latest look could not list, and no other.
    dirs: BTreeMap<PathBuf, Fault>,
    /// Looks in a row that held a file back for a directory, since the last
    /// one was handed over.
    waits: Tries,
    /// Every newer file seen and not handed over. A deleted one stays: its
    /// records are missing all the same.
    unopened: BTreeMap<(Key, PathBuf), Fault>,
    look_errors: u64,
    files_skipped: u64,
    /// For [`Self::take_problems`].
    problems: Vec<String>,
    /// For [`Self::take_skipped`].
    skipped: Vec<PathBuf>,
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
            dirs: BTreeMap::new(),
            waits: Tries::default(),
            unopened: BTreeMap::new(),
            look_errors: 0,
            files_skipped: 0,
            problems: Vec::new(),
            skipped: Vec::new(),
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
        let looked = self.look_at(now);
        // After the hand-over, so a reader that sees the answer also sees
        // the file in the slot.
        self.answered = asked;
        self.shared.answered.store(asked, Ordering::Release);
        self.next = now.checked_add(self.interval());
        looked.map(|()| true)
    }

    /// The timer: shorter until there is a file to read.
    fn interval(&self) -> Duration {
        if self.last.is_some() {
            self.every
        } else {
            self.every.min(NO_FILE)
        }
    }

    /// Walks the directory once and hands the reader the oldest file newer
    /// than the last one, if the slot is free. Before the reader's first
    /// poll it does nothing: what is history is not known yet.
    pub fn look(&mut self) -> std::io::Result<()> {
        self.look_at(Instant::now())
    }

    fn look_at(&mut self, now: Instant) -> std::io::Result<()> {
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
        for file in &files {
            if !self.unopened.contains_key(file) {
                self.unopened.insert(file.clone(), Fault::default());
            }
        }
        let at = (now, self.interval());
        // Whether something older still has tries left.
        let mut wait = false;
        let mut failed = false;
        // A directory that is listed again, or gone, starts afresh.
        let mut before = std::mem::take(&mut self.dirs);
        for (dir, e) in unread {
            let mut fault = before.remove(&dir).unwrap_or_default();
            wait |= fault.fail(&dir, &e, at, &mut self.problems);
            self.dirs.insert(dir, fault);
            if !failed {
                // One look is one failure, however many directories.
                self.count(e)?;
                failed = true;
            }
        }
        if !wait {
            self.waits = Tries::default();
        } else if files.is_empty() || self.waits.fail(now, at.1, GIVE_UP_WAITING) {
            // Files may be hidden in there: later ones wait a few looks.
            // With none to hold back, the look does not count as a wait.
            return Ok(());
        }
        // From here on only an older file can make a later one wait.
        wait = false;
        if self.tx.is_full() {
            // The reader has not taken the last one yet: that one stays
            // queued and these are found again once it has.
            self.behind = !files.is_empty();
            return Ok(());
        }
        let count = files.len();
        failed = false;
        for (i, entry) in files.into_iter().enumerate() {
            match File::open(&entry.1) {
                Ok(_) if wait => {
                    // Its turn comes after the older one.
                    self.unopened.insert(entry, Fault::default());
                    break;
                }
                Ok(file) => {
                    let later = self.unopened.split_off(&entry);
                    let older = std::mem::replace(&mut self.unopened, later);
                    self.skip(older.into_keys().map(|(_, path)| path));
                    let (key, path) = entry;
                    self.unopened.retain(|(k, _), _| *k > key);
                    if self.tx.push(Found { path, key, file }).is_ok() {
                        self.last = Some(key);
                        self.behind = i + 1 < count;
                        self.waits = Tries::default();
                    }
                    break;
                }
                Err(e) => {
                    if let Some(fault) = self.unopened.get_mut(&entry) {
                        wait |= fault.fail(&entry.1, &e, at, &mut self.problems);
                    }
                    if !failed {
                        // One look is one failure, however many files.
                        self.count(e)?;
                        failed = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// Counts a failure, or returns it while the reader has no file to read:
    /// then there is no capture to keep alive.
    fn count(&mut self, e: std::io::Error) -> std::io::Result<()> {
        if self.last.is_none() && e.kind() != ErrorKind::NotFound {
            return Err(e);
        }
        self.look_errors += 1;
        Ok(())
    }

    fn skip(&mut self, files: impl ExactSizeIterator<Item = PathBuf>) {
        self.files_skipped += u64::try_from(files.len()).unwrap_or(u64::MAX);
        self.skipped.extend(files);
    }

    /// The capture has ended and the reader never started on `files`, which
    /// [`NodeTailer::take_unstarted`](crate::NodeTailer::take_unstarted)
    /// gave: they are skipped ones. Call it before [`Self::finish`], whose
    /// files are newer.
    pub fn hand_back(&mut self, files: Vec<PathBuf>) {
        self.skip(files.into_iter());
    }

    /// The capture has ended: every newer file that was seen and never
    /// opened is now a skipped one.
    pub fn finish(&mut self) {
        let files = std::mem::take(&mut self.unopened);
        self.skip(files.into_keys().map(|(_, path)| path));
    }

    /// What looks failed on since the last call, each problem once: the same
    /// failure again at the next look is only counted.
    pub fn take_problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.problems)
    }

    /// The files skipped since the last call, oldest first.
    pub fn take_skipped(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.skipped)
    }

    /// Failures while the reader had a file to read: per look one for the
    /// directories and one for the files at most.
    #[must_use]
    pub fn look_errors(&self) -> u64 {
        self.look_errors
    }

    /// Newer files left out: they could not be opened, or, after
    /// [`Self::hand_back`] and [`Self::finish`], had not been started when
    /// the capture ended.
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
