//! B10: an unknown `--candidate` name is a usage error (exit 2) with and without `--replay`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::Command;

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../golden")
        .join(name)
}

fn run(extra: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_book-check"))
        .arg(golden("replay.jsonl"))
        .args(extra)
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn an_unknown_candidate_is_exit_two_without_replay() {
    let (code, stderr) = run(&["--candidate", "bogus"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("unknown candidate"), "{stderr}");
}

#[test]
fn an_unknown_candidate_is_exit_two_with_replay() {
    let (code, stderr) = run(&["--replay", "--no-compare", "--candidate", "bogus"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("unknown candidate"), "{stderr}");
}

#[test]
fn the_known_candidate_still_replays_with_replay() {
    let (code, stderr) = run(&["--replay", "--no-compare", "--candidate", "ref"]);
    assert_eq!(code, 0, "{stderr}");
}
