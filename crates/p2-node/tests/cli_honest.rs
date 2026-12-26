//! The measuring commands report only what happened: no sample for a block
//! that was not run, no step that was not done, no option silently ignored.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(args: &[&str]) -> Out {
    let o = Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .args(args)
        .output()
        .unwrap();
    Out {
        code: o.status.code(),
        stdout: String::from_utf8(o.stdout).unwrap(),
        stderr: String::from_utf8(o.stderr).unwrap(),
    }
}

/// A fresh directory with three generated blocks (`b`) and their diffs (`d`),
/// heights 1 to 3.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("p2n-honest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let dir = Self(d);
        let o = run(&[
            "gen",
            "--blocks",
            "3",
            "--actions",
            "2",
            "--seed",
            "1",
            "--out-blocks",
            &dir.path("b"),
            "--out-diffs",
            &dir.path("d"),
        ]);
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        dir
    }
    fn path(&self, f: &str) -> String {
        self.0.join(f).to_str().unwrap().to_owned()
    }
    fn read(&self, f: &str) -> String {
        std::fs::read_to_string(Path::new(&self.0).join(f)).unwrap()
    }
    fn write(&self, f: &str, text: &str) {
        std::fs::write(self.0.join(f), text).unwrap();
    }
    /// `warm-trial` with every flag `bench/warm-vs-cold.sh` passes, plus `more`.
    fn trial(&self, config: &str, files: [&str; 4], more: &[&str]) -> Out {
        let f = files.map(|f| self.path(f));
        let mut v = vec!["warm-trial", "--config", config, "--blocks", &f[0]];
        v.extend(["--diffs", &f[1], "--prewarm-blocks", &f[2]]);
        v.extend(["--prewarm-diffs", &f[3], "--n", "10", "--core", "0"]);
        v.extend(more);
        run(&v)
    }
    fn replay(&self, blocks: &str, more: &[&str]) -> Out {
        let (b, d) = (self.path(blocks), self.path("d"));
        let mut v = vec!["replay", "--blocks", &b, "--diffs", &d];
        v.extend(["--snapshot-height", "0", "--passes", "5"]);
        if !more.contains(&"--engine") {
            v.extend(["--engine", "null"]);
        }
        v.extend(more);
        run(&v)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Refused as a run error that says `why`, with no sample printed.
fn refused(o: &Out, code: i32, why: &str) {
    assert_eq!(o.code, Some(code), "{}{}", o.stdout, o.stderr);
    assert!(o.stderr.contains(why), "want {why:?}: {}", o.stderr);
    assert_eq!(o.stdout, "", "a refused run printed samples");
}

const GOOD: [&str; 4] = ["b", "d", "b", "d"];

#[test]
fn warm_trial_has_no_sample_for_a_block_that_does_not_decode() {
    let d = Dir::new("junk");
    let b = d.read("b");
    let mut lines: Vec<&str> = b.lines().collect();
    lines[1] = "junk";
    d.write("bad", &lines.join("\n"));
    let o = d.trial("cold", ["bad", "d", "b", "d"], &[]);
    refused(&o, 1, "height 2");
}

#[test]
fn warm_trial_skips_blank_lines() {
    let d = Dir::new("blank");
    d.write("gaps", &d.read("b").replace('\n', "\n\n"));
    let o = d.trial("cold", ["gaps", "d", "b", "d"], &[]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.stdout.lines().count(), 3, "{}", o.stdout);
}

#[test]
fn warm_trial_is_not_warm_when_the_prewarm_did_not_work() {
    let d = Dir::new("prewarm");
    d.write("bad", "junk\njunk\njunk\n");
    d.write("none", "\n");
    for config in ["warm", "warm-no-pin", "warm-no-arena"] {
        let o = d.trial(config, ["b", "d", "bad", "d"], &[]);
        refused(&o, 1, "height 1");
        let o = d.trial(config, ["b", "d", "none", "d"], &[]);
        refused(&o, 1, "no blocks");
        let o = d.trial(config, ["b", "d", "b", "none"], &[]);
        refused(&o, 1, "no native book diffs for height 1");
        let o = d.trial(config, GOOD, &["--prewarm", "0"]);
        refused(&o, 2, "--prewarm");
    }
}

#[test]
fn warm_trial_refuses_a_height_without_native_diffs() {
    let d = Dir::new("no-diffs");
    let all = d.read("d");
    let kept: Vec<&str> = all
        .lines()
        .filter(|l| !l.contains("\"block_number\":2,"))
        .collect();
    assert_eq!(kept.len(), 2, "diffs shape changed");
    d.write("gap", &kept.join("\n"));
    let o = d.trial("cold", ["b", "gap", "b", "d"], &[]);
    refused(&o, 1, "no native book diffs for height 2");
}

#[test]
fn warm_trial_refuses_diffs_of_another_block_time() {
    let d = Dir::new("misaligned");
    let b = d.read("b");
    let l: Vec<&str> = b.lines().collect();
    d.write("swapped", &[l[1], l[0], l[2]].join("\n"));
    let o = d.trial("cold", ["swapped", "d", "b", "d"], &[]);
    refused(&o, 1, "block time");
    let o = d.trial("warm-no-pin", ["b", "d", "swapped", "d"], &[]);
    refused(&o, 1, "block time");
}

/// The last CSV column counts the actions and the book changes of the trial.
fn work(o: &Out) -> &str {
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    o.stdout.lines().next().unwrap().rsplit(',').next().unwrap()
}

#[test]
fn warm_trial_reads_files_that_start_above_height_1() {
    let d = Dir::new("heights");
    let mut high = d.read("d");
    for h in 1..=3 {
        let to = format!("\"block_number\":{},", 7_000_000 + h);
        high = high.replace(&format!("\"block_number\":{h},"), &to);
    }
    d.write("high", &high);
    let at = ["--snapshot-height", "7000000"];
    let o = d.trial("cold", ["b", "high", "b", "d"], &at);
    assert_eq!(work(&o), work(&d.trial("cold", GOOD, &[])));
    let at = ["--prewarm-snapshot-height", "7000000"];
    let o = d.trial("warm-no-pin", ["b", "d", "b", "high"], &at);
    assert_eq!(work(&o), work(&d.trial("warm-no-pin", GOOD, &[])));
    // Without the height the diffs are refused, not dropped.
    let o = d.trial("cold", ["b", "high", "b", "d"], &[]);
    refused(&o, 1, "no native book diffs for height 1");
}

#[test]
fn the_warm_gate_reports_only_steps_that_happened() {
    let d = Dir::new("gate");
    let out = d.path("out");
    let o = d.replay("b", &["--prewarm-passes", "0", "--out", &out]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let warm = d.read("out/warm.txt");
    assert!(!warm.contains("pin passed"), "{warm}");
    assert!(warm.contains("pin not requested"), "{warm}");
    assert!(!warm.contains("prewarm passed"), "{warm}");
    assert!(warm.contains("prewarm not requested"), "{warm}");
    assert!(!warm.contains("mlock passed"), "{warm}");
    assert!(warm.contains("mlock not required"), "{warm}");

    let o = d.replay("b", &["--prewarm-passes", "1", "--out", &out]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let warm = d.read("out/warm.txt");
    assert!(warm.contains("prewarm passed"), "{warm}");
}

#[test]
fn unknown_flags_and_flags_without_a_value_are_errors() {
    let d = Dir::new("flags");
    let usage = |more: &[&str], why: &str| refused(&d.replay("b", more), 2, why);
    usage(&["--require-mlok"], "unknown flag --require-mlok");
    usage(&["--pases", "50"], "unknown flag --pases");
    usage(&["--core"], "--core needs a value");
    usage(&["--engine", "--out", "x"], "--engine needs a value");
    usage(&["--passes", "6"], "--passes given twice");
    usage(&["stray"], "unexpected argument stray");
    let o = d.trial("cold", GOOD, &["--prewam", "3"]);
    refused(&o, 2, "unknown flag --prewam");
    let o = d.trial("cold", GOOD, &["--prewarm"]);
    refused(&o, 2, "--prewarm needs a value");
    let o = run(&["gen", "--blocks", "1", "--actions", "1", "--sed", "3"]);
    refused(&o, 2, "unknown flag --sed");
    let times = format!(
        "{}/tests/data/fast_block_times_3.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    refused(
        &run(&["native-times", &times, "x"]),
        2,
        "unexpected argument x",
    );
    refused(&run(&["native-times", "--all"]), 2, "unknown flag --all");
}

#[test]
fn hl_exec_options_are_errors_with_another_engine() {
    let d = Dir::new("hl-only");
    for flag in ["--end-snapshot", "--seed-snapshot", "--grids"] {
        for engine in [&[][..], &["--engine", "null"], &["--engine", "echo"]] {
            let args = [engine, &[flag, "x"][..]].concat();
            refused(
                &d.replay("b", &args),
                2,
                &format!("{flag} needs --engine hl-exec"),
            );
        }
    }
    refused(
        &d.replay("b", &["--seed-next-oid", "5"]),
        2,
        "--seed-next-oid needs --engine hl-exec",
    );
}

#[test]
fn empty_input_is_not_a_success() {
    let d = Dir::new("empty");
    d.write("none", "\n");
    refused(&d.replay("none", &[]), 1, "no blocks");
    refused(&run(&["native-times", &d.path("none")]), 1, "no blocks");
    let o = d.trial("cold", ["none", "d", "b", "d"], &[]);
    refused(&o, 1, "no blocks");
    let f = GOOD.map(|f| d.path(f));
    let mut v = vec!["warm-trial", "--config", "cold", "--n", "0"];
    v.extend(["--blocks", &f[0], "--diffs", &f[1]]);
    v.extend(["--prewarm-blocks", &f[2], "--prewarm-diffs", &f[3]]);
    refused(&run(&v), 2, "--n");
}

#[test]
fn replay_does_not_pick_an_engine_for_you() {
    let d = Dir::new("engine-required");
    let (b, df) = (d.path("b"), d.path("d"));
    let o = run(&[
        "replay",
        "--blocks",
        &b,
        "--diffs",
        &df,
        "--snapshot-height",
        "0",
        "--passes",
        "5",
    ]);
    assert_eq!(o.code, Some(2), "{}{}", o.stdout, o.stderr);
    assert!(o.stderr.contains("--engine"), "{}", o.stderr);
    assert_eq!(o.stdout, "", "a run without an engine printed samples");
}

#[test]
fn warm_trial_refuses_a_diff_it_cannot_apply() {
    let d = Dir::new("bad-diff");
    let good = d.read("d");
    let lines: Vec<&str> = good.lines().collect();
    let edit = |from: &str, to: &str| {
        let second = lines[1].replacen(from, to, 1);
        assert_ne!(second, lines[1], "diffs shape changed");
        [lines[0], &second, lines[2]].join("\n")
    };
    let cases = [
        // A price with more decimals than the stand-in book holds.
        (edit("\"px\":\"1", "\"px\":\"0.1"), "price"),
        (
            edit("{\"new\":{\"sz\":\"0.", "{\"new\":{\"sz\":\"0.0001"),
            "size",
        ),
        (edit("\"side\":", "\"was_side\":"), "side"),
        // The book refuses it: block 1 already rests that oid.
        (
            edit("\"oid\":1000003", "\"oid\":1000001"),
            "already resting",
        ),
    ];
    for (text, why) in cases {
        d.write("bad", &text);
        refused(&d.trial("cold", ["b", "bad", "b", "d"], &[]), 1, why);
        let o = d.trial("warm-no-pin", ["b", "d", "b", "bad"], &[]);
        refused(&o, 1, why);
        assert!(o.stderr.contains("height 2"), "{}", o.stderr);
    }
}

/// Native times for generated heights `from..=to`, block time as `gen` has it.
fn native_times(from: u64, to: u64) -> String {
    let mut s = String::new();
    for h in from..=to {
        let _ = writeln!(
            s,
            "{{\"hardfork_version\":57,\"height\":{h},\"evm_block_num\":1,\
             \"block_time\":\"2025-09-08T00:00:{:02}.{:03}000000\",\
             \"begin_block_wall_time\":\"x\",\"apply_duration\":0.001}}",
            h * 70 / 1000,
            h * 70 % 1000
        );
    }
    s
}

#[test]
fn twenty_paced_blocks_print_not_measured_in_every_bin() {
    let d = Dir::new("paced");
    let (blocks, diffs) = (d.path("b20"), d.path("d20"));
    let (times, out) = (d.path("t"), d.path("out"));
    let o = run(&[
        "gen",
        "--blocks",
        "20",
        "--actions",
        "2",
        "--out-blocks",
        &blocks,
        "--out-diffs",
        &diffs,
    ]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    d.write("t", &native_times(1, 20));
    let replay = |more: &[&str]| {
        let mut v = vec!["replay", "--blocks", &blocks, "--diffs", &diffs];
        v.extend(["--engine", "echo"]);
        v.extend(["--snapshot-height", "0", "--passes", "5"]);
        v.extend(more);
        run(&v)
    };
    let paced = ["--paced", "spin", "--window-blocks", "2"];
    let o = replay(&[&paced[..], &["--native-times", &times, "--out", &out]].concat());
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    for bin in ["idle", "expected", "peak", "burst", "all", "pooled passes"] {
        let row = o.stdout.lines().find(|l| l.starts_with(bin));
        let row = row.unwrap_or_else(|| panic!("no {bin} row: {}", o.stdout));
        assert!(row.contains("not measured"), "{row}");
    }
    assert!(!o.stdout.contains("median"), "{}", o.stdout);
    assert!(o.stdout.contains("wait spin"), "{}", o.stdout);
    assert!(
        o.stdout.contains("NOT a like-for-like claim"),
        "{}",
        o.stdout
    );
    assert!(o.stdout.contains("claim: no end check"), "{}", o.stdout);
    // An unseeded run starts from no confirmed state: no block counts.
    assert!(
        o.stdout.contains("all       blocks 18, counted 0"),
        "{}",
        o.stdout
    );
    let csv = d.read("out/paced.csv");
    assert_eq!(csv.lines().count(), 1 + 18, "{csv}");
    assert!(csv.lines().nth(1).unwrap().starts_with("3,"), "{csv}");
    assert!(csv
        .lines()
        .all(|l| l.starts_with("height,") || l.ends_with(",1000000")));

    // A height native wrote twice has no native time; it is named, and the
    // run goes on. One outside the window is not the window's gap.
    d.write(
        "t",
        &(native_times(1, 20) + &native_times(7, 7) + &native_times(1, 1)),
    );
    let o = replay(&[&paced[..], &["--native-times", &times, "--out", &out]].concat());
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(
        o.stdout
            .contains("heights native wrote twice, so without a native time: 7\n"),
        "{}",
        o.stdout
    );
    let csv = d.read("out/paced.csv");
    let gaps: Vec<_> = csv.lines().filter(|l| l.ends_with(',')).collect();
    assert!(gaps.len() == 1 && gaps[0].starts_with("7,"), "{csv}");

    // Native's file is checked before a block runs.
    d.write(
        "t",
        &native_times(2, 21).replace("\"height\":21,", "\"height\":1,"),
    );
    let o = replay(&[&paced[..], &["--native-times", &times]].concat());
    refused(&o, 1, "block time");
}

#[test]
fn paced_options_that_would_be_ignored_are_errors() {
    let d = Dir::new("paced-usage");
    refused(
        &d.replay("b", &["--native-times", "x"]),
        2,
        "--native-times needs --paced",
    );
    refused(&d.replay("b", &["--paced", "spin"]), 2, "--window-blocks");
    let o = d.replay("b", &["--paced", "nap", "--window-blocks", "1"]);
    refused(&o, 2, "--paced must be spin or sleep");
    let o = d.replay("b", &["--paced", "sleep", "--window-blocks", "3"]);
    refused(&o, 1, "warm-up");
}
