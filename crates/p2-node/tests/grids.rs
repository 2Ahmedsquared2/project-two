//! `p2-node grids` turns saved public info answers into the `--grids` file,
//! and refuses an input that is missing a piece instead of leaving a gap.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::many_single_char_names
)]

use std::path::PathBuf;
use std::process::Command;

use p2_node::hl_exec_engine::{validate_grids, AssetGrid};

const META: &str = r#"{"universe":[{"name":"BTC","szDecimals":5,"maxLeverage":50},{"name":"ETH","szDecimals":4,"isDelisted":true}]}"#;
const SPOT: &str = r#"{"tokens":[{"name":"USDC","index":0,"szDecimals":8},{"name":"PURR","index":1,"szDecimals":0},{"name":"HYPE","index":150,"szDecimals":2}],"universe":[{"name":"PURR/USDC","tokens":[1,0],"index":0},{"name":"@107","tokens":[150,0],"index":107}]}"#;
const DEXS: &str = r#"[null,{"name":"xyz","fullName":"XYZ"}]"#;
const XYZ: &str =
    r#"{"universe":[{"name":"xyz:XYZ100","szDecimals":3},{"name":"TSLA","szDecimals":2}]}"#;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("p2n-grids-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
    fn put(&self, f: &str, text: &str) -> String {
        let p = self.0.join(f);
        std::fs::write(&p, text).unwrap();
        p.to_str().unwrap().to_owned()
    }
    fn path(&self, f: &str) -> String {
        self.0.join(f).to_str().unwrap().to_owned()
    }
    /// The standard inputs, as flags, writing the answers once.
    fn inputs(&self) -> Vec<String> {
        let (m, s, d, x) = (
            self.put("meta.json", META),
            self.put("spot.json", SPOT),
            self.put("dexs.json", DEXS),
            self.put("xyz.json", XYZ),
        );
        vec![
            "--meta".into(),
            m,
            "--spot-meta".into(),
            s,
            "--perp-dexs".into(),
            d,
            "--dex-meta".into(),
            format!("xyz={x}"),
            "--out".into(),
            self.path("grids.json"),
        ]
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Out {
    code: Option<i32>,
    stderr: String,
}

fn grids(args: &[String]) -> Out {
    let o = Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .arg("grids")
        .args(args)
        .output()
        .unwrap();
    Out {
        code: o.status.code(),
        stderr: String::from_utf8(o.stderr).unwrap(),
    }
}

fn without(args: &[String], flag: &str) -> Vec<String> {
    let i = args.iter().position(|a| a == flag).unwrap();
    let mut v = args.to_vec();
    v.drain(i..i + 2);
    v
}

fn with_value(args: &[String], flag: &str, value: String) -> Vec<String> {
    let i = args.iter().position(|a| a == flag).unwrap();
    let mut v = args.to_vec();
    v[i + 1] = value;
    v
}

#[test]
fn writes_every_asset_with_the_documented_id_and_decimals() {
    let d = Dir::new("golden");
    let a = d.inputs();
    let o = grids(&a);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let text = std::fs::read_to_string(d.path("grids.json")).unwrap();
    let got: Vec<AssetGrid> = serde_json::from_str(&text).unwrap();
    validate_grids(&got).unwrap();
    // (asset, coin, pxDecimals, szDecimals): perps 6 - sz, spot 8 - sz,
    // spot id 10000 + index, builder perp 100000 + dex index * 10000 + index
    // with the dex index the position in perpDexs (null first).
    let want = [
        (0, "BTC", 1, 5),
        (1, "ETH", 2, 4),
        (10_000, "PURR/USDC", 8, 0),
        (10_107, "@107", 6, 2),
        (110_000, "xyz:XYZ100", 3, 3),
        (110_001, "xyz:TSLA", 4, 2),
    ];
    let got: Vec<(u32, &str, u32, u32)> = got
        .iter()
        .map(|g| (g.asset, g.coin.as_str(), g.px_decimals, g.sz_decimals))
        .collect();
    assert_eq!(got, want);
    assert!(text.contains("\"pxDecimals\""), "{text}");
}

#[test]
fn a_missing_answer_is_an_error() {
    let d = Dir::new("missing");
    let a = d.inputs();
    for flag in ["--meta", "--spot-meta", "--perp-dexs", "--out"] {
        let o = grids(&without(&a, flag));
        assert_eq!(o.code, Some(2), "{flag}: {}", o.stderr);
        assert!(o.stderr.contains(flag), "{flag}: {}", o.stderr);
    }
    // perpDexs names xyz but its meta was not saved.
    let o = grids(&without(&a, "--dex-meta"));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("xyz"), "{}", o.stderr);
    assert!(!std::path::Path::new(&d.path("grids.json")).exists());
}

#[test]
fn a_dex_meta_for_a_dex_not_listed_is_an_error() {
    let d = Dir::new("extra");
    let a = d.inputs();
    let x = d.path("xyz.json");
    let o = grids(&with_value(&a, "--dex-meta", format!("xyz={x},abc={x}")));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("abc"), "{}", o.stderr);
}

#[test]
fn a_spot_pair_with_an_unknown_token_is_an_error() {
    let d = Dir::new("token");
    let a = d.inputs();
    let s = d.put(
        "spot2.json",
        r#"{"tokens":[{"name":"USDC","index":0,"szDecimals":8}],"universe":[{"name":"@5","tokens":[9,0],"index":5}]}"#,
    );
    let o = grids(&with_value(&a, "--spot-meta", s));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("@5"), "{}", o.stderr);
}

#[test]
fn sz_decimals_above_the_price_budget_is_an_error() {
    let d = Dir::new("budget");
    let a = d.inputs();
    let m = d.put(
        "meta2.json",
        r#"{"universe":[{"name":"BAD","szDecimals":7}]}"#,
    );
    let o = grids(&with_value(&a, "--meta", m));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("BAD"), "{}", o.stderr);
}

#[test]
fn a_first_dex_that_is_not_null_is_an_error() {
    let d = Dir::new("dexs");
    let a = d.inputs();
    let p = d.put("dexs2.json", r#"[{"name":"xyz"}]"#);
    let o = grids(&with_value(&a, "--perp-dexs", p));
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("perpDexs"), "{}", o.stderr);
}

#[test]
fn a_book_in_a_snapshot_with_no_grid_is_an_error() {
    let d = Dir::new("snap");
    let mut a = d.inputs();
    let ok = d.put("ok.json", r#"[5,[["BTC",[[],[]]],["@107",[[],[]]]]]"#);
    a.extend(["--check-snapshot".to_owned(), ok]);
    let o = grids(&a);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let bad = d.put("bad.json", r#"[5,[["BTC",[[],[]]],["abc:ZZZ",[[],[]]]]]"#);
    let i = a.iter().position(|x| x == "--check-snapshot").unwrap();
    a[i + 1] = bad;
    let o = grids(&a);
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("abc:ZZZ"), "{}", o.stderr);
}

#[test]
fn the_file_reads_back_through_replay_grids() {
    let d = Dir::new("roundtrip");
    // 171 perps with the one the recorded blocks trade at index 170.
    let names: Vec<String> = (0..=170)
        .map(|i| {
            let n = if i == 170 {
                "@170".to_owned()
            } else {
                format!("X{i}")
            };
            format!(r#"{{"name":"{n}","szDecimals":0}}"#)
        })
        .collect();
    let m = d.put(
        "meta3.json",
        &format!(r#"{{"universe":[{}]}}"#, names.join(",")),
    );
    let a = with_value(&d.inputs(), "--meta", m);
    let o = grids(&a);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let data = |f: &str| format!("{}/tests/data/{f}", env!("CARGO_MANIFEST_DIR"));
    let r = Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .args([
            "replay",
            "--engine",
            "hl-exec",
            "--grids",
            &d.path("grids.json"),
        ])
        .args(["--blocks", &data("three_blocks.jsonl")])
        .args(["--diffs", &data("diffs_1000.jsonl")])
        .args([
            "--snapshot-height",
            "999",
            "--passes",
            "5",
            "--prewarm-passes",
            "0",
        ])
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}

/// `--out` naming an input would replace a saved answer with the grid. The
/// file decides, not how its path is written.
#[test]
fn an_output_that_is_an_input_is_refused_and_the_input_kept() {
    let d = Dir::new("alias");
    let mut a = d.inputs();
    a.push("--check-snapshot".into());
    a.push(d.put("snap.json", "[1,[]]"));
    std::fs::create_dir(d.0.join("sub")).unwrap();
    for f in ["meta", "spot", "dexs", "xyz", "snap"] {
        let input = d.path(&format!("{f}.json"));
        let before = std::fs::read(&input).unwrap();
        let hard = d.path(&format!("{f}-hard"));
        std::fs::hard_link(&input, &hard).unwrap();
        let mut outs = vec![input.clone(), d.path(&format!("sub/../{f}.json")), hard];
        #[cfg(unix)]
        {
            let soft = d.path(&format!("{f}-soft"));
            std::os::unix::fs::symlink(&input, &soft).unwrap();
            outs.push(soft);
        }
        for out in outs {
            let o = grids(&with_value(&a, "--out", out.clone()));
            assert_eq!(o.code, Some(1), "{out}: {}", o.stderr);
            assert!(o.stderr.contains("is the input"), "{out}: {}", o.stderr);
            assert_eq!(std::fs::read(&input).unwrap(), before, "{out}");
        }
    }
}

/// A grid file from an earlier run is not an input: it is replaced.
#[test]
fn an_older_output_is_replaced() {
    let d = Dir::new("again");
    let a = d.inputs();
    d.put("grids.json", "old");
    let o = grids(&a);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let text = std::fs::read_to_string(d.path("grids.json")).unwrap();
    assert!(text.contains("\"pxDecimals\""), "{text}");
}
