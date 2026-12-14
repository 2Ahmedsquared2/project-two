//! Seeding the engine from a native L4 snapshot and checking the whole final
//! book against a native snapshot. Addresses and oids are made up.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_block::decode_block;
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid, Unmodelled};
use p2_node::replay::{load_native_diffs, verdict_label, LabelFacts, Replay, ReplayBlock};
use std::process::Command;

const H: u64 = 10;
const CLOID: &str = "0x00000000000000000000000000000abc";

fn user(n: u8) -> String {
    format!("0x{}", format!("{n:02x}").repeat(20))
}

fn grid() -> AssetGrid {
    AssetGrid {
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 3,
    }
}

/// `(user, oid, cloid)` listed front of queue first.
type Ord = (u8, u64, Option<&'static str>);

fn snap_order(o: &Ord, side: &str, px: &str, sz: &str, extra: (&str, bool)) -> String {
    let cloid = o.2.map_or("null".into(), |c| format!("\"{c}\""));
    format!(
        r#"["{}",{{"coin":"BTC","side":"{side}","limitPx":"{px}","sz":"{sz}","oid":{},"timestamp":1000,"triggerCondition":"N/A","isTrigger":{},"triggerPx":"0.0","children":[],"isPositionTpsl":false,"reduceOnly":{},"orderType":"Limit","origSz":"{sz}","tif":"Gtc","cloid":{cloid}}}]"#,
        user(o.0),
        o.1,
        extra.0 == "trigger",
        extra.1
    )
}

/// A snapshot at `height` with bids at 100.0 and 99.5 and asks at 101.0.
fn snapshot(height: u64, b100: &[Ord], b995: &[Ord], asks: &[Ord], sz: &str) -> String {
    let join = |v: Vec<String>| v.join(",");
    let bids = join(
        b100.iter()
            .map(|o| snap_order(o, "B", "100.0", sz, ("", false)))
            .chain(
                b995.iter()
                    .map(|o| snap_order(o, "B", "99.5", "0.5", ("", false))),
            )
            .collect(),
    );
    let asks = join(
        asks.iter()
            .map(|o| snap_order(o, "A", "101.0", "1.0", ("", false)))
            .collect(),
    );
    format!(r#"[{height},[["BTC",[[{bids}],[{asks}]]]]]"#)
}

const SIG: &str = r#"{"r":"0x1111111111111111111111111111111111111111111111111111111111111111","s":"0x2222222222222222222222222222222222222222222222222222222222222222","v":27}"#;

fn block_line(h: u64, acts: &[(u8, &str, &str)]) -> String {
    let actions: Vec<String> = acts
        .iter()
        .enumerate()
        .map(|(i, a)| {
            format!(
                r#"{{"signature":{SIG},"action":{},"nonce":{}}}"#,
                a.1,
                1_757_289_600_000 + h * 100 + u64::try_from(i).unwrap()
            )
        })
        .collect();
    let resps: Vec<String> = acts
        .iter()
        .map(|a| format!(r#"{{"user":"{}","res":{}}}"#, user(a.0), a.2))
        .collect();
    format!(
        r#"{{"abci_block":{{"time":"2025-09-08T00:00:{:02}.{:03}000000","round":{},"parent_round":{},"proposer":"0x{}","hardfork":{{"version":57,"round":1}},"signed_action_bundles":[["0x{}",{{"signed_actions":[{}],"broadcaster":"0x{}","broadcaster_nonce":{h}}}]]}},"resps":{{"Full":[["0x{}",[{}]]]}}}}"#,
        h % 60,
        h * 7 % 1000,
        h + 1_000_000,
        h + 999_999,
        "05".repeat(20),
        "b4".repeat(32),
        actions.join(","),
        "07".repeat(20),
        "b4".repeat(32),
        resps.join(",")
    )
}

fn diffs_line(h: u64, events: &[String]) -> String {
    format!(
        r#"{{"local_time":"2025-09-08T00:00:{:02}.{:03}","block_time":"2025-09-08T00:00:{:02}.{:03}","block_number":{h},"events":[{}]}}"#,
        h % 60,
        h * 7 % 1000,
        h % 60,
        h * 7 % 1000,
        events.join(",")
    )
}

fn ev(u: u8, oid: u64, side: &str, px: &str, diff: &str) -> String {
    format!(
        r#"{{"user":"{}","oid":{oid},"coin":"BTC","side":"{side}","px":"{px}","raw_book_diff":{diff}}}"#,
        user(u)
    )
}

const CANCEL_OK: &str =
    r#"{"status":"ok","response":{"type":"cancel","data":{"statuses":["success"]}}}"#;

/// Block 11: user 4 rests a bid (oid 5), user 2 cancels oid 2. Block 12:
/// user 1 cancels oid 1 by its cloid.
fn blocks_and_diffs() -> (String, String) {
    let new_order = r#"{"type":"order","orders":[{"a":0,"b":true,"p":"99.5","s":"0.5","r":false,"t":{"limit":{"tif":"Gtc"}}}],"grouping":"na"}"#;
    let resting = r#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":5}}]}}}"#;
    let c2 = r#"{"type":"cancel","cancels":[{"a":0,"o":2}]}"#;
    let c1 = format!(r#"{{"type":"cancelByCloid","cancels":[{{"asset":0,"cloid":"{CLOID}"}}]}}"#);
    let b11 = block_line(H + 1, &[(4, new_order, resting), (2, c2, CANCEL_OK)]);
    let b12 = block_line(H + 2, &[(1, &c1, CANCEL_OK)]);
    let d11 = diffs_line(
        H + 1,
        &[
            // Native's order inside a bundle: cancels before GTC orders.
            ev(2, 2, "B", "100.0", r#""remove""#),
            ev(4, 5, "B", "99.5", r#"{"new":{"sz":"0.5"}}"#),
        ],
    );
    let d12 = diffs_line(H + 2, &[ev(1, 1, "B", "100.0", r#""remove""#)]);
    (format!("{b11}\n{b12}\n"), format!("{d11}\n{d12}\n"))
}

fn seed_book(sz: &str) -> String {
    snapshot(
        H,
        &[(1, 1, Some(CLOID)), (2, 2, None), (3, 3, None)],
        &[],
        &[(5, 4, None)],
        sz,
    )
}

fn end_book(sz: &str) -> String {
    snapshot(H + 2, &[(3, 3, None)], &[(4, 5, None)], &[(5, 4, None)], sz)
}

fn blocks() -> Vec<ReplayBlock> {
    let (b, d) = blocks_and_diffs();
    let diffs = load_native_diffs(d.as_bytes()).unwrap();
    b.lines()
        .enumerate()
        .map(|(i, l)| {
            let h = H + 1 + u64::try_from(i).unwrap();
            ReplayBlock::new(h, decode_block(l).unwrap(), diffs.get(&h).cloned()).unwrap()
        })
        .collect()
}

fn seeded(text: &str) -> (HlExecEngine, p2_node::hl_exec_engine::SeedReport) {
    let s = L4Snapshot::from_json(text).unwrap();
    HlExecEngine::from_snapshot(&[grid()], &s, H, &NextOid::derive(&blocks()).unwrap()).unwrap()
}

fn end(e: &HlExecEngine, text: &str) -> p2_node::hl_exec_engine::EndCheck {
    e.end_check(&L4Snapshot::from_json(text).unwrap(), Some(H + 2))
}

#[test]
fn seeded_replay_reproduces_every_block_and_passes_the_end_check() {
    let (mut e, rep) = seeded(&seed_book("1.0"));
    assert_eq!(rep.loaded, 4);
    assert_eq!(rep.skipped(), 0);
    assert_eq!(rep.next_oid, 5);
    assert!(
        rep.next_oid_source.contains("derived"),
        "{}",
        rep.next_oid_source
    );
    assert_eq!(rep.priority_unknown, 4, "snapshots carry no priority");
    let r = Replay::run(&mut e, &blocks(), H).unwrap();
    assert!(r.resynced == 0, "{}", r.to_text());
    assert_eq!((r.reproduced, r.blocks_with_unsupported), (2, 0));
    let c = end(&e, &end_book("1.0"));
    assert_eq!(c.difference, None);
    assert_eq!((c.books, c.orders), (1, 3));
    assert!(c.passed());
}

#[test]
fn a_changed_size_or_queue_place_fails_the_end_check() {
    let (mut e, _) = seeded(&seed_book("1.0"));
    Replay::run(&mut e, &blocks(), H).unwrap();
    // Size: native's order 3 has 2.0 left, ours 1.0.
    let c = end(&e, &end_book("2.0"));
    assert!(!c.passed());
    assert!(c.difference.as_deref().unwrap().contains("oid 3"), "{c:?}");
    // Queue place: two orders swapped at one price.
    let swapped = snapshot(
        H + 2,
        &[(8, 8, None), (3, 3, None)],
        &[(4, 5, None)],
        &[(5, 4, None)],
        "1.0",
    );
    let (mut e2, _) = seeded(&snapshot(
        H,
        &[(1, 1, Some(CLOID)), (2, 2, None), (3, 3, None)],
        &[],
        &[(5, 4, None)],
        "1.0",
    ));
    Replay::run(&mut e2, &blocks(), H).unwrap();
    let c = end(&e2, &swapped);
    assert!(!c.passed(), "{c:?}");
    let order_swap = snapshot(
        H + 2,
        &[(3, 3, None)],
        &[(4, 5, None)],
        &[(5, 4, None)],
        "1.0",
    );
    assert!(end(&e2, &order_swap).passed());
}

#[test]
fn queue_order_alone_is_compared() {
    // Seed with oids 2 then 3 in front; native's end has 3 behind a new oid.
    let (e, _) = seeded(&snapshot(
        H,
        &[(2, 2, None), (3, 3, None), (1, 1, Some(CLOID))],
        &[],
        &[],
        "1.0",
    ));
    let same = snapshot(
        H + 2,
        &[(2, 2, None), (3, 3, None), (1, 1, None)],
        &[],
        &[],
        "1.0",
    );
    let swapped = snapshot(
        H + 2,
        &[(3, 3, None), (2, 2, None), (1, 1, None)],
        &[],
        &[],
        "1.0",
    );
    assert!(end(&e, &same).passed());
    let c = end(&e, &swapped);
    assert!(!c.passed());
    assert!(c.difference.unwrap().contains("position 0"));
}

#[test]
fn a_wrong_height_is_refused() {
    let s = L4Snapshot::from_json(&snapshot(H + 1, &[(1, 1, None)], &[], &[], "1.0")).unwrap();
    let e = HlExecEngine::from_snapshot(&[grid()], &s, H, &NextOid::given(9)).err();
    assert!(e.unwrap().contains("height"));
    // End snapshot at the wrong height fails, books compared 0.
    let (e, _) = seeded(&seed_book("1.0"));
    let c = e.end_check(
        &L4Snapshot::from_json(&end_book("1.0")).unwrap(),
        Some(H + 5),
    );
    assert!(!c.passed());
    assert!(c.difference.unwrap().contains("height"));
}

#[test]
fn a_zero_book_end_snapshot_fails() {
    let (e, _) = seeded(&seed_book("1.0"));
    let c = end(&e, &format!("[{},[]]", H + 2));
    assert_eq!(c.books, 0);
    assert!(!c.passed());
}

/// Native holds a second main perp book that has an order and no grid: it was
/// not compared, so the whole book was not found equal.
#[test]
fn a_native_book_with_orders_and_no_grid_is_a_difference() {
    let (e, _) = seeded(&seed_book("1.0"));
    let eth = snap_order(&(9, 30, None), "A", "5.0", "1.0", ("", false)).replace("BTC", "ETH");
    let btc = seed_book("1.0").replacen(&format!("[{H},["), &format!("[{},[", H + 2), 1);
    assert!(end(&e, &btc).passed(), "equal without the second book");
    let with_eth = format!(
        r#"{},["ETH",[[],[{eth}]]]]]"#,
        btc.strip_suffix("]]").unwrap()
    );
    let c = end(&e, &with_eth);
    assert!(!c.passed(), "{c:?}");
    let d = c.difference.unwrap();
    assert!(d.contains("ETH: 1 native orders"), "{d}");
    assert!(d.contains("not compared"), "{d}");
}

/// No grids and an empty snapshot: nothing differs, and nothing was compared.
#[test]
fn an_end_check_that_compared_no_book_does_not_pass() {
    let c = HlExecEngine::new(&[]).end_check(
        &L4Snapshot::from_json(&format!("[{H},[]]")).unwrap(),
        Some(H),
    );
    assert_eq!((c.books, c.orders, c.difference.as_ref()), (0, 0, None));
    assert!(!c.passed());
    assert!(c.to_text().contains("FAILED: no book was compared"));
}

#[test]
fn orders_the_engine_cannot_hold_are_counted_and_block_the_label() {
    // A trigger order, a reduce-only order and an order of a coin with no grid.
    let trig = snap_order(&(9, 20, None), "A", "110.0", "1.0", ("trigger", false));
    let red = snap_order(&(9, 21, None), "A", "111.0", "1.0", ("", true));
    let text = format!(
        r#"[{H},[["BTC",[[{}],[{trig},{red}]]],["ETH",[[],[{}]]]]]"#,
        snap_order(&(1, 1, None), "B", "100.0", "1.0", ("", false)),
        snap_order(&(9, 30, None), "A", "5.0", "1.0", ("", false)).replace("BTC", "ETH"),
    );
    let (_, rep) = seeded(&text);
    assert_eq!(
        (rep.loaded, rep.trigger, rep.reduce_only, rep.unknown_coin),
        (1, 1, 1, 1)
    );
    assert_eq!(rep.skipped(), 3);
    let facts = LabelFacts {
        seeded: true,
        seed_skipped: rep.skipped(),
        end_state: Some((true, H + 2)),
        resynced: 0,
        unsupported_blocks: 0,
        ..LabelFacts::default()
    };
    let l = verdict_label(2, 2, &facts);
    assert!(!l.starts_with("like-for-like"), "{l}");
    assert!(l.contains("3 seed orders the engine cannot hold"), "{l}");
}

/// `text` with one more book that holds `n` asks.
fn with_book(text: &str, coin: &str, n: u64) -> String {
    let asks: Vec<String> = (0..n)
        .map(|i| snap_order(&(9, 100 + i, None), "A", "5.0", "1.0", ("", false)))
        .collect();
    let asks = asks.join(",").replace("BTC", coin);
    format!(
        r#"{},["{coin}",[[],[{asks}]]]]]"#,
        text.strip_suffix("]]").unwrap()
    )
}

/// `text` with two builder perp books (3 orders) and one outcome book (1).
fn with_unmodelled(text: &str) -> String {
    let t = with_book(&with_book(text, "test:ABC", 2), "test:XYZ", 1);
    with_book(&t, "#10", 1)
}

const UNMODELLED: Unmodelled = Unmodelled {
    builder_books: 2,
    builder_orders: 3,
    outcome_books: 1,
    outcome_orders: 1,
};
const NOT_COMPARED: &str =
    "NOT compared: 2 builder perp books with 3 orders, 1 outcome market books with 1 orders";

#[test]
fn books_we_do_not_model_are_named_and_the_others_still_compared() {
    let seed = L4Snapshot::from_json(&with_unmodelled(&seed_book("1.0"))).unwrap();
    let next = NextOid::given(5);
    let (mut e, rep) = HlExecEngine::from_snapshot(&[grid()], &seed, H, &next).unwrap();
    assert_eq!((rep.loaded, rep.unknown_coin), (4, 0));
    assert_eq!(rep.unmodelled, UNMODELLED);
    assert_eq!((rep.skipped(), rep.skipped_modelled()), (4, 0));
    assert!(rep.to_text().contains("2 builder perp books"));
    Replay::run(&mut e, &blocks(), H).unwrap();
    let c = end(&e, &with_unmodelled(&end_book("1.0")));
    assert!(c.passed(), "{c:?}");
    assert_eq!((c.books, c.orders, c.unmodelled), (1, 3, UNMODELLED));
    let t = c.to_text();
    assert!(t.contains(NOT_COMPARED), "{t}");
    assert!(!t.contains("whole book"), "{t}");
    // A difference in a book we model is still one.
    let c = end(&e, &with_unmodelled(&end_book("2.0")));
    assert!(!c.passed());
    assert!(c.difference.unwrap().contains("oid 3"));
}

/// A builder perp with a grid is a book we model: it is compared.
#[test]
fn a_builder_perp_with_a_grid_is_compared() {
    let abc = AssetGrid {
        asset: 110_000,
        coin: "test:ABC".into(),
        ..grid()
    };
    let seed = L4Snapshot::from_json(&with_book(&seed_book("1.0"), "test:ABC", 2)).unwrap();
    let (e, rep) =
        HlExecEngine::from_snapshot(&[grid(), abc], &seed, H, &NextOid::given(500)).unwrap();
    assert_eq!((rep.loaded, rep.unmodelled), (6, Unmodelled::default()));
    let c = e.end_check(&seed, Some(H));
    assert!(c.passed(), "{c:?}");
    assert_eq!((c.books, c.orders), (2, 6));
    let fewer = with_book(&seed_book("1.0"), "test:ABC", 1);
    let c = e.end_check(&L4Snapshot::from_json(&fewer).unwrap(), Some(H));
    assert!(c.difference.unwrap().contains("test:ABC ask position 1"));
}

#[test]
fn label_says_what_was_compared() {
    let all = LabelFacts {
        seeded: true,
        end_state: Some((true, 12)),
        compared: (7, 90),
        ..LabelFacts::default()
    };
    let l = verdict_label(5, 5, &all);
    assert!(l.starts_with("like-for-like: per-block"), "{l}");
    assert!(l.contains("7 books, 90 orders compared"), "{l}");
    let part = LabelFacts {
        unmodelled: UNMODELLED,
        ..all
    };
    let l = verdict_label(5, 5, &part);
    assert!(
        l.starts_with("like-for-like on the modelled books only: "),
        "{l}"
    );
    assert!(l.contains("7 books, 90 orders compared"), "{l}");
    assert!(l.contains(NOT_COMPARED), "{l}");
    let l = verdict_label(
        5,
        5,
        &LabelFacts {
            resynced: 1,
            ..part
        },
    );
    assert!(l.starts_with("NOT like-for-like"), "{l}");
    assert!(l.contains(NOT_COMPARED), "{l}");
}

#[test]
fn cli_labels_a_run_with_unmodelled_books_by_what_it_compared() {
    let end = with_unmodelled(&end_book("1.0"));
    // Books that are in only one of the two snapshots are named too.
    for seed in [with_unmodelled(&seed_book("1.0")), seed_book("1.0")] {
        let o = cli(Some(&seed), Some(&end), "10");
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{out}");
        assert!(
            out.contains("like-for-like on the modelled books only: per-block outputs matched 2/2"),
            "{out}"
        );
        assert!(out.contains("1 books, 3 orders compared"), "{out}");
        assert!(out.contains(NOT_COMPARED), "{out}");
        assert!(!out.contains("final book equals native's\n"), "{out}");
    }
}

#[test]
fn next_oid_must_clear_the_resting_oids() {
    let s = L4Snapshot::from_json(&seed_book("1.0")).unwrap();
    let e = HlExecEngine::from_snapshot(&[grid()], &s, H, &NextOid::given(3)).err();
    assert!(e.is_some());
    let (_, rep) = HlExecEngine::from_snapshot(&[grid()], &s, H, &NextOid::given(77)).unwrap();
    assert_eq!(rep.next_oid, 77);
    assert!(rep.next_oid_source.contains("given"));
}

#[test]
fn label_names_the_failed_condition() {
    let ok = LabelFacts {
        seeded: true,
        seed_skipped: 0,
        end_state: Some((true, 12)),
        resynced: 0,
        unsupported_blocks: 0,
        ..LabelFacts::default()
    };
    let l = verdict_label(5, 5, &ok);
    assert!(l.starts_with("like-for-like"), "{l}");
    let cases = [
        (
            LabelFacts {
                seeded: false,
                ..ok.clone()
            },
            "not seeded",
        ),
        (
            LabelFacts {
                end_state: None,
                ..ok.clone()
            },
            "end-state check not run",
        ),
        (
            LabelFacts {
                end_state: Some((false, 12)),
                ..ok.clone()
            },
            "DIFFERS",
        ),
        (
            LabelFacts {
                resynced: 2,
                ..ok.clone()
            },
            "2 blocks resynced",
        ),
        (
            LabelFacts {
                unsupported_blocks: 1,
                ..ok.clone()
            },
            "1 blocks with an unsupported action",
        ),
    ];
    for (f, want) in cases {
        let l = verdict_label(5, 5, &f);
        assert!(l.starts_with("NOT like-for-like"), "{l}");
        assert!(l.contains(want), "{l} / {want}");
    }
}

fn cli(seed: Option<&str>, end_snap: Option<&str>, seed_height: &str) -> std::process::Output {
    let btc = r#"[{"asset":0,"coin":"BTC","pxDecimals":1,"szDecimals":3}]"#;
    cli_grids(btc, seed, end_snap, seed_height)
}

fn cli_grids(
    grids: &str,
    seed: Option<&str>,
    end_snap: Option<&str>,
    seed_height: &str,
) -> std::process::Output {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "p2n-seed-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (b, d) = blocks_and_diffs();
    let w = |n: &str, t: &str| {
        let p = dir.join(n);
        std::fs::write(&p, t).unwrap();
        p.to_str().unwrap().to_owned()
    };
    let grids = w("g.json", grids);
    let mut args = vec![
        "replay".to_owned(),
        "--blocks".into(),
        w("b.jsonl", &b),
        "--diffs".into(),
        w("d.jsonl", &d),
        "--snapshot-height".into(),
        seed_height.into(),
        "--passes".into(),
        "5".into(),
        "--prewarm-passes".into(),
        "0".into(),
        "--engine".into(),
        "hl-exec".into(),
        "--grids".into(),
        grids,
    ];
    if let Some(s) = seed {
        args.extend(["--seed-snapshot".into(), w("s.json", s)]);
    }
    if let Some(s) = end_snap {
        args.extend(["--end-snapshot".into(), w("e.json", s)]);
    }
    let o = Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .args(&args)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    o
}

#[test]
fn cli_prints_like_for_like_only_after_seed_and_end_check() {
    let o = cli(Some(&seed_book("1.0")), Some(&end_book("1.0")), "10");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        out.contains("like-for-like: per-block outputs matched 2/2"),
        "{out}"
    );
    assert!(out.contains("next oid 5 (derived"), "{out}");
    assert!(
        out.contains("end check: 1 books, 3 orders compared"),
        "{out}"
    );
    assert!(!out.contains("NOT"), "{out}");
}

#[test]
fn cli_exits_nonzero_on_a_difference_and_on_a_wrong_seed_height() {
    let o = cli(Some(&seed_book("1.0")), Some(&end_book("2.0")), "10");
    assert_eq!(o.status.code(), Some(1));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("end check FAILED"), "{out}");
    assert!(out.contains("NOT like-for-like"), "{out}");
    // Seed file is at height 10, the run says 9.
    let o = cli(Some(&seed_book("1.0")), None, "9");
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("height"));
    // No seed: the end check cannot make it like-for-like.
    let o = cli(None, Some(&end_book("1.0")), "10");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("NOT like-for-like"), "{out}");
    assert!(out.contains("not seeded"), "{out}");
}

/// D1 from the command line: the run passes, and its label names the coin.
#[test]
fn cli_names_a_coin_missing_from_natives_snapshot() {
    let two = r#"[{"asset":1,"coin":"ETH","pxDecimals":1,"szDecimals":3},{"asset":0,"coin":"BTC","pxDecimals":1,"szDecimals":3}]"#;
    let o = cli_grids(two, Some(&seed_book("1.0")), Some(&end_book("1.0")), "10");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let label = out
        .lines()
        .find(|l| l.contains("like-for-like"))
        .unwrap_or_default();
    assert!(
        label.contains("like-for-like on the modelled books only")
            && label.contains("not in native's snapshot: ETH"),
        "{out}"
    );
}

fn eth_grid() -> AssetGrid {
    AssetGrid {
        asset: 1,
        coin: "ETH".into(),
        ..grid()
    }
}

/// D1. A coin we hold a grid for and native's end snapshot does not list (a
/// delisted coin). Our book of it is empty: the rest is compared, the coin is
/// named, nothing fails.
#[test]
fn a_coin_missing_from_natives_snapshot_with_an_empty_book_is_named_not_failed() {
    let s = L4Snapshot::from_json(&seed_book("1.0")).unwrap();
    let (e, _) =
        HlExecEngine::from_snapshot(&[eth_grid(), grid()], &s, H, &NextOid::given(500)).unwrap();
    let c = e.end_check(&s, Some(H));
    assert!(c.difference.is_none(), "{c:?}");
    assert!(c.passed(), "{c:?}");
    assert_eq!(c.books, 1, "only the BTC book was compared");
    assert_eq!(c.not_in_native, vec!["ETH".to_owned()]);
    let t = c.to_text();
    assert!(t.contains("not in native's snapshot: ETH"), "{t}");
    // The label carries the named coin and does not claim every book was compared.
    let facts = LabelFacts {
        seeded: true,
        end_state: Some((true, H)),
        compared: (c.books, c.orders),
        not_in_native: c.not_in_native.clone(),
        ..LabelFacts::default()
    };
    let label = verdict_label(5, 5, &facts);
    assert!(
        label.starts_with("like-for-like on the modelled books only"),
        "{label}"
    );
    assert!(label.contains("not in native's snapshot: ETH"), "{label}");
}

/// D1. Our book for the missing coin holds orders: we cannot show they match.
/// A difference, named; the other books are still compared.
#[test]
fn a_coin_missing_from_natives_snapshot_with_orders_of_ours_is_a_difference() {
    let seed = L4Snapshot::from_json(&with_book(&seed_book("1.0"), "ETH", 2)).unwrap();
    let (e, rep) =
        HlExecEngine::from_snapshot(&[eth_grid(), grid()], &seed, H, &NextOid::given(500)).unwrap();
    assert_eq!(rep.loaded, 6);
    let native_end = L4Snapshot::from_json(&seed_book("1.0")).unwrap();
    let c = e.end_check(&native_end, Some(H));
    assert!(!c.passed(), "{c:?}");
    let d = c.difference.clone().unwrap();
    assert!(
        d.contains("ETH") && d.contains("not in native's snapshot") && d.contains("2 orders"),
        "{d}"
    );
    assert_eq!(c.books, 1, "BTC was still compared");
    assert!(c.to_text().contains("FAILED"), "{}", c.to_text());
}

/// D1 with F3: when every grid's coin is missing, no book was compared and the
/// check does not pass, whatever is named.
#[test]
fn all_coins_missing_from_natives_snapshot_compares_nothing_and_fails() {
    let s = L4Snapshot::from_json(&format!("[{H},[]]")).unwrap();
    let e = HlExecEngine::new(&[grid(), eth_grid()]);
    let c = e.end_check(&s, Some(H));
    assert_eq!(c.books, 0);
    assert_eq!(c.not_in_native.len(), 2);
    assert!(!c.passed(), "{c:?}");
    assert!(
        c.to_text().contains("no book was compared"),
        "{}",
        c.to_text()
    );
}
