//! `p2-node` CLI contract.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_p2-node"))
}

fn data(f: &str) -> String {
    format!("{}/tests/data/{f}", env!("CARGO_MANIFEST_DIR"))
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("p2n-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn replay_null_engine_reports_coverage_and_writes_outputs() {
    let out = tmp("replay");
    let o = bin()
        .args([
            "replay",
            "--engine",
            "null",
            "--blocks",
            &data("three_blocks.jsonl"),
            "--diffs",
            &data("diffs_1000.jsonl"),
        ])
        .args([
            "--snapshot-height",
            "999",
            "--passes",
            "5",
            "--prewarm-passes",
            "1",
            "--window-blocks",
            "0",
        ])
        // Pinning is Linux-only; elsewhere it is not requested here (see
        // pin_off_linux_closes_the_gate).
        .args(if cfg!(target_os = "linux") {
            &["--core", "0"][..]
        } else {
            &[][..]
        })
        .args(["--out", out.to_str().unwrap()])
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{so}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    // The null engine executes nothing: only the empty block reproduces.
    assert!(so.contains("per-block outputs matched 1/3"), "{so}");
    assert!(so.contains("actions executed 0/3"), "{so}");
    assert!(so.contains("engine null"), "{so}");
    assert!(so.contains("NOT a like-for-like"), "{so}");
    for f in ["report.txt", "blocks.csv", "warm.txt"] {
        assert!(out.join(f).exists(), "{f}");
    }
    let warm = std::fs::read_to_string(out.join("warm.txt")).unwrap();
    let pin = if cfg!(target_os = "linux") {
        "pin passed"
    } else {
        "pin not requested"
    };
    assert!(warm.contains(pin), "{warm}");
    assert!(warm.contains("mlockall"), "{warm}");
    std::fs::remove_dir_all(out).unwrap();
}

/// Off Linux a requested pin is refused as unsupported and the warm gate
/// stays closed: nothing is timed, the run fails.
#[test]
#[cfg(not(target_os = "linux"))]
fn pin_off_linux_closes_the_gate() {
    let out = tmp("pin-unsupported");
    let o = bin()
        .args([
            "replay",
            "--engine",
            "null",
            "--blocks",
            &data("three_blocks.jsonl"),
            "--diffs",
            &data("diffs_1000.jsonl"),
        ])
        .args(["--snapshot-height", "999", "--passes", "5", "--core", "0"])
        .args(["--out", out.to_str().unwrap()])
        .output()
        .unwrap();
    let se = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{se}");
    assert!(se.contains("warm gate closed"), "{se}");
    assert!(se.contains("unsupported on this OS"), "{se}");
    let _ = std::fs::remove_dir_all(out);
}

#[test]
fn too_few_passes_exit_2() {
    let o = bin()
        .args([
            "replay",
            "--engine",
            "null",
            "--blocks",
            &data("three_blocks.jsonl"),
            "--diffs",
            &data("diffs_1000.jsonl"),
        ])
        .args(["--snapshot-height", "999", "--passes", "3"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn gen_then_replay_synthetic() {
    let d = tmp("gen");
    std::fs::create_dir_all(&d).unwrap();
    let blocks = d.join("blocks.jsonl");
    let diffs = d.join("diffs.jsonl");
    let o = bin()
        .args(["gen", "--blocks", "200", "--actions", "8", "--seed", "7"])
        .args([
            "--out-blocks",
            blocks.to_str().unwrap(),
            "--out-diffs",
            diffs.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let n = std::fs::read_to_string(&blocks).unwrap().lines().count();
    assert_eq!(n, 200);
    // Every generated line decodes with the strict decoder.
    for l in std::fs::read_to_string(&blocks).unwrap().lines() {
        hl_block::decode_block(l).unwrap();
    }
    let o = bin()
        .args([
            "replay",
            "--blocks",
            blocks.to_str().unwrap(),
            "--diffs",
            diffs.to_str().unwrap(),
        ])
        .args([
            "--snapshot-height",
            "0",
            "--passes",
            "5",
            "--engine",
            "echo",
        ])
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{so}");
    // The echo engine answers native's response (test oracle, not an engine).
    assert!(so.contains("per-block outputs matched 200/200"), "{so}");
    assert!(so.contains("engine echo"), "{so}");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn usage_exit_2() {
    assert_eq!(bin().output().unwrap().status.code(), Some(2));
    assert_eq!(
        bin().args(["replay"]).output().unwrap().status.code(),
        Some(2)
    );
}

#[test]
fn native_times_summary() {
    let o = bin()
        .args(["native-times", &data("fast_block_times_3.jsonl")])
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{so}");
    assert!(
        so.contains("blocks 3, heights 1232430001..=1232430003, contiguous yes"),
        "{so}"
    );
    // Three blocks have no percentile.
    assert!(so.contains("apply_duration: not measured"), "{so}");
    assert!(!so.contains("median"), "{so}");

    // 200 heights, 1 to 200 ms: nearest-rank p50 is 100 ms, p99 198 ms.
    let line = std::fs::read_to_string(data("fast_block_times_3.jsonl")).unwrap();
    let line = line.lines().next().unwrap();
    let many: String = (1..=200u64)
        .map(|i| {
            line.replace("1232430001", &format!("{}", 1000 + i))
                .replace(
                    "0.00262916",
                    &format!("{:.3}", f64::from(u32::try_from(i).unwrap()) / 1e3),
                )
                + "\n"
        })
        .collect();
    let d = tmp("native-times");
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("t");
    let native_times = |text: &str| {
        std::fs::write(&f, text).unwrap();
        bin().arg("native-times").arg(&f).output().unwrap()
    };
    let o = native_times(&many);
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(so.contains("median 100000000 "), "{so}");
    assert!(so.contains("p99 198000000 max 200000000"), "{so}");
    // A height written twice is not two samples.
    let o = native_times(&format!("{many}{}", many.lines().next().unwrap()));
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("height 1001 twice"));
    std::fs::remove_dir_all(d).unwrap();
}

/// CI/CD re-review blocker 2: a snapshot height at `u64::MAX` is refused with an
/// error (exit 1), not a debug panic (101) or a release wrap.
#[test]
fn replay_snapshot_at_u64_max_is_refused() {
    let o = bin()
        .args([
            "replay",
            "--engine",
            "null",
            "--blocks",
            &data("three_blocks.jsonl"),
            "--diffs",
            &data("diffs_1000.jsonl"),
            "--snapshot-height",
            "18446744073709551615",
            "--passes",
            "5",
        ])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("overflows u64"), "{err}");
}
