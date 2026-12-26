//! Load bins, the 200-sample floor and the join with native's times
//! (docs/bench/METHOD.md, B1). Golden values are worked out by hand.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use p2_node::bins::{table, Bin, Sample, Table};
use p2_node::native_times::{by_height, join};
use p2_node::stats::FLOOR;

/// Block `i` holds `i` actions, 50 ms after the one before; ours takes `i` ns
/// (decode included: `i + 1`), native `2 i` ns.
fn window(n: u64) -> Vec<Sample> {
    (0..n)
        .map(|i| Sample {
            height: 1000 + i,
            time_ns: 1_757_289_600_000_000_000 + i * 50_000_000,
            actions: u32::try_from(i).unwrap(),
            counted: true,
            lag_ns: 0,
            exec_ns: i,
            parse_exec_ns: i + 1,
            native_ns: Some(2 * i),
        })
        .collect()
}

fn bin<'a>(t: &'a Table, name: &str) -> &'a Bin {
    t.bins.iter().find(|b| b.name == name).unwrap()
}

#[test]
fn bins_are_cut_as_the_method_says() {
    let mut w = window(20_000);
    // The input order must not matter for the cut.
    w.reverse();
    let t = table(&w, true);
    let names: Vec<_> = t.bins.iter().map(|b| (b.name, b.blocks)).collect();
    assert_eq!(
        names,
        [
            ("idle", 2_000),
            ("expected", 4_000),
            ("peak", 200),
            // 1,000 seconds of 20 blocks, the busiest 10: blocks 19,800 and up.
            ("burst", 200),
            ("all", 20_000)
        ]
    );
    // Nearest rank over 19,800..=19,999: ranks 100, 180, 198, 200.
    for name in ["peak", "burst"] {
        let b = bin(&t, name);
        let e = b.exec.unwrap();
        assert_eq!(
            (e.p50, e.p90, e.p99, e.max),
            (19_899, 19_979, 19_997, 19_999)
        );
        assert_eq!(e.mean, 19_899);
        assert_eq!(b.parse_exec.unwrap().p50, 19_900);
        assert_eq!(b.native.unwrap().p99, 39_994);
        assert_eq!((b.n, b.counted, b.no_native), (200, 200, 0));
    }
    assert_eq!(bin(&t, "idle").exec.unwrap().max, 1_999);
    // Ranks 8,000..12,000.
    let e = bin(&t, "expected").exec.unwrap();
    assert_eq!((e.p50, e.max), (9_999, 11_999));
}

#[test]
fn equal_action_counts_are_split_by_height() {
    let mut w = window(20_000);
    for s in &mut w {
        s.actions = 3;
    }
    let t = table(&w, true);
    assert_eq!(bin(&t, "idle").exec.unwrap().max, 1_999);
    assert_eq!(bin(&t, "peak").exec.unwrap().p50, 19_899);
}

#[test]
fn one_sample_under_the_floor_is_not_measured() {
    assert_eq!(FLOOR, 200);
    let mut w = window(20_000);
    w[19_900].counted = false;
    let t = table(&w, true);
    let b = bin(&t, "peak");
    assert_eq!((b.blocks, b.counted, b.no_native, b.n), (200, 199, 0, 199));
    assert_eq!((b.exec, b.parse_exec, b.native), (None, None, None));

    // No native time: the height leaves both columns and is a counted gap.
    let mut w = window(20_000);
    w[19_900].native_ns = None;
    let t = table(&w, true);
    let b = bin(&t, "peak");
    assert_eq!((b.blocks, b.counted, b.no_native, b.n), (200, 200, 1, 199));
    assert_eq!((b.exec, b.parse_exec, b.native), (None, None, None));
    assert_eq!(bin(&t, "all").n, 19_999);
}

#[test]
fn a_block_that_does_not_count_leaves_no_sample() {
    let mut w = window(20_000);
    w[500].counted = false;
    w[500].parse_exec_ns = u64::MAX;
    w[500].native_ns = Some(u64::MAX);
    let t = table(&w, true);
    let b = bin(&t, "idle");
    assert_eq!(b.n, 1_999);
    assert_eq!(b.parse_exec.unwrap().max, 2_000);
    assert_eq!(b.native.unwrap().max, 3_998);
}

#[test]
fn twenty_blocks_or_none_print_no_percentile() {
    for n in [0, 20] {
        let t = table(&window(n), true);
        let text = t.to_text();
        assert_eq!(t.bins.len(), 5);
        for b in &t.bins {
            assert_eq!((b.exec, b.parse_exec, b.native), (None, None, None));
            let row = text.lines().find(|l| l.starts_with(b.name)).unwrap();
            assert!(row.contains("not measured"), "{text}");
        }
        assert!(!text.contains("median"), "{text}");
    }
    assert!(table(&[], true)
        .to_text()
        .contains("NOT a like-for-like claim"));
}

/// The end check covers the whole run, so a table without a passed one is no
/// claim, however many blocks are compared.
#[test]
fn a_failed_or_missing_end_check_is_named_in_the_table() {
    let t = table(&window(20_000), true);
    let text = |end| t.clone().with_end_state(end).to_text();
    assert!(!text(Some(true)).contains("NOT a like-for-like claim"));
    for (end, why) in [
        (Some(false), "the end check failed"),
        (None, "no end check"),
    ] {
        let words = format!("NOT a like-for-like claim: {why}");
        assert!(text(end).contains(&words), "{}", text(end));
    }
    assert!(t.to_text().contains("no end check"), "missing until given");
}

#[test]
fn under_99_percent_is_a_coverage_report() {
    const WORDS: &str = "NOT a like-for-like claim";
    let mut w = window(20_000);
    for s in w.iter_mut().take(200) {
        s.counted = false;
    }
    let text = table(&w, true).with_end_state(Some(true)).to_text();
    assert!(!text.contains(WORDS), "{text}");
    // Never a claim of its own: what this tool did not check is named.
    assert!(text.contains("node_fills"), "{text}");
    w[200].counted = false;
    let text = table(&w, true).with_end_state(Some(true)).to_text();
    assert!(text.contains(WORDS), "{text}");
    // A height native did not time is not compared either.
    w[200].counted = true;
    w[200].native_ns = None;
    let t = table(&w, true).with_end_state(Some(true));
    assert!(t.to_text().contains(WORDS));
}

#[test]
fn without_native_times_ours_stands_alone() {
    let mut w = window(20_000);
    for s in &mut w {
        s.native_ns = None;
    }
    let t = table(&w, false);
    let b = bin(&t, "peak");
    assert_eq!((b.n, b.no_native), (200, 0));
    assert!(b.exec.is_some() && b.native.is_none());
    let text = t.to_text();
    assert!(text.contains("no --native-times"), "{text}");
    assert!(text.contains("NOT a like-for-like claim"), "{text}");
}

const TIMES: &str = include_str!("data/fast_block_times_3.jsonl");
/// Block times of the fixture's three heights, ns.
const AT: [(u64, u64); 3] = [
    (1_232_430_001, 1_795_479_594_889_311_617),
    (1_232_430_002, 1_795_479_594_969_981_970),
    (1_232_430_003, 1_795_479_595_071_642_782),
];

#[test]
fn native_times_join_by_height() {
    let (all, twice) = by_height(TIMES).unwrap();
    assert!(twice.is_empty());
    let j = join(&AT, &all).unwrap();
    assert_eq!(j, [Some(2_629_160), Some(12_478_919), Some(26_845_330)]);
    // Line order does not matter; a height native did not write is a gap.
    let lines: Vec<&str> = TIMES.lines().collect();
    let (two, _) = by_height(&[lines[2], "", lines[0]].join("\n")).unwrap();
    assert_eq!(
        join(&AT, &two).unwrap(),
        [Some(2_629_160), None, Some(26_845_330)]
    );
}

#[test]
fn a_height_written_twice_has_no_native_time_and_is_named() {
    let first = TIMES.lines().next().unwrap();
    // Also when it is there a third time.
    for more in [first.to_owned(), format!("{first}\n{first}")] {
        let (m, twice) = by_height(&format!("{TIMES}\n{more}\n")).unwrap();
        assert_eq!(twice.into_iter().collect::<Vec<_>>(), [1_232_430_001]);
        assert_eq!(
            join(&AT, &m).unwrap(),
            [None, Some(12_478_919), Some(26_845_330)]
        );
    }
}

#[test]
fn a_bad_line_or_another_block_is_an_error() {
    assert!(by_height("{}").unwrap_err().starts_with("line 1"));
    // Heights shifted by one: the block times say so.
    let shifted = AT.map(|(h, t)| (h + 1, t));
    let e = join(&shifted, &by_height(TIMES).unwrap().0).unwrap_err();
    assert!(e.contains("1232430002") && e.contains("block time"), "{e}");
}
