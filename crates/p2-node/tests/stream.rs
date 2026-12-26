//! A streamed replay (files read block by block) gives the same report as the
//! in-memory one, and refuses bad input the same way.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use p2_node::engines::{EchoEngine, NullEngine};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use p2_node::replay::{load_native_diffs, Replay, ReplayBlock};
use p2_node::source::{Files, Slices, Source};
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
