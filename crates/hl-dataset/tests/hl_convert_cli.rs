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

/// What `--out` may be and what a run may not touch (PR 98, security review).
#[cfg(unix)]
mod unix {
    use super::*;
    use std::fs::{File, Permissions};
    use std::os::unix::fs::{symlink, FileTypeExt, PermissionsExt};
    use std::process::Stdio;

    /// A folder with a valid `b.txt` and `l2.txt`.
    fn good_inputs(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let d = dir(name);
        let (blocks, l2) = (d.join("b.txt"), d.join("l2.txt"));
        fs::write(&blocks, format!("{B1}\n{B2}\n")).unwrap();
        fs::write(&l2, format!("{L2_OK}\n")).unwrap();
        (d, blocks, l2)
    }

    fn is_dataset(text: &str) -> bool {
        text.starts_with(r#"{"kind":"header""#)
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn out_equal_to_the_file_on_stdin_is_refused() {
        let (d, blocks, l2) = good_inputs("stdin");
        let meta = d.join("meta.json");
        fs::write(&meta, META).unwrap();
        let before = fs::read_to_string(&blocks).unwrap();
        for spelling in ["-", "/dev/stdin"] {
            let o = Command::new(env!("CARGO_BIN_EXE_hl-convert"))
                .arg("--meta")
                .arg(&meta)
                .arg("--l2")
                .arg(&l2)
                .args(["--blocks", spelling, "--out"])
                .arg(&blocks)
                .stdin(File::open(&blocks).unwrap())
                .output()
                .unwrap();
            assert_eq!(fs::read_to_string(&blocks).unwrap(), before, "{spelling}");
            assert_eq!(o.status.code(), Some(2), "{spelling}: {o:?}");
            assert!(
                String::from_utf8_lossy(&o.stderr).contains("alias"),
                "{spelling}: {o:?}"
            );
        }
    }

    #[test]
    fn a_file_the_run_did_not_create_is_never_deleted() {
        let (d, blocks, l2) = good_inputs("taken");
        let meta = d.join("meta.json");
        fs::write(&meta, META).unwrap();
        // `exec` keeps the process id, so the shell can take the name a run
        // with this id would have used.
        let o = Command::new("sh")
            .current_dir(&d)
            .args([
                "-c",
                r#"echo precious > ".out.jsonl.tmp$$"; exec "$@""#,
                "sh",
            ])
            .arg(env!("CARGO_BIN_EXE_hl-convert"))
            .arg("--meta")
            .arg(&meta)
            .arg("--blocks")
            .arg(&blocks)
            .arg("--l2")
            .arg(&l2)
            .args(["--out", "out.jsonl"])
            .output()
            .unwrap();
        let kept = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| fs::read_to_string(p).unwrap() == "precious\n")
            .count();
        assert_eq!(kept, 1, "someone else's file was deleted: {o:?}");
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        assert!(is_dataset(
            &fs::read_to_string(d.join("out.jsonl")).unwrap()
        ));
    }

    #[test]
    fn a_device_as_out_is_written_to_not_replaced() {
        let (d, blocks, l2) = good_inputs("device");
        let null = Path::new("/dev/null");
        let o = run(&d, &blocks, &l2, null, false);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        // an empty input and a discarded output may both be /dev/null
        let o = run(&d, &blocks, null, null, false);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        assert!(fs::metadata(null).unwrap().file_type().is_char_device());
    }

    #[test]
    fn a_fifo_as_out_is_written_to_not_replaced() {
        let (d, blocks, l2) = good_inputs("fifo");
        let fifo = d.join("out.fifo");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let mut reader = Command::new("cat")
            .arg(&fifo)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let o = run(&d, &blocks, &l2, &fifo, false);
        let still_fifo = fs::metadata(&fifo).unwrap().file_type().is_fifo();
        if !still_fifo || o.status.code() != Some(0) {
            // nobody will open the other end: do not leave `cat` waiting
            reader.kill().unwrap();
        }
        let read = reader.wait_with_output().unwrap();
        assert!(still_fifo, "the pipe was replaced: {o:?}");
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        assert!(is_dataset(&String::from_utf8(read.stdout).unwrap()));
    }

    #[test]
    fn an_existing_out_keeps_its_permissions() {
        let (d, blocks, l2) = good_inputs("mode");
        let out = d.join("out.jsonl");
        fs::write(&out, "previous\n").unwrap();
        fs::set_permissions(&out, Permissions::from_mode(0o600)).unwrap();
        let o = run(&d, &blocks, &l2, &out, false);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        assert!(is_dataset(&fs::read_to_string(&out).unwrap()));
        assert_eq!(mode(&out), 0o600, "got {:o}", mode(&out));
    }

    #[test]
    fn a_read_only_out_is_refused() {
        let (d, blocks, l2) = good_inputs("readonly");
        let out = d.join("out.jsonl");
        fs::write(&out, "previous\n").unwrap();
        fs::set_permissions(&out, Permissions::from_mode(0o444)).unwrap();
        let o = run(&d, &blocks, &l2, &out, false);
        assert_eq!(fs::read_to_string(&out).unwrap(), "previous\n");
        assert_eq!(o.status.code(), Some(2), "{o:?}");
        assert_eq!(mode(&out), 0o444);
    }

    #[test]
    fn a_symlink_as_out_is_written_through() {
        let (d, blocks, l2) = good_inputs("symlink");
        let (link, target) = (d.join("link.jsonl"), d.join("target.jsonl"));
        fs::write(&target, "previous\n").unwrap();
        symlink(&target, &link).unwrap();
        let o = run(&d, &blocks, &l2, &link, false);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        assert!(link.is_symlink(), "the link was replaced");
        assert!(is_dataset(&fs::read_to_string(&target).unwrap()));

        // a link to nothing is refused and kept
        fs::remove_file(&target).unwrap();
        let o = run(&d, &blocks, &l2, &link, false);
        assert_eq!(o.status.code(), Some(2), "{o:?}");
        assert!(link.is_symlink(), "the link was replaced");
        assert!(!target.exists());
    }

    #[test]
    fn a_long_out_name_is_accepted() {
        let (d, blocks, l2) = good_inputs("long");
        let out = d.join("o".repeat(250));
        let o = run(&d, &blocks, &l2, &out, false);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        assert!(out.exists());
    }
}
