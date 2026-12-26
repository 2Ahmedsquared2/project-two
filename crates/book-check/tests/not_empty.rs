//! A check that compared nothing must not pass, and a planted wrong diff or a
//! removed snapshot must make the binary exit non-zero. All through the
//! binary's exit code, on copies of `golden/basic.jsonl`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::Command;

fn golden(name: &str) -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../golden")
            .join(name),
    )
    .unwrap()
}

/// Write `text` to a unique temp file and run `book-check` on it with `extra`.
fn run(tag: &str, text: &str, extra: &[&str]) -> (i32, String, String) {
    let path = std::env::temp_dir().join(format!(
        "book-check-not-empty-{}-{tag}.jsonl",
        std::process::id()
    ));
    std::fs::write(&path, text).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_book-check"))
        .arg(&path)
        .args(extra)
        .output()
        .unwrap();
    std::fs::remove_file(&path).ok();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn without_books(text: &str) -> String {
    text.lines()
        .filter(|l| !l.contains(r#""kind":"l4_book""#) && !l.contains(r#""kind":"l2_book""#))
        .map(|l| [l, "\n"].concat())
        .collect::<Vec<_>>()
        .concat()
}

#[test]
fn the_unchanged_golden_vector_passes_and_says_how_many_books() {
    let (code, stdout, stderr) = run("clean", &golden("basic.jsonl"), &[]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("6 L4"), "{stdout}");
}

#[test]
fn blocks_without_any_book_record_exit_nonzero_and_say_why() {
    let (code, _, stderr) = run("nobooks", &without_books(&golden("basic.jsonl")), &[]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("compared 0 books"), "{stderr}");
}

#[test]
fn a_replay_with_compare_and_no_book_record_exits_nonzero() {
    let (code, _, stderr) = run(
        "nobooks-replay",
        &without_books(&golden("replay.jsonl")),
        &["--replay"],
    );
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("compared 0 books"), "{stderr}");
}

#[test]
fn a_replay_with_no_compare_may_compare_nothing() {
    let (code, _, stderr) = run(
        "nocompare",
        &without_books(&golden("replay.jsonl")),
        &["--replay", "--no-compare"],
    );
    assert_eq!(code, 0, "{stderr}");
}

#[test]
fn one_snapshot_removed_fails_when_the_count_is_stated() {
    // Removing one of six is not "nothing compared": the count shows it.
    let text = golden("basic.jsonl");
    let mut dropped = false;
    let cut: String = text
        .lines()
        .filter(|l| {
            let hit = !dropped && l.contains(r#""kind":"l4_book""#);
            dropped |= hit;
            !hit
        })
        .map(|l| [l, "\n"].concat())
        .collect::<Vec<_>>()
        .concat();
    let (code, stdout, stderr) = run("onecut", &cut, &[]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("5 L4"), "{stdout}");
    // The dataset cannot know a snapshot is missing; the caller's count can.
    for extra in [
        &["--expect-books", "6"][..],
        &["--expect-books", "6", "--candidate", "hl-exec"],
    ] {
        let (code, _, stderr) = run("onecut-expect", &cut, extra);
        assert_eq!(code, 1, "{stderr}");
        assert!(stderr.contains("compared 5 books, expected 6"), "{stderr}");
        let (code, _, stderr) = run("whole-expect", &text, extra);
        assert_eq!(code, 0, "{stderr}");
    }
    let (code, _, stderr) = run("bad-expect", &text, &["--expect-books", "x"]);
    assert_eq!(code, 2, "{stderr}");
}

#[test]
fn a_wrong_size_in_one_op_makes_the_check_fail() {
    let text = golden("basic.jsonl");
    assert!(text.contains(r#""op":"resize","oid":1,"sz":150"#));
    let bad = text.replacen(
        r#""op":"resize","oid":1,"sz":150"#,
        r#""op":"resize","oid":1,"sz":151"#,
        1,
    );
    let (code, _, stderr) = run("badsize", &bad, &[]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("divergence"), "{stderr}");
}

#[test]
fn a_wrong_queue_place_makes_the_check_fail() {
    let text = golden("basic.jsonl");
    let ok = r#"{"oid":1,"sz_lots":500},{"oid":3,"sz_lots":200}"#;
    assert!(text.contains(ok));
    let bad = text.replacen(ok, r#"{"oid":3,"sz_lots":200},{"oid":1,"sz_lots":500}"#, 1);
    let (code, _, stderr) = run("badqueue", &bad, &[]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("divergence"), "{stderr}");
}
