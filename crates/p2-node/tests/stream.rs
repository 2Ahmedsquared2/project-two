//! A streamed replay (files read block by block) gives the same report as the
//! in-memory one, and refuses bad input the same way.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_node_convert::snapshot::L4Snapshot;
use p2_node::engines::{EchoEngine, NullEngine};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::{load_native_diffs, Replay, ReplayBlock};
use p2_node::source::{Files, Items, RawItems, Slices, Source, SourceError};
use p2_node::timing::{
    paced_pass, paced_pass_from, run_passes, run_passes_from, TimingConfig, Wait,
};

fn data(f: &str) -> String {
    format!("{}/tests/data/{f}", env!("CARGO_MANIFEST_DIR"))
}

fn tmp(name: &str, body: &str) -> String {
    let p = std::env::temp_dir().join(format!("p2n-stream-{name}-{}", std::process::id()));
    std::fs::write(&p, body).unwrap();
    p.to_str().unwrap().to_owned()
}

/// What `replay` did before streaming: everything in memory.
fn in_memory(bpath: &str, dpath: &str, snapshot: u64) -> (Vec<String>, Vec<ReplayBlock>) {
    let lines: Vec<String> = std::fs::read_to_string(bpath)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let diffs =
        load_native_diffs(std::io::BufReader::new(std::fs::File::open(dpath).unwrap())).unwrap();
    let blocks = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let h = snapshot + 1 + u64::try_from(i).unwrap();
            ReplayBlock::new(
                h,
                hl_block::decode_block(l).unwrap(),
                diffs.get(&h).cloned(),
            )
            .unwrap()
        })
        .collect();
    (lines, blocks)
}

fn grids() -> Vec<AssetGrid> {
    vec![AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 3,
    }]
}

use std::time::Duration;

const CFG: TimingConfig = TimingConfig {
    passes: 5,
    prewarm_passes: 1,
    window_blocks: 2,
};

/// Same report text for the plain pass and for every timed pass, and the same
/// per-block rows apart from the clock readings.
fn assert_same<E: p2_node::engine::Engine>(
    bpath: &str,
    dpath: &str,
    snapshot: u64,
    mut new_engine: impl FnMut() -> E,
    paced: bool,
) {
    let (lines, blocks) = in_memory(bpath, dpath, snapshot);
    let files = Files::scan(bpath, dpath, snapshot, false).unwrap();
    assert_eq!(files.len(), blocks.len());
    let a = Replay::run(&mut new_engine(), &blocks, snapshot).unwrap();
    let b = Replay::run_from(&mut new_engine(), &files, snapshot).unwrap();
    assert_eq!(a.to_text(), b.to_text());
    assert_eq!(a.reproduced_heights, b.reproduced_heights);

    let ta = run_passes(&mut new_engine, &lines, &blocks, snapshot, &CFG).unwrap();
    let tb = run_passes_from(&mut new_engine, &files, snapshot, &CFG).unwrap();
    assert_eq!(ta.outputs_matched, tb.outputs_matched);
    for (pa, pb) in ta.passes.iter().zip(&tb.passes) {
        assert_eq!(pa.replay.to_text(), pb.replay.to_text());
        assert_eq!(pa.exec_ns.len(), pb.exec_ns.len());
        let key = |p: &p2_node::timing::Pass| {
            p.rows
                .iter()
                .map(|r| (r.height, r.phase, r.reproduced, r.counted, r.actions))
                .collect::<Vec<_>>()
        };
        assert_eq!(key(pa), key(pb));
    }

    // Paced passes wait the recorded gaps (70 ms a block when generated).
    if !paced {
        return;
    }
    let pa = paced_pass(&mut new_engine(), &lines, &blocks, snapshot, 2, Wait::Spin);
    let pb = paced_pass_from(&mut new_engine(), &files, snapshot, 2, Wait::Spin);
    assert_eq!(pa.is_ok(), pb.is_ok());
    if let (Ok(pa), Ok(pb)) = (pa, pb) {
        assert_eq!(pa.replay.to_text(), pb.replay.to_text());
        assert_eq!(pa.rows.len(), pb.rows.len());
    }
}

#[test]
fn three_blocks_streamed_equals_in_memory() {
    let (b, d) = (data("three_blocks.jsonl"), data("diffs_1000.jsonl"));
    assert_same(&b, &d, 999, || NullEngine, true);
    let (_, blocks) = in_memory(&b, &d, 999);
    let native: Vec<_> = blocks
        .iter()
        .map(|x| (x.native_responses().to_vec(), x.native_diffs().to_vec()))
        .collect();
    assert_same(&b, &d, 999, move || EchoEngine::new(native.clone()), true);
}

#[test]
fn generated_blocks_streamed_equals_in_memory() {
    let (blocks, diffs) = p2_node::gen::generate(300, 1, 7);
    let (b, d) = (tmp("gen-b", &blocks), tmp("gen-d", &diffs));
    let g = grids();
    assert_same(&b, &d, 0, || HlExecEngine::new(&g), false);
    assert_same(&b, &d, 0, || NullEngine, false);
}

#[test]
fn echo_scan_keeps_native_data_only_when_asked() {
    let (b, d) = (data("three_blocks.jsonl"), data("diffs_1000.jsonl"));
    assert_eq!(Files::scan(&b, &d, 999, false).unwrap().natives().len(), 0);
    assert_eq!(Files::scan(&b, &d, 999, true).unwrap().natives().len(), 3);
}

#[test]
fn slices_and_files_agree_on_ids_and_order() {
    let (b, d) = (data("three_blocks.jsonl"), data("diffs_1000.jsonl"));
    let (lines, blocks) = in_memory(&b, &d, 999);
    let files = Files::scan(&b, &d, 999, false).unwrap();
    let from_files: Vec<(u64, u64)> = files.ids().to_vec();
    let from_slices: Vec<(u64, u64)> = blocks
        .iter()
        .map(|x| (x.height(), x.block().time_ns))
        .collect();
    assert_eq!(from_files, from_slices);
    assert_eq!(
        files.first_time_regression(),
        Slices::new(&lines, &blocks).first_time_regression()
    );
}

#[test]
fn diffs_out_of_height_order_fail_loudly() {
    let diffs = std::fs::read_to_string(data("diffs_1000.jsonl")).unwrap();
    let mut l: Vec<&str> = diffs.lines().collect();
    l.reverse();
    let d = tmp("reversed", &l.join("\n"));
    let e = Files::scan(&data("three_blocks.jsonl"), &d, 999, false).unwrap_err();
    let msg = e.to_string();
    assert!(
        msg.contains("no native book diffs") || msg.contains(&d),
        "{msg}"
    );
}

#[test]
fn a_diffs_file_that_goes_back_after_the_blocks_is_refused() {
    // Heights 1000, 1001, 1002 are used; a later line that goes back is read
    // when the scan drains the file, and fails there.
    let diffs = std::fs::read_to_string(data("diffs_1000.jsonl")).unwrap();
    let first = diffs.lines().next().unwrap();
    let d = tmp("goes-back", &format!("{diffs}\n{first}\n"));
    let e = Files::scan(&data("three_blocks.jsonl"), &d, 999, false).unwrap_err();
    assert!(e.to_string().contains(&d), "{e}");
}

#[test]
fn a_height_without_native_diffs_is_refused() {
    let diffs = std::fs::read_to_string(data("diffs_1000.jsonl")).unwrap();
    let first = diffs.lines().next().unwrap();
    let d = tmp("short", first);
    let e = Files::scan(&data("three_blocks.jsonl"), &d, 999, false).unwrap_err();
    assert!(
        e.to_string().contains("no native book diffs for height"),
        "{e}"
    );
}

/// Three generated blocks, scanned; `edit` then changes the lines of the
/// blocks file and of the diffs file, and every kind of pass runs over them.
fn after_an_edit(name: &str, edit: impl Fn(&mut Vec<String>, &mut Vec<String>)) -> [String; 3] {
    let (blocks, diffs) = p2_node::gen::generate(3, 1, 7);
    let (b, d) = (
        tmp(&format!("{name}-b"), &blocks),
        tmp(&format!("{name}-d"), &diffs),
    );
    let files = Files::scan(&b, &d, 0, false).unwrap();
    let own = |s: &str| s.lines().map(str::to_owned).collect::<Vec<_>>();
    let (mut bl, mut dl) = (own(&blocks), own(&diffs));
    edit(&mut bl, &mut dl);
    std::fs::write(&b, bl.join("\n")).unwrap();
    std::fs::write(&d, dl.join("\n")).unwrap();
    let text = |r: Result<(), String>| r.err().unwrap_or_else(|| "no error".to_owned());
    let timed = run_passes_from(&mut || NullEngine, &files, 0, &CFG).map(|_| ());
    let paced = paced_pass_from(&mut NullEngine, &files, 0, 1, Wait::Spin).map(|_| ());
    let plain = Replay::run_from(&mut NullEngine, &files, 0).map(|_| ());
    [
        text(timed.map_err(|e| e.to_string())),
        text(paced.map_err(|e| e.to_string())),
        text(plain.map_err(|e| e.to_string())),
    ]
}

/// The read-ahead takes the raw line only: a line that does not decode is
/// found by the timed decode, so nothing decoded it just before.
#[test]
fn the_first_decode_of_a_line_in_a_pass_is_the_timed_one() {
    let [timed, paced, _] = after_an_edit("undecodable", |b, _| b[1] = "{}".to_owned());
    for e in [timed, paced] {
        assert!(e.contains("line 2 failed to decode in a timed pass"), "{e}");
    }
}

/// The files are read again for every pass. A pass over other blocks than the
/// scan checked is an error, not a shorter or shifted table.
#[test]
fn a_pass_that_differs_from_the_scan_is_an_error() {
    let fewer = after_an_edit("fewer", |b, _| drop(b.pop()));
    let (more_b, more_d) = p2_node::gen::generate(4, 1, 7);
    let more = after_an_edit("more", |b, d| {
        b.push(more_b.lines().nth(3).unwrap().to_owned());
        d.push(more_d.lines().nth(3).unwrap().to_owned());
    });
    // 1 ns later: still the millisecond of native's diffs.
    let time = after_an_edit("time", |b, _| {
        b[2] = b[2].replacen(".210000000", ".210000001", 1);
    });
    for (what, got) in [("fewer", fewer), ("more", more), ("time", time)] {
        for e in got {
            assert!(e.contains("changed since the scan"), "{what}: {e}");
        }
    }
}

/// What `replay` said before streaming, error text included.
fn in_memory_result(bpath: &str, dpath: &str, snapshot: u64) -> Result<Vec<ReplayBlock>, String> {
    let text = std::fs::read_to_string(bpath).unwrap();
    let diffs =
        load_native_diffs(std::io::BufReader::new(std::fs::File::open(dpath).unwrap())).unwrap();
    let mut blocks = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let h = snapshot + 1 + u64::try_from(i).unwrap();
        let b = hl_block::decode_block(l).map_err(|e| format!("{bpath}:{}: {e}", i + 1))?;
        blocks.push(ReplayBlock::new(h, b, diffs.get(&h).cloned()).map_err(|e| e.to_string())?);
    }
    p2_node::replay::validate(&blocks, snapshot).map_err(|e| e.to_string())?;
    Ok(blocks)
}

fn streamed_error(bpath: &str, dpath: &str) -> String {
    Files::scan(bpath, dpath, 0, false).unwrap_err().to_string()
}

/// `text` with line `i` (from 0) changed by `f`; `None` drops the line.
fn edit_line(text: &str, i: usize, f: impl Fn(&str) -> Option<String>) -> String {
    text.lines()
        .enumerate()
        .filter_map(|(n, l)| if n == i { f(l) } else { Some(l.to_owned()) })
        .fold(String::new(), |s, l| s + &l + "\n")
}

/// The book native ends with when every event is a `new`, as an L4 snapshot.
fn end_snapshot(diffs: &str, height: u64) -> L4Snapshot {
    let (mut bids, mut asks) = (Vec::new(), Vec::new());
    for l in diffs.lines() {
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        for e in v["events"].as_array().unwrap() {
            let px: u64 = e["px"]
                .as_str()
                .unwrap()
                .trim_end_matches(".0")
                .parse()
                .unwrap();
            let oid = e["oid"].as_u64().unwrap();
            let sz = e["raw_book_diff"]["new"]["sz"].as_str().unwrap();
            let side = e["side"].as_str().unwrap();
            let text = format!(
                r#"["{}",{{"coin":"BTC","side":"{side}","limitPx":"{px}","sz":"{sz}","oid":{oid},"timestamp":1000,"triggerCondition":"N/A","isTrigger":false,"triggerPx":"0.0","children":[],"isPositionTpsl":false,"reduceOnly":false,"orderType":"Limit","origSz":"{sz}","tif":"Alo","cloid":null}}]"#,
                e["user"].as_str().unwrap()
            );
            if side == "B" {
                bids.push((u64::MAX - px, oid, text));
            } else {
                asks.push((px, oid, text));
            }
        }
    }
    let join = |mut v: Vec<(u64, u64, String)>| {
        v.sort();
        v.into_iter().map(|x| x.2).collect::<Vec<_>>().join(",")
    };
    L4Snapshot::from_json(&format!(
        r#"[{height},[["BTC",[[{}],[{}]]]]]"#,
        join(bids),
        join(asks)
    ))
    .unwrap()
}

/// Native refuses one order that our engine rests (it has no margin model), so
/// the replay resyncs there: same counters, same rows, same final book.
#[test]
fn a_resync_streamed_equals_in_memory() {
    let (blocks, diffs) = p2_node::gen::generate(60, 1, 7);
    let blocks = edit_line(&blocks, 30, |l| {
        let (head, rest) = l.split_once(r#"{"resting":"#).unwrap();
        let (_, tail) = rest.split_once("}}").unwrap();
        Some(format!(
            r#"{head}{{"error":"Insufficient margin to place order. asset=0"}}{tail}"#
        ))
    });
    let diffs = edit_line(&diffs, 30, |l| {
        Some(format!(
            r#"{}"events":[]}}"#,
            l.split_once(r#""events":"#).unwrap().0
        ))
    });
    // Native prints a price with its ".0"; the generator does not.
    let diffs = diffs.replace(r#"","raw_book_diff""#, r#".0","raw_book_diff""#);
    let (b, d) = (tmp("resync-b", &blocks), tmp("resync-d", &diffs));
    let g = grids();
    let new = || {
        let empty = L4Snapshot::from_json(r#"[0,[["BTC",[[],[]]]]]"#).unwrap();
        HlExecEngine::from_snapshot(&g, &empty, 0, &NextOid::given(1_000_001))
            .unwrap()
            .0
    };
    assert_same(&b, &d, 0, new, false);

    let (_, mem) = in_memory(&b, &d, 0);
    let files = Files::scan(&b, &d, 0, false).unwrap();
    let (mut ea, mut eb) = (new(), new());
    let ra = Replay::run(&mut ea, &mem, 0).unwrap();
    let rb = Replay::run_from(&mut eb, &files, 0).unwrap();
    assert!(ra.resynced > 0, "nothing was resynced: {}", ra.to_text());
    assert!(ra.reproduced > 30, "{}", ra.to_text());
    assert!(!ra.reproduced_heights.contains(&31));
    assert_eq!(format!("{ra:?}"), format!("{rb:?}"));
    let end = end_snapshot(&diffs, 60);
    for (e, r) in [(&ea, &ra), (&eb, &rb)] {
        let c = e.end_check(&end, r.last_height);
        assert!(c.passed(), "{}", c.to_text());
        assert_eq!(c.orders, 59);
    }
}

#[test]
fn a_gap_in_the_heights_is_refused_the_same_way() {
    let (blocks, diffs) = p2_node::gen::generate(60, 1, 7);
    let gap = tmp("gap-b", &edit_line(&blocks, 30, |_| None));
    let d = tmp("gap-d", &diffs);
    let e = in_memory_result(&gap, &d, 0).unwrap_err();
    assert!(e.contains("31"), "{e}");
    assert_eq!(streamed_error(&gap, &d), e);
    // The height is missing in both files.
    let d = tmp("gap-d2", &edit_line(&diffs, 30, |_| None));
    assert!(in_memory_result(&gap, &d, 0).is_err());
    let e = streamed_error(&gap, &d);
    assert!(e.contains("no native book diffs for height 31"), "{e}");
}

/// Counts the blocks it was given.
struct Counting(u64);

impl p2_node::engine::Engine for Counting {
    fn execute_block(
        &mut self,
        time_ns: u64,
        actions: &[p2_node::engine::UserAction<'_>],
    ) -> p2_node::engine::BlockOutcome {
        self.0 += 1;
        NullEngine.execute_block(time_ns, actions)
    }
    fn resync(&mut self, _: u64, _: &[hl_node_convert::node::BookDiff]) {}
}

/// The scan reads the whole file before any block runs, so a damaged line is
/// found first: the command exits 1 and writes no result.
#[test]
fn a_damaged_line_is_found_before_any_block_runs() {
    let (blocks, diffs) = p2_node::gen::generate(60, 1, 7);
    let half = |l: &str| Some(l[..l.len() / 2].to_owned());
    let (b, d) = (
        tmp("bad-b", &edit_line(&blocks, 30, half)),
        tmp("bad-d", &diffs),
    );
    let e = in_memory_result(&b, &d, 0).unwrap_err();
    assert!(e.contains(":31: "), "{e}");
    assert_eq!(streamed_error(&b, &d), e);

    let out = format!("{b}-out");
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .args(["replay", "--blocks", &b, "--diffs", &d])
        .args(["--snapshot-height", "0", "--engine", "null", "--out", &out])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains(&e));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "");
    assert!(!std::path::Path::new(&out).join("report.txt").exists());
}

/// A file that changes after the scan: blocks did run by then, and the run
/// ends as an error, never as a shorter result.
#[test]
fn a_file_damaged_or_cut_short_after_the_scan_is_an_error() {
    let (blocks, diffs) = p2_node::gen::generate(60, 1, 7);
    let d = tmp("late-d", &diffs);
    let damaged = edit_line(&blocks, 30, |l| Some(l[..l.len() / 2].to_owned()));
    let short = blocks
        .lines()
        .take(30)
        .fold(String::new(), |s, l| s + l + "\n");
    for (name, text) in [("late-damaged", damaged), ("late-short", short)] {
        let b = tmp(name, &blocks);
        let files = Files::scan(&b, &d, 0, false).unwrap();
        std::fs::write(&b, text).unwrap();
        let mut e = Counting(0);
        assert!(Replay::run_from(&mut e, &files, 0).is_err(), "{name}");
        assert_eq!(e.0, 30, "{name}");
        let timed = run_passes_from(&mut || NullEngine, &files, 0, &CFG);
        assert!(timed.is_err(), "{name}");
    }
}

/// Blocks in memory whose reader sleeps before it hands out each one.
struct Slow<'a>(Slices<'a>, Duration);

impl Source for Slow<'_> {
    fn open(&self) -> Result<Items<'_>, SourceError> {
        Ok(Box::new(
            self.0.open()?.inspect(|_| std::thread::sleep(self.1)),
        ))
    }
    fn open_raw(&self) -> Result<RawItems<'_>, SourceError> {
        Ok(Box::new(
            self.0.open_raw()?.inspect(|_| std::thread::sleep(self.1)),
        ))
    }
    fn id(&self, index: usize) -> Option<(u64, u64)> {
        self.0.id(index)
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn first_time_regression(&self) -> Option<u64> {
        self.0.first_time_regression()
    }
}

/// Reading is outside both timed spans. Medians, so that one preemption on a
/// busy machine does not decide; a read inside a span would add 20 ms to all.
#[test]
fn a_slow_read_is_in_no_timed_span() {
    let (blocks, diffs) = p2_node::gen::generate(15, 1, 7);
    let (lines, mem) = in_memory(&tmp("slow-b", &blocks), &tmp("slow-d", &diffs), 0);
    let fast = Slices::new(&lines, &mem);
    let cfg = TimingConfig {
        prewarm_passes: 0,
        ..CFG
    };
    let g = grids();
    let medians = |src: &dyn Source| {
        let t = run_passes_from(&mut || HlExecEngine::new(&g), src, 0, &cfg).unwrap();
        let rows = || t.passes.iter().flat_map(|p| &p.rows);
        let mid = |mut v: Vec<u64>| {
            v.sort_unstable();
            v[v.len() / 2]
        };
        (
            mid(rows().map(|r| r.exec_ns).collect()),
            mid(rows().map(|r| r.parse_exec_ns).collect()),
        )
    };
    let (a, b) = (
        medians(&fast),
        medians(&Slow(fast, Duration::from_millis(20))),
    );
    let margin = 10_000_000;
    assert!(b.0 < a.0 + margin, "exec_ns {} against {}", b.0, a.0);
    assert!(b.1 < a.1 + margin, "parse_exec_ns {} against {}", b.1, a.1);
}

/// Blocks are 70 ms apart and each read takes 100 ms: block i is released at
/// least 30 ms times i late, and its spans do not show it.
#[test]
fn a_slow_read_shows_as_lag_in_a_paced_pass() {
    let (blocks, diffs) = p2_node::gen::generate(6, 1, 7);
    let (lines, mem) = in_memory(&tmp("lag-b", &blocks), &tmp("lag-d", &diffs), 0);
    let src = Slow(Slices::new(&lines, &mem), Duration::from_millis(100));
    let p = paced_pass_from(&mut NullEngine, &src, 0, 1, Wait::Sleep).unwrap();
    assert!(p.rows[5].lag_ns >= 150_000_000, "{}", p.rows[5].lag_ns);
}
