//! `--candidate hl-exec` runs the dataset through our engine's book and holds
//! it to the same recorded books as the reference does.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::Command;

fn run(name: &str, extra: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_book-check"))
        .arg(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../golden")
                .join(name),
        )
        .args(["--candidate", "hl-exec"])
        .args(extra)
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn hl_exec_agrees_with_the_l4_golden_vector() {
    let (code, stdout, stderr) = run("basic.jsonl", &[]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("6 L4"), "{stdout}");
}

#[test]
fn hl_exec_agrees_with_the_l2_golden_vector() {
    let (code, stdout, stderr) = run("l2.jsonl", &[]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("L2"), "{stdout}");
}

#[test]
fn hl_exec_is_caught_by_every_corrupt_golden_vector() {
    for bad in [
        "basic-corrupt-level.jsonl",
        "basic-corrupt-queue.jsonl",
        "basic-corrupt-size.jsonl",
        "l2-corrupt-count.jsonl",
    ] {
        let (code, _, stderr) = run(bad, &[]);
        assert_eq!(code, 1, "{bad}: {stderr}");
    }
}

#[test]
fn hl_exec_cannot_replay_raw_actions_and_says_so() {
    // The raw-action replay drives the reference replayer; there is no hl-exec
    // driver for it here. Refuse, never pass.
    let (code, _, stderr) = run("replay.jsonl", &["--replay"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("not supported with --replay"), "{stderr}");
}
