//! `p2-node replay --engine hl-exec` runs the real engine over recorded blocks.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::process::Command;

fn data(f: &str) -> String {
    format!("{}/tests/data/{f}", env!("CARGO_MANIFEST_DIR"))
}

fn replay(extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .args([
            "replay",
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
            "0",
            "--window-blocks",
            "0",
        ])
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn hl_exec_engine_runs_with_a_grid_file() {
    let g = std::env::temp_dir().join(format!("p2n-grids-{}.json", std::process::id()));
    std::fs::write(
        &g,
        r#"[{"asset":170,"coin":"@170","pxDecimals":6,"szDecimals":0}]"#,
    )
    .unwrap();
    let o = replay(&["--engine", "hl-exec", "--grids", g.to_str().unwrap()]);
    let _ = std::fs::remove_file(&g);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(out.contains("engine hl-exec"), "stdout: {out}");
}

#[test]
fn hl_exec_engine_needs_grids() {
    let o = replay(&["--engine", "hl-exec"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--grids"));
}

fn with_grids(json: &str) -> std::process::Output {
    let g = std::env::temp_dir().join(format!(
        "p2n-grids-{}-{}.json",
        std::process::id(),
        json.len()
    ));
    std::fs::write(&g, json).unwrap();
    let o = replay(&["--engine", "hl-exec", "--grids", g.to_str().unwrap()]);
    let _ = std::fs::remove_file(&g);
    o
}

#[test]
fn hl_exec_report_counts_reproduced_and_unsupported() {
    let o = with_grids(r#"[{"asset":170,"coin":"@170","pxDecimals":6,"szDecimals":0}]"#);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("1/3"), "stdout: {out}");
    assert!(
        out.contains("blocks with an unsupported action 2"),
        "stdout: {out}"
    );
    assert!(out.contains("resync errors 1"), "stdout: {out}");
}

#[test]
fn hl_exec_rejects_bad_grids() {
    let o = with_grids(r#"[{"asset":1,"coin":"X","pxDecimals":20,"szDecimals":0}]"#);
    assert_eq!(o.status.code(), Some(2));
    let o = with_grids(
        r#"[{"asset":1,"coin":"X","pxDecimals":2,"szDecimals":0},{"asset":1,"coin":"Y","pxDecimals":2,"szDecimals":0}]"#,
    );
    assert_eq!(o.status.code(), Some(2));
}
