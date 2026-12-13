//! Regression tests for the `hl-convert` binary: B4 (output written in place,
//! truncated before conversion) and B5 (`--strict` ignored dropped L2 snapshots).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const META: &str = r#"{"meta":{"universe":[{"szDecimals":5,"name":"BTC","maxLeverage":40}]},
"spotMeta":{"universe":[],"tokens":[]},"captured_at_ms":1}"#;

const B1: &str = r#"{"height":1,"blockTime":1000,"hash":"0x0","proposer":"0x1","txs":[]}"#;
const B2: &str = r#"{"height":2,"blockTime":2000,"hash":"0x0","proposer":"0x1","txs":[]}"#;
const L2_OK: &str =
    r#"{"height":1,"coin":"BTC","block_time_ms":1000,"levels":[[{"px":"100","sz":"1","n":1}],[]]}"#;
const L2_BAD_TICK: &str = r#"{"height":1,"coin":"BTC","block_time_ms":1000,"levels":[[{"px":"100.123456","sz":"1","n":1}],[]]}"#;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("hl-convert-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn run(d: &Path, blocks: &Path, l2: &Path, out: &Path, strict: bool) -> Output {
    let meta = d.join("meta.json");
    fs::write(&meta, META).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_hl-convert"));
    c.arg("--meta")
        .arg(&meta)
        .arg("--blocks")
        .arg(blocks)
        .arg("--l2")
        .arg(l2)
        .arg("--out")
        .arg(out);
    if strict {
        c.arg("--strict");
    }
    c.output().unwrap()
}

#[test]
fn out_equal_to_an_input_is_refused_and_the_input_is_kept() {
    let d = dir("alias");
    let blocks = d.join("b.txt");
    let l2 = d.join("l2.txt");
    let text = format!("{B1}\n{B2}\n");
    fs::write(&blocks, &text).unwrap();
    fs::write(&l2, "").unwrap();
    for target in [&blocks, &l2] {
        let before = fs::read_to_string(target).unwrap();
        let o = run(&d, &blocks, &l2, target, false);
        assert_eq!(o.status.code(), Some(2), "{o:?}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("alias"),
            "{o:?}"
        );
        assert_eq!(fs::read_to_string(target).unwrap(), before);
    }
    // also through a hard link
    let link = d.join("link.txt");
    fs::hard_link(&blocks, &link).unwrap();
    let o = run(&d, &blocks, &l2, &link, false);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert_eq!(fs::read_to_string(&blocks).unwrap(), text);
}

#[test]
fn a_failed_conversion_leaves_no_output_and_keeps_an_old_one() {
    let d = dir("partial");
    let blocks = d.join("b.txt");
    let l2 = d.join("l2.txt");
    fs::write(&blocks, format!("{B1}\n{B2}\ngarbage\n")).unwrap();
    fs::write(&l2, "").unwrap();
    let out = d.join("out.jsonl");
    let o = run(&d, &blocks, &l2, &out, false);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(!out.exists(), "partial dataset left at --out");
    // an existing output survives a failed run
    fs::write(&out, "previous\n").unwrap();
    let o = run(&d, &blocks, &l2, &out, false);
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert_eq!(fs::read_to_string(&out).unwrap(), "previous\n");
    // no temporary file is left beside it
    let names: Vec<_> = fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names
            .iter()
            .all(|n| ["b.txt", "l2.txt", "meta.json", "out.jsonl"].contains(&n.as_str())),
        "{names:?}"
    );
}

#[test]
fn a_good_conversion_writes_the_output() {
    let d = dir("good");
    let blocks = d.join("b.txt");
    let l2 = d.join("l2.txt");
    fs::write(&blocks, format!("{B1}\n{B2}\n")).unwrap();
    fs::write(&l2, format!("{L2_OK}\n")).unwrap();
    let out = d.join("out.jsonl");
    let o = run(&d, &blocks, &l2, &out, true);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(fs::read_to_string(&out).unwrap().lines().count() >= 3);
}

#[test]
fn strict_fails_on_a_dropped_l2_snapshot() {
    let cases = [
        ("tick", L2_BAD_TICK.to_owned()),
        ("duplicate", format!("{L2_OK}\n{L2_OK}")),
        ("coin", L2_OK.replace("BTC", "NOPE")),
        ("range", L2_OK.replace("\"height\":1", "\"height\":9")),
    ];
    for (name, l2_text) in cases {
        let d = dir(name);
        let blocks = d.join("b.txt");
        let l2 = d.join("l2.txt");
        fs::write(&blocks, format!("{B1}\n{B2}\n")).unwrap();
        fs::write(&l2, format!("{l2_text}\n")).unwrap();
        let lax = run(&d, &blocks, &l2, &d.join("lax.jsonl"), false);
        assert_eq!(lax.status.code(), Some(0), "{name}: {lax:?}");
        let strict = run(&d, &blocks, &l2, &d.join("strict.jsonl"), true);
        assert_eq!(strict.status.code(), Some(1), "{name}: {strict:?}");
    }
}
