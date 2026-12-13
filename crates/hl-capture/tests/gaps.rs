//! Holes a capture must not leave: hours skipped at a rotation, a run ended
//! by a newer file it cannot read, a first record glued to a partial line,
//! files hidden by a directory deleted during the walk.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hl_capture::{newest_hourly_file, scout, NodeTailer};
use hl_latency::Observation;

fn node_line(height: u64) -> String {
    format!(
        "{{\"local_time\":\"2026-11-19T08:00:00.071\",\"block_time\":\"2026-11-19T08:00:00.070\",\"block_number\":{height},\"events\":[]}}\n"
    )
}

fn hour(root: &Path, date: &str, hour: &str, body: &str) -> PathBuf {
    let dir = root.join("hourly").join(date);
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join(hour);
    fs::write(&p, body).unwrap();
    p
}

fn append(p: &Path, s: &str) {
    OpenOptions::new()
        .append(true)
        .open(p)
        .unwrap()
        .write_all(s.as_bytes())
        .unwrap();
}

fn heights(obs: &[Observation]) -> Vec<u64> {
    obs.iter().map(|o| o.block_number.unwrap()).collect()
}

/// No heights read.
#[cfg(unix)]
const NONE: [u64; 0] = [];

// ---- every hour is read, in order ---------------------------------------------

#[test]
fn a_tailer_reads_every_hour_that_appeared_since_its_last_look() {
    let t = tempfile::tempdir().unwrap();
    let old = hour(t.path(), "20261119", "8", "");
    let mut tail = NodeTailer::new(t.path());
    assert_eq!(tail.poll(&mut || 1).unwrap(), Vec::new());
    append(&old, &node_line(1));
    hour(
        t.path(),
        "20261119",
        "9",
        &(node_line(2) + node_line(3).as_str()),
    );
    hour(t.path(), "20261119", "10", &node_line(4));
    let mut got = Vec::new();
    for _ in 0..5 {
        got.extend(tail.poll(&mut || 1).unwrap());
    }
    assert_eq!(heights(&got), [1, 2, 3, 4]);
    let s = tail.stats();
    assert_eq!((s.rotations, s.height_gaps), (2, 0));
}

/// Runs the scout and the reader in turn for `steps` ms of made-up time.
/// The scout's timer is an hour, so only what it was asked for, or knows is
/// still waiting, makes it look.
fn step(scout: &mut hl_capture::Scout, tail: &mut NodeTailer, t0: Instant, steps: u64) -> Vec<u64> {
    let mut got: Vec<Observation> = Vec::new();
    for ms in 0..steps {
        scout.tick(t0 + Duration::from_millis(ms)).unwrap();
        tail.poll_into(&mut || 1, &mut got).unwrap();
    }
    heights(&got)
}

#[test]
fn the_scout_hands_over_every_hour_without_waiting_for_its_timer() {
    let t = tempfile::tempdir().unwrap();
    let old = hour(t.path(), "20261119", "22", "");
    let (mut scout, arrivals) = scout(t.path(), Duration::from_secs(3600));
    let mut tail = NodeTailer::with_scout(t.path(), 1 << 20, arrivals);
    tail.poll_into(&mut || 1, &mut Vec::new()).unwrap();
    let t0 = Instant::now();
    assert_eq!(step(&mut scout, &mut tail, t0, 1), Vec::<u64>::new());

    append(&old, &node_line(1));
    hour(t.path(), "20261119", "23", &node_line(2));
    hour(t.path(), "20261120", "0", &node_line(3));
    let last = hour(t.path(), "20261120", "1", &node_line(4));
    tail.request_rescan();
    assert_eq!(step(&mut scout, &mut tail, t0, 20), [1, 2, 3, 4]);
    assert_eq!(tail.current_file(), Some(last.as_path()));
    let s = tail.stats();
    assert_eq!((s.rotations, s.height_gaps), (3, 0));
    assert!(scout.looks() <= 5, "no walk once caught up");
}

/// Nothing existed at the first poll, so every file is an arrival.
#[test]
fn two_first_files_are_both_read() {
    let t = tempfile::tempdir().unwrap();
    let (mut scout, arrivals) = scout(t.path(), Duration::from_secs(3600));
    let mut tail = NodeTailer::with_scout(t.path(), 1 << 20, arrivals);
    tail.poll_into(&mut || 1, &mut Vec::new()).unwrap();
    hour(t.path(), "20261119", "8", &node_line(1));
    hour(t.path(), "20261119", "9", &node_line(2));
    assert_eq!(
        step(&mut scout, &mut tail, Instant::now(), 20),
        [1, 2],
        "both hours"
    );
}

/// Hours older than the file the reader started on are history: reading in
/// order must not bring them back.
#[test]
fn older_hours_at_the_start_stay_history() {
    let t = tempfile::tempdir().unwrap();
    hour(t.path(), "20261118", "23", &node_line(1));
    hour(t.path(), "20261119", "7", &node_line(2));
    hour(t.path(), "20261119", "8", &node_line(3));
    let (mut scout, arrivals) = scout(t.path(), Duration::from_secs(3600));
    // The writer thread can look before the reader's first poll.
    scout.tick(Instant::now()).unwrap();
    let mut tail = NodeTailer::with_scout(t.path(), 1 << 20, arrivals);
    tail.poll_into(&mut || 1, &mut Vec::new()).unwrap();
    hour(t.path(), "20261119", "9", &node_line(4));
    tail.request_rescan();
    assert_eq!(step(&mut scout, &mut tail, Instant::now(), 20), [4]);
    assert_eq!(tail.stats().rotations, 1);
}

/// An hour too big for one poll is finished by a later one. If the next hour
/// waits by then, the report of the first must still come out: its stamps are
/// late, and the report is what names them.
#[test]
fn every_switch_is_reported_when_the_next_hour_already_waits() {
    for with_scout in [true, false] {
        let t = tempfile::tempdir().unwrap();
        hour(t.path(), "20261119", "8", "");
        let (mut scout, arrivals) = scout(t.path(), Duration::from_secs(3600));
        let mut tail = if with_scout {
            NodeTailer::with_scout(t.path(), 1 << 20, arrivals)
        } else {
            NodeTailer::new(t.path())
        };
        tail.poll_into(&mut || 1, &mut Vec::new()).unwrap();
        let big: String = (1..=20_000).map(node_line).collect();
        assert!(big.len() > 1 << 20, "more than one poll reads");
        hour(t.path(), "20261119", "9", &big);
        hour(t.path(), "20261119", "10", &node_line(20_001));
        let mut got: Vec<Observation> = Vec::new();
        let mut reports = Vec::new();
        let t0 = Instant::now();
        for ms in 0..20 {
            scout.tick(t0 + Duration::from_millis(ms)).unwrap();
            tail.request_rescan();
            // As the binary does: the report is taken after every poll.
            tail.poll_into(&mut || 1, &mut got).unwrap();
            reports.extend(tail.take_switch().map(|s| {
                (
                    s.lines,
                    s.first_block_number.unwrap(),
                    s.last_block_number.unwrap(),
                )
            }));
        }
        assert_eq!(got.len(), 20_001);
        assert_eq!(
            reports,
            [(20_000, 1, 20_000), (1, 20_001, 20_001)],
            "with a scout: {with_scout}"
        );
        let reported: u64 = reports.iter().map(|r| r.0).sum();
        assert_eq!(tail.stats().post_rotation_lines, reported);
    }
}

#[cfg(unix)]
fn mode(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

/// Puts an hourly file nobody may open in place, in one step. `None` when
/// this user (root) can open it anyway.
#[cfg(unix)]
fn locked_hour(root: &Path, name: &str, body: &str) -> Option<PathBuf> {
    let staged = root.join("staged");
    fs::write(&staged, body).unwrap();
    mode(&staged, 0o000);
    if fs::File::open(&staged).is_ok() {
        return None;
    }
    let p = root.join("hourly").join("20261119").join(name);
    fs::rename(&staged, &p).unwrap();
    Some(p)
}

/// Puts a date directory nobody may list in place, in one step. `None` when
/// this user (root) can list it anyway.
#[cfg(unix)]
fn locked_date(root: &Path, date: &str) -> Option<PathBuf> {
    let staged = root.join(date);
    fs::create_dir(&staged).unwrap();
    // Renaming a directory needs write permission on it; reading it stays
    // refused.
    mode(&staged, 0o300);
    if fs::read_dir(&staged).is_ok() {
        return None;
    }
    let p = root.join("hourly").join(date);
    fs::rename(&staged, &p).unwrap();
    Some(p)
}

// ---- how long a file that cannot be read holds back later ones ----------------

#[cfg(unix)]
mod tries {
    use super::*;

    const EVERY: Duration = Duration::from_secs(1);

    /// A scout on a timer of one second of made-up time, with the reader on
    /// hour 8.
    struct Rig {
        dir: tempfile::TempDir,
        scout: hl_capture::Scout,
        tail: NodeTailer,
        now: Instant,
        got: Vec<Observation>,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            hour(dir.path(), "20261119", "8", "");
            let (scout, arrivals) = scout(dir.path(), EVERY);
            let mut tail = NodeTailer::with_scout(dir.path(), 1 << 20, arrivals);
            tail.poll_into(&mut || 1, &mut Vec::new()).unwrap();
            let mut rig = Self {
                dir,
                scout,
                tail,
                now: Instant::now(),
                got: Vec::new(),
            };
            rig.after(Duration::ZERO);
            rig
        }

        /// One tick and one poll, `wait` later. The heights read so far.
        fn after(&mut self, wait: Duration) -> Vec<u64> {
            self.now += wait;
            self.scout.tick(self.now).unwrap();
            self.tail.poll_into(&mut || 1, &mut self.got).unwrap();
            heights(&self.got)
        }
    }

    #[test]
    fn an_hour_after_a_skipped_one_gets_its_own_three_tries() {
        let mut r = Rig::new();
        if locked_hour(r.dir.path(), "9", &node_line(1)).is_none() {
            return;
        }
        hour(r.dir.path(), "20261119", "10", &node_line(2));
        let eleven = locked_hour(r.dir.path(), "11", &node_line(3)).unwrap();
        hour(r.dir.path(), "20261119", "12", &node_line(4));
        assert_eq!(r.after(EVERY), NONE);
        assert_eq!(r.after(EVERY), NONE);
        assert_eq!(r.after(EVERY), [2], "hour 9 is given up");
        // Hour 11 is out of reach for one look only.
        assert_eq!(r.after(Duration::from_millis(1)), [2]);
        mode(&eleven, 0o600);
        r.after(EVERY);
        assert_eq!(r.after(Duration::from_millis(1)), [2, 3, 4]);
        assert_eq!(r.scout.files_skipped(), 1);
    }

    /// Directory events make the reader ask for looks, many in a burst.
    #[test]
    fn looks_asked_for_in_a_burst_do_not_use_up_the_tries() {
        let mut r = Rig::new();
        let Some(nine) = locked_hour(r.dir.path(), "9", &node_line(1)) else {
            return;
        };
        hour(r.dir.path(), "20261119", "10", &node_line(2));
        for _ in 0..10 {
            r.tail.request_rescan();
            assert_eq!(r.after(Duration::from_micros(50)), NONE);
        }
        assert_eq!(r.scout.files_skipped(), 0);
        mode(&nine, 0o600);
        r.after(EVERY);
        assert_eq!(r.after(Duration::from_millis(1)), [1, 2]);
    }

    /// Events that never stop must not put off giving up for ever.
    #[test]
    fn a_steady_stream_of_asked_looks_still_gives_up_after_two_intervals() {
        let mut r = Rig::new();
        if locked_hour(r.dir.path(), "9", &node_line(1)).is_none() {
            return;
        }
        hour(r.dir.path(), "20261119", "10", &node_line(2));
        for _ in 0..21 {
            r.tail.request_rescan();
            r.after(EVERY / 10);
        }
        assert_eq!(heights(&r.got), [2]);
        assert_eq!(r.scout.files_skipped(), 1);
    }

    /// A directory that stays unreadable holds later hours back once, not
    /// each of them, and takes no try away from a file.
    #[test]
    fn an_unreadable_directory_and_an_unreadable_file_are_tried_apart() {
        let mut r = Rig::new();
        let Some(bad) = locked_date(r.dir.path(), "20261118") else {
            return;
        };
        hour(r.dir.path(), "20261119", "9", &node_line(1));
        assert_eq!(r.after(EVERY), NONE);
        assert_eq!(r.after(EVERY), NONE);
        assert_eq!(r.after(EVERY), [1]);
        hour(r.dir.path(), "20261119", "10", &node_line(2));
        assert_eq!(r.after(EVERY), [1, 2], "no second wait");
        let eleven = locked_hour(r.dir.path(), "11", &node_line(3)).unwrap();
        hour(r.dir.path(), "20261119", "12", &node_line(4));
        assert_eq!(r.after(EVERY), [1, 2], "hour 11 has tries left");
        mode(&eleven, 0o600);
        r.after(EVERY);
        assert_eq!(r.after(Duration::from_millis(1)), [1, 2, 3, 4]);
        assert_eq!(r.scout.files_skipped(), 0);
        mode(&bad, 0o700);
    }

    /// Seen, never opened, then gone: still a hole.
    #[test]
    fn an_unreadable_hour_that_is_deleted_still_counts_as_skipped() {
        let mut r = Rig::new();
        let Some(nine) = locked_hour(r.dir.path(), "9", &node_line(1)) else {
            return;
        };
        r.after(EVERY);
        fs::remove_file(nine).unwrap();
        hour(r.dir.path(), "20261119", "10", &node_line(2));
        assert_eq!(r.after(EVERY), [2]);
        assert_eq!(r.scout.files_skipped(), 1);
    }
}

// ---- a directory deleted during the walk --------------------------------------

/// A date directory that goes away while the walk is in it (old hours being
/// pruned) must not hide the files that exist.
#[test]
fn a_directory_deleted_during_the_walk_does_not_hide_the_other_files() {
    let t = tempfile::tempdir().unwrap();
    let kept = hour(t.path(), "20261119", "8", "");
    let hourly = t.path().join("hourly");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let hidden = std::thread::scope(|s| {
        for n in 0..4 {
            let dir = hourly.join(format!("2026111{n}"));
            let stop = &stop;
            s.spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    fs::create_dir(&dir).unwrap();
                    fs::remove_dir(&dir).unwrap();
                }
            });
        }
        let until = Instant::now() + Duration::from_secs(2);
        let mut hidden = None;
        let mut walks = 0_u64;
        while hidden.is_none() && Instant::now() < until {
            walks += 1;
            let found = newest_hourly_file(t.path());
            if !matches!(&found, Ok(Some(p)) if *p == kept) {
                hidden = Some((walks, found));
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        hidden
    });
    assert!(hidden.is_none(), "(walk, result): {hidden:?}");
}

// ---- the binary ---------------------------------------------------------------

#[cfg(unix)]
mod binary {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Child, ChildStderr, Command, Stdio};

    struct Run {
        child: Child,
        err: BufReader<ChildStderr>,
        seen: String,
        out: PathBuf,
    }

    impl Run {
        /// Starts a capture of `root` and waits until it is ready.
        fn start(root: &Path, out: PathBuf) -> Self {
            let mut child = Command::new(env!("CARGO_BIN_EXE_hl-capture"))
                .arg("node")
                .arg(root)
                .arg("--out")
                .arg(&out)
                .args(["--duration-s", "4", "--detect", "poll", "--rescan-ms", "20"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let err = BufReader::new(child.stderr.take().unwrap());
            let mut run = Self {
                child,
                err,
                seen: String::new(),
                out,
            };
            run.wait_for("{\"ready\":true}");
            run
        }

        /// Reads stderr up to the first line that starts with `start`.
        fn wait_for(&mut self, start: &str) {
            let mut line = String::new();
            while self.err.read_line(&mut line).unwrap() > 0 {
                self.seen.push_str(&line);
                if line.starts_with(start) {
                    return;
                }
                line.clear();
            }
            panic!("the run ended before a line {start}: {}", self.seen);
        }

        /// The counters and the heights written by a run that must end well.
        fn finish(self) -> (serde_json::Value, Vec<u64>) {
            let (counters, heights, _) = self.finish_seen();
            (counters, heights)
        }

        /// [`Self::finish`], and all of stderr.
        fn finish_seen(mut self) -> (serde_json::Value, Vec<u64>, String) {
            self.err.read_to_string(&mut self.seen).unwrap();
            let status = self.child.wait().unwrap();
            assert!(status.success(), "{status}: {}", self.seen);
            let counters = self
                .seen
                .lines()
                .find(|l| l.starts_with("{\"lines\""))
                .unwrap();
            let heights = fs::read_to_string(&self.out)
                .unwrap()
                .lines()
                .filter_map(|l| serde_json::from_str::<Observation>(l).ok())
                .map(|o| o.block_number.unwrap())
                .collect();
            (serde_json::from_str(counters).unwrap(), heights, self.seen)
        }
    }

    /// The paths on the stderr lines `{"<kind>":"<path>..."}`, in order.
    fn named<'a>(seen: &'a str, kind: &str) -> Vec<&'a str> {
        let start = format!("{{\"{kind}\":\"");
        seen.lines()
            .filter_map(|l| l.strip_prefix(start.as_str()))
            .map(|l| l.split(['"', ':']).next().unwrap())
            .collect()
    }

    /// A directory that cannot be listed must not hide an hour that cannot
    /// be opened. Each is named once, however many looks fail on both, and
    /// the hour never opened is counted at the end.
    #[test]
    fn an_unreadable_hour_is_named_and_counted_beside_an_unreadable_directory() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        hour(&root, "20261119", "8", "");
        let mut run = Run::start(&root, t.path().join("obs.jsonl"));
        let Some(dir) = locked_date(&root, "20261118") else {
            return;
        };
        run.wait_for("{\"look_error\"");
        let nine = locked_hour(&root, "9", &node_line(1)).unwrap();
        let (c, heights, seen) = run.finish_seen();
        mode(&dir, 0o700);
        assert_eq!(heights, NONE);
        assert_eq!(
            named(&seen, "look_error"),
            [dir.to_str().unwrap(), nine.to_str().unwrap()],
            "{seen}"
        );
        assert_eq!(named(&seen, "file_skipped"), [nine.to_str().unwrap()]);
        assert_eq!(c["files_skipped"], 1, "{c}");
    }

    /// Several hours skipped together are each named.
    #[test]
    fn every_skipped_hour_is_named() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        hour(&root, "20261119", "8", "");
        let mut run = Run::start(&root, t.path().join("obs.jsonl"));
        let Some(nine) = locked_hour(&root, "9", &node_line(1)) else {
            return;
        };
        let ten = locked_hour(&root, "10", &node_line(2)).unwrap();
        run.wait_for("{\"look_error\"");
        hour(&root, "20261119", "11", &node_line(3));
        let (c, heights, seen) = run.finish_seen();
        assert_eq!(heights, [3]);
        assert_eq!(
            named(&seen, "file_skipped"),
            [nine.to_str().unwrap(), ten.to_str().unwrap()],
            "{seen}"
        );
        assert_eq!(c["files_skipped"], 2, "{c}");
    }

    #[test]
    fn a_newer_file_that_cannot_be_opened_is_retried_while_capture_goes_on() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        let old = hour(&root, "20261119", "8", "");
        let mut run = Run::start(&root, t.path().join("obs.jsonl"));
        let Some(new) = locked_hour(&root, "9", &node_line(2)) else {
            return;
        };
        run.wait_for("{\"look_error\"");
        append(&old, &node_line(1));
        mode(&new, 0o600);
        let (c, heights) = run.finish();
        assert_eq!(heights, [1, 2]);
        assert!(c["look_errors"].as_u64().unwrap() >= 1, "{c}");
        assert_eq!(c["files_skipped"], 0, "{c}");
    }

    /// One bad hour must not cost every hour after it: it is given up once
    /// a later one can be opened, and that is counted.
    #[test]
    fn an_hour_that_stays_unreadable_is_skipped_and_counted_when_a_later_one_opens() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        hour(&root, "20261119", "8", "");
        let mut run = Run::start(&root, t.path().join("obs.jsonl"));
        if locked_hour(&root, "9", &node_line(2)).is_none() {
            return;
        }
        run.wait_for("{\"look_error\"");
        hour(&root, "20261119", "10", &node_line(3));
        let (c, heights) = run.finish();
        assert_eq!(heights, [3]);
        assert!(c["look_errors"].as_u64().unwrap() >= 3, "{c}");
        assert_eq!(c["files_skipped"], 1, "{c}");
    }

    #[test]
    fn a_directory_that_cannot_be_read_does_not_end_the_capture() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        let old = hour(&root, "20261119", "8", "");
        let mut run = Run::start(&root, t.path().join("obs.jsonl"));
        let staged = t.path().join("20261120");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("0"), node_line(2)).unwrap();
        // Renaming a directory needs write permission on it; reading it
        // stays refused.
        mode(&staged, 0o300);
        if fs::read_dir(&staged).is_ok() {
            return;
        }
        let new = root.join("hourly").join("20261120");
        fs::rename(&staged, &new).unwrap();
        run.wait_for("{\"look_error\"");
        append(&old, &node_line(1));
        mode(&new, 0o700);
        let (c, heights) = run.finish();
        assert_eq!(heights, [1, 2]);
        assert!(c["look_errors"].as_u64().unwrap() >= 1, "{c}");
        assert_eq!(c["files_skipped"], 0, "{c}");
    }

    /// The last run was killed in the middle of a record: that partial line
    /// stays as it is, on a line of its own.
    #[test]
    fn a_partial_last_line_does_not_spoil_the_next_runs_first_record() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        let old = hour(&root, "20261119", "8", "");
        let out = t.path().join("obs.jsonl");
        let partial = "{\"source\":\"node\",\"block_ti";
        fs::write(&out, partial).unwrap();
        let run = Run::start(&root, out.clone());
        append(&old, &(node_line(1) + node_line(2).as_str()));
        let (c, heights) = run.finish();
        assert_eq!(heights, [1, 2]);
        assert_eq!(c["written"], 2, "{c}");
        let text = fs::read_to_string(&out).unwrap();
        assert_eq!(text.lines().next(), Some(partial));
        assert_eq!(text.lines().count(), 3, "{text}");
    }

    /// A file that ends in a newline gets nothing added.
    #[test]
    fn a_complete_output_file_is_only_appended_to() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("d");
        hour(&root, "20261119", "8", "");
        let out = t.path().join("obs.jsonl");
        fs::write(&out, "{}\n").unwrap();
        let run = Run::start(&root, out.clone());
        run.finish();
        assert_eq!(fs::read_to_string(&out).unwrap(), "{}\n");
    }
}
