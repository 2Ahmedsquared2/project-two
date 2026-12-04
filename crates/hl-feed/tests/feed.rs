//! The reader against known answers, a slow model, real fills and real files.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::as_conversions,
    clippy::too_many_lines,
    clippy::assert_is_empty,
    clippy::unnecessary_wraps
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

use hl_capture::StampedLine;
use hl_feed::{
    parse_e8, Bbo, Books, DiffEvent, Engine, FeedSink, Follower, Level, LineInfo, RawDiff, Side,
    Trade, SCALE,
};
use proptest::prelude::*;

#[derive(Debug, Default)]
struct Seen {
    bbo: Vec<(String, Bbo, Option<u64>, u64)>,
    trades: Vec<(String, Side, u64, u64, u64, u64)>,
}

impl FeedSink for Seen {
    fn bbo(&mut self, coin: &str, bbo: &Bbo, line: LineInfo) {
        self.bbo
            .push((coin.to_owned(), *bbo, line.block_number, line.recv_ns));
    }
    fn trade(&mut self, t: &Trade<'_>, _line: LineInfo) {
        self.trades
            .push((t.coin.to_owned(), t.side, t.px, t.sz, t.time_ms, t.tid));
    }
}

fn level(px: &str, sz: &str) -> Option<Level> {
    Some(Level {
        px: parse_e8(px).unwrap(),
        sz: u128::from(parse_e8(sz).unwrap()),
    })
}

fn line(block: u64, events: &str) -> String {
    format!(
        r#"{{"local_time":"2026-11-19T12:00:00.130","block_time":"2026-11-19T12:00:00.100","block_number":{block},"events":[{events}]}}"#
    )
}

fn ev(oid: u64, coin: &str, side: &str, px: &str, diff: &str) -> String {
    format!(
        r#"{{"user":"0xaa","oid":{oid},"coin":"{coin}","side":"{side}","px":"{px}","raw_book_diff":{diff}}}"#
    )
}

fn new(sz: &str) -> String {
    format!(r#"{{"new":{{"sz":"{sz}"}}}}"#)
}

fn update(orig: &str, new: &str) -> String {
    format!(r#"{{"update":{{"origSz":"{orig}","newSz":"{new}"}}}}"#)
}

const REMOVE: &str = r#""remove""#;

#[test]
fn the_best_bid_and_offer_follow_new_update_and_remove() {
    let mut engine = Engine::new(Books::all_coins());
    let mut seen = Seen::default();
    let mut feed = |block: u64, events: &[String]| {
        let l = line(block, &events.join(","));
        engine
            .on_diff_line(l.as_bytes(), block * 10, &mut seen)
            .unwrap();
        std::mem::take(&mut seen.bbo)
    };

    // Two bids and an ask: one report for the line, after all three.
    let got = feed(
        1,
        &[
            ev(1, "BTC", "B", "100000", &new("0.5")),
            ev(2, "BTC", "B", "100001.5", &new("0.25")),
            ev(3, "BTC", "A", "100010", &new("1")),
        ],
    );
    let top = Bbo {
        bid: level("100001.5", "0.25"),
        ask: level("100010", "1"),
    };
    assert_eq!(got, vec![("BTC".to_owned(), top, Some(1), 10)]);

    // A second order at the best bid adds to the level.
    let got = feed(2, &[ev(4, "BTC", "B", "100001.5", &new("0.75"))]);
    assert_eq!(got[0].1.bid, level("100001.5", "1"));

    // A change behind the best is not a best bid/offer change.
    let got = feed(3, &[ev(5, "BTC", "B", "99000", &new("3"))]);
    assert!(got.is_empty());

    // A partial fill of the first order at the best bid shrinks the level.
    let got = feed(4, &[ev(2, "BTC", "B", "100001.5", &update("0.25", "0.05"))]);
    assert_eq!(got[0].1.bid, level("100001.5", "0.8"));

    // Both orders at the best bid leave: the next level is the best.
    let got = feed(
        5,
        &[
            ev(2, "BTC", "B", "100001.5", REMOVE),
            ev(4, "BTC", "B", "100001.5", REMOVE),
        ],
    );
    assert_eq!(got[0].1.bid, level("100000", "0.5"));
    assert_eq!(got[0].1.ask, level("100010", "1"));

    // The only ask leaves: no ask.
    let got = feed(6, &[ev(3, "BTC", "A", "100010", REMOVE)]);
    assert_eq!(got[0].1.ask, None);

    let stats = engine.books().stats();
    assert_eq!(stats.applied, 9);
    assert_eq!(stats.underflows, 0);
    assert_eq!(engine.books().known_orders(), 2);
    let bids: Vec<Level> = engine
        .books()
        .book("BTC")
        .unwrap()
        .levels(Side::Bid)
        .collect();
    assert_eq!(
        bids,
        vec![
            level("100000", "0.5").unwrap(),
            level("99000", "3").unwrap()
        ]
    );
}

#[test]
fn orders_resting_before_the_start_never_add_liquidity_that_is_not_there() {
    let mut engine = Engine::new(Books::all_coins());
    let mut seen = Seen::default();
    // Removing an order never seen: counted, nothing changes.
    let l = line(1, &ev(900, "ETH", "A", "3000", REMOVE));
    engine.on_diff_line(l.as_bytes(), 0, &mut seen).unwrap();
    assert!(seen.bbo.is_empty());
    assert_eq!(engine.books().stats().unknown_removes, 1);
    // An update of an order never seen: learned at its new size.
    let l = line(2, &ev(901, "ETH", "B", "2990", &update("2", "1.5")));
    engine.on_diff_line(l.as_bytes(), 0, &mut seen).unwrap();
    assert_eq!(seen.bbo[0].1.bid, level("2990", "1.5"));
    assert_eq!(engine.books().stats().learned_updates, 1);
    // Its removal then takes exactly that off.
    let l = line(3, &ev(901, "ETH", "B", "2990", REMOVE));
    engine.on_diff_line(l.as_bytes(), 0, &mut seen).unwrap();
    assert_eq!(seen.bbo[1].1, Bbo::default());
    assert_eq!(engine.books().stats().underflows, 0);
}

#[test]
fn a_coin_filter_skips_other_coins_and_bad_events_are_counted() {
    let mut engine = Engine::new(Books::only(["BTC"]));
    let mut seen = Seen::default();
    let l = line(
        1,
        &[
            ev(1, "ETH", "B", "3000", &new("1")),
            ev(2, "BTC", "B", "1e5", &new("1")),
            ev(3, "BTC", "B", "100000", &new("-1")),
            ev(4, "BTC", "Bid", "100000", &new("1")),
            // No side: cannot be placed.
            r#"{"user":"0xaa","oid":5,"coin":"BTC","px":"100001","raw_book_diff":{"new":{"sz":"1"}}}"#.to_owned(),
        ]
        .join(","),
    );
    engine.on_diff_line(l.as_bytes(), 0, &mut seen).unwrap();
    let stats = engine.books().stats();
    assert_eq!((stats.filtered, stats.bad_events, stats.applied), (1, 3, 1));
    assert_eq!(seen.bbo.len(), 1);
    assert_eq!(seen.bbo[0].1.bid, level("100000", "1"));
    assert!(engine.books().book("ETH").is_none());
}

#[test]
fn a_torn_line_is_counted_and_what_came_before_the_tear_is_reported() {
    let mut engine = Engine::new(Books::all_coins());
    let mut seen = Seen::default();
    let whole = line(7, &ev(1, "BTC", "B", "100000", &new("1")));
    let torn = &whole.as_bytes()[..whole.len() - 2];
    assert!(engine.on_diff_line(torn, 0, &mut seen).is_err());
    assert_eq!(engine.stats().bad_lines, 1);
    assert_eq!(engine.stats().diff_lines, 0);
    // The event before the tear was applied; the report has no block.
    assert_eq!(seen.bbo.len(), 1);
    assert_eq!(seen.bbo[0].2, None);
}

/// A fill line torn right after an event's closing brace still ends in `}`, so
/// a scan of its raw header would accept it. Its trades are reported (like a
/// torn diff line's) but must not carry a block number.
#[test]
fn a_torn_fill_line_is_counted_and_its_trades_carry_no_block() {
    #[derive(Default)]
    struct Blocks(Vec<Option<u64>>);
    impl FeedSink for Blocks {
        fn bbo(&mut self, _: &str, _: &Bbo, _: LineInfo) {}
        fn trade(&mut self, _: &Trade<'_>, line: LineInfo) {
            self.0.push(line.block_number);
        }
    }
    let fill = |tid: u64, crossed: bool| {
        format!(
            r#"["0xbb",{{"coin":"BTC","px":"100010.0","sz":"0.1","side":"B","time":1795089600100,"crossed":{crossed},"tid":{tid},"oid":40}}]"#
        )
    };
    let whole = format!(
        r#"{{"local_time":"2026-11-19T12:00:00.140","block_time":"2026-11-19T12:00:00.100","block_number":1002,"events":[{},{}]}}"#,
        fill(77, true),
        fill(78, false)
    );
    // Whole: the trade carries its block.
    let mut engine = Engine::new(Books::all_coins());
    let mut seen = Blocks::default();
    engine.on_fill_line(whole.as_bytes(), 0, &mut seen).unwrap();
    assert_eq!(seen.0, vec![Some(1002)]);
    // Torn after the second event's closing brace: ends in `}`, is not valid.
    let torn = &whole.as_bytes()[..whole.len() - 3];
    assert_eq!(torn.last(), Some(&b'}'));
    let mut engine = Engine::new(Books::all_coins());
    let mut seen = Blocks::default();
    assert!(engine.on_fill_line(torn, 0, &mut seen).is_err());
    assert_eq!(engine.stats().bad_lines, 1);
    assert_eq!(engine.stats().fill_lines, 0);
    assert_eq!(seen.0, vec![None], "a torn line has no trusted block");
}

/// The repo's synthetic node fixture: every line parses, and the BTC book
/// equals a slow replay of the same events done with `serde_json::Value`.
#[test]
fn golden_node_diffs_give_the_same_book_as_a_slow_replay() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for file in [
        "golden/node/node_raw_book_diffs",
        "bench/results/b2-warm-vs-cold-cloud-869b282/diffs.jsonl",
    ] {
        let text = fs::read_to_string(root.join(file)).unwrap();
        let mut engine = Engine::new(Books::all_coins());
        let mut seen = Seen::default();
        // oid -> (coin, side, px, sz), then aggregated per coin and side.
        let mut slow: HashMap<u64, (String, String, u64, u64)> = HashMap::new();
        let mut lines = 0;
        for l in text.lines().filter(|l| !l.is_empty()) {
            engine.on_diff_line(l.as_bytes(), 0, &mut seen).unwrap();
            lines += 1;
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            for e in v["events"].as_array().unwrap() {
                let oid = e["oid"].as_u64().unwrap();
                let side = e["side"].as_str().map(|s| s[..1].to_owned());
                let px = parse_e8(e["px"].as_str().unwrap());
                let d = &e["raw_book_diff"];
                if d == "remove" {
                    slow.remove(&oid);
                } else if let Some(sz) = d["new"]["sz"].as_str() {
                    if let (Some(side), Some(px)) = (side, px) {
                        let coin = e["coin"].as_str().unwrap().to_owned();
                        slow.insert(oid, (coin, side, px, parse_e8(sz).unwrap()));
                    }
                } else {
                    let sz = parse_e8(d["update"]["newSz"].as_str().unwrap()).unwrap();
                    if let Some(o) = slow.get_mut(&oid) {
                        o.3 = sz;
                    } else if let (Some(side), Some(px)) = (side, px) {
                        let coin = e["coin"].as_str().unwrap().to_owned();
                        slow.insert(oid, (coin, side, px, sz));
                    }
                    if slow.get(&oid).is_some_and(|o| o.3 == 0) {
                        slow.remove(&oid);
                    }
                }
            }
        }
        assert_eq!(engine.stats().diff_lines, lines, "{file}");
        assert_eq!(engine.stats().bad_lines, 0, "{file}");
        assert_eq!(engine.books().stats().underflows, 0, "{file}");
        assert_eq!(engine.books().known_orders(), slow.len(), "{file}");
        let mut want: BTreeMap<(String, String, u64), u128> = BTreeMap::new();
        for (coin, side, px, sz) in slow.into_values() {
            *want.entry((coin, side, px)).or_default() += u128::from(sz);
        }
        let coins: HashSet<String> = want.keys().map(|k| k.0.clone()).collect();
        let mut got: BTreeMap<(String, String, u64), u128> = BTreeMap::new();
        for coin in &coins {
            let book = engine.books().book(coin).unwrap();
            for side in [Side::Bid, Side::Ask] {
                for l in book.levels(side) {
                    got.insert((coin.clone(), side.letter().to_owned(), l.px), l.sz);
                }
            }
        }
        assert!(!want.is_empty(), "{file}");
        assert_eq!(got, want, "{file}");
    }
}

/// 30 real lines of Hyperliquid's public `node_fills_by_block` file: one
/// trade per trade id, taken from the fill that crossed.
#[test]
fn real_fills_give_one_trade_per_trade_id_from_the_crossing_side() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = fs::read_to_string(root.join("golden/race/node_fills_by_block_head.jsonl")).unwrap();
    let mut engine = Engine::new(Books::all_coins());
    let mut seen = Seen::default();
    let (mut fills, mut want) = (0u64, Vec::new());
    for l in text.lines() {
        let header = engine.on_fill_line(l.as_bytes(), 1, &mut seen).unwrap();
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        assert_eq!(header.block_number, v["block_number"].as_u64().unwrap());
        for e in v["events"].as_array().unwrap() {
            fills += 1;
            let f = &e[1];
            if f["crossed"] == true {
                want.push((
                    f["coin"].as_str().unwrap().to_owned(),
                    if f["side"] == "B" {
                        Side::Bid
                    } else {
                        Side::Ask
                    },
                    parse_e8(f["px"].as_str().unwrap()).unwrap(),
                    parse_e8(f["sz"].as_str().unwrap()).unwrap(),
                    f["time"].as_u64().unwrap(),
                    f["tid"].as_u64().unwrap(),
                ));
            }
        }
    }
    assert_eq!(engine.stats().fill_lines, 30);
    assert_eq!(engine.stats().fills, fills);
    assert!(fills > 100, "the fixture has real volume: {fills}");
    assert_eq!(seen.trades, want);
    // Every fill is half of a pair: exactly one side of each trade crossed.
    assert_eq!(u64::try_from(want.len()).unwrap() * 2, fills);
    // The first fill of the file, by hand: xyz:GOOGL, 4.249 at 284.88, taker sold.
    assert_eq!(
        seen.trades[0],
        (
            "xyz:GOOGL".to_owned(),
            Side::Ask,
            28_488_000_000,
            424_900_000,
            1_795_474_799_844,
            934_773_987_222_593
        )
    );
    // A filter keeps only its coins' trades.
    let mut only = Engine::new(Books::only(["xyz:GOOGL"]));
    let mut seen_only = Seen::default();
    for l in text.lines() {
        only.on_fill_line(l.as_bytes(), 1, &mut seen_only).unwrap();
    }
    let googl: Vec<_> = want
        .iter()
        .filter(|t| t.0 == "xyz:GOOGL")
        .cloned()
        .collect();
    assert_eq!(seen_only.trades, googl);
}

#[derive(Debug, Clone)]
enum Op {
    New(u64, bool, u64, u64),
    Update(u64, bool, u64, u64),
    Remove(u64),
}

fn op() -> impl Strategy<Value = Op> {
    let (oid, px, sz) = (0u64..12, 1u64..6, 0u64..4);
    prop_oneof![
        (oid.clone(), any::<bool>(), px.clone(), sz.clone())
            .prop_map(|(o, b, p, s)| Op::New(o, b, p, s)),
        (oid.clone(), any::<bool>(), px, sz).prop_map(|(o, b, p, s)| Op::Update(o, b, p, s)),
        oid.prop_map(Op::Remove),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Any sequence of diffs leaves the same levels as a model that keeps a
    /// plain map of orders and sums it from scratch.
    #[test]
    fn the_book_equals_a_model_summed_from_scratch(ops in prop::collection::vec(op(), 0..60)) {
        let mut books = Books::all_coins();
        let mut model: HashMap<u64, (Side, u64, u64)> = HashMap::new();
        let side = |bid: bool| if bid { Side::Bid } else { Side::Ask };
        for op in &ops {
            let (oid, s, px, diff_text) = match *op {
                Op::New(oid, bid, px, sz) => {
                    model.remove(&oid);
                    if sz > 0 {
                        model.insert(oid, (side(bid), px * SCALE, sz * SCALE));
                    }
                    (oid, bid, px, format!("n{sz}"))
                }
                Op::Update(oid, bid, px, sz) => {
                    let (s0, p0) = model.get(&oid).map_or((side(bid), px * SCALE), |o| (o.0, o.1));
                    model.remove(&oid);
                    if sz > 0 {
                        model.insert(oid, (s0, p0, sz * SCALE));
                    }
                    (oid, bid, px, format!("u{sz}"))
                }
                Op::Remove(oid) => {
                    model.remove(&oid);
                    (oid, true, 1, "r".to_owned())
                }
            };
            let px_text = px.to_string();
            let sz_text = &diff_text[1..];
            let raw = match diff_text.as_bytes()[0] {
                b'n' => RawDiff::New { sz: sz_text },
                b'u' => RawDiff::Update { orig_sz: "9", new_sz: sz_text },
                _ => RawDiff::Remove,
            };
            books.apply(&DiffEvent {
                oid,
                coin: "BTC".into(),
                side: Some(side(s)),
                px: &px_text,
                raw_book_diff: raw,
            });
        }
        prop_assert_eq!(books.stats().underflows, 0);
        prop_assert_eq!(books.known_orders(), model.len());
        for s in [Side::Bid, Side::Ask] {
            let mut want: BTreeMap<u64, u128> = BTreeMap::new();
            for (os, px, sz) in model.values() {
                if *os == s {
                    *want.entry(*px).or_default() += u128::from(*sz);
                }
            }
            let mut want: Vec<Level> = want.into_iter().map(|(px, sz)| Level { px, sz }).collect();
            if s == Side::Bid {
                want.reverse();
            }
            let got: Vec<Level> = books.book("BTC").map(|b| b.levels(s).collect()).unwrap_or_default();
            prop_assert_eq!(&got, &want);
            let bbo = books.book("BTC").map(hl_feed::Book::bbo).unwrap_or_default();
            let best = if s == Side::Bid { bbo.bid } else { bbo.ask };
            prop_assert_eq!(best, want.first().copied());
        }
    }
}

fn append(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    f.write_all(bytes).unwrap();
}

fn texts(lines: &[StampedLine]) -> Vec<(String, u64)> {
    lines
        .iter()
        .map(|l| (String::from_utf8(l.bytes.clone()).unwrap(), l.recv_ns))
        .collect()
}

#[test]
fn the_follower_skips_history_joins_split_lines_and_drains_before_rotating() {
    let dir = tempfile::tempdir().unwrap();
    let hour9 = dir.path().join("hourly/20261124/9");
    let hour10 = dir.path().join("hourly/20261124/10");
    append(&hour9, b"old line\n");
    let mut tick = 0u64;
    let mut clock = move || {
        tick += 1;
        tick
    };
    let mut got: Vec<StampedLine> = Vec::new();
    let mut f = Follower::new(dir.path(), false);
    assert_eq!(f.poll(&mut clock, &mut got).unwrap(), 0);
    assert!(f.rescan(&mut clock, &mut got).unwrap());
    assert_eq!(f.current_file(), Some(hour9.as_path()));
    // What was there at the start is history.
    assert_eq!(f.poll(&mut clock, &mut got).unwrap(), 0);
    assert!(got.is_empty());

    // A line split across two writes carries the stamp of the read that
    // delivered its newline.
    append(&hour9, b"first\nsec");
    assert_eq!(f.poll(&mut clock, &mut got).unwrap(), 9);
    append(&hour9, b"ond\n");
    assert_eq!(f.poll(&mut clock, &mut got).unwrap(), 4);
    assert_eq!(
        texts(&got),
        vec![("first".to_owned(), 1), ("second".to_owned(), 2)]
    );
    assert!(!f.rescan(&mut clock, &mut got).unwrap());

    // The node finishes hour 9 and starts hour 10 (newer than 9 by number,
    // not by text) before the reader looks: nothing of hour 9 is lost, and
    // hour 10 is read from its first byte.
    got.clear();
    append(&hour9, b"last of nine\n");
    append(&hour10, b"first of ten\n");
    assert!(f.rescan(&mut clock, &mut got).unwrap());
    assert_eq!(f.current_file(), Some(hour10.as_path()));
    assert_eq!(f.poll(&mut clock, &mut got).unwrap(), 13);
    assert_eq!(
        texts(&got).into_iter().map(|t| t.0).collect::<Vec<_>>(),
        vec!["last of nine", "first of ten"]
    );
    assert_eq!(f.rotations(), 1);
    assert_eq!(f.abandoned_lines(), 0);

    // --from-start replays the file that exists.
    let mut replay: Vec<StampedLine> = Vec::new();
    let mut f = Follower::new(dir.path(), true);
    assert!(f.rescan(&mut clock, &mut replay).unwrap());
    f.poll(&mut clock, &mut replay).unwrap();
    assert_eq!(texts(&replay)[0].0, "first of ten");
}

#[test]
fn the_binary_replays_a_directory_into_json_lines_and_reports_counters() {
    let dir = tempfile::tempdir().unwrap();
    let diffs = dir.path().join("node_raw_book_diffs/hourly/20261119/12");
    let fills = dir.path().join("node_fills/hourly/20261119/12");
    let mut body = line(1001, &ev(11, "BTC", "B", "100000.0", &new("0.5")));
    body.push('\n');
    body.push_str(&line(
        1002,
        &[
            ev(12, "BTC", "A", "100010.0", &new("0.1")),
            ev(13, "ETH", "B", "3000", &new("2")),
        ]
        .join(","),
    ));
    body.push('\n');
    append(&diffs, body.as_bytes());
    let fill = r#"{"local_time":"2026-11-19T12:00:00.140","block_time":"2026-11-19T12:00:00.100","block_number":1002,"events":[["0xaa",{"coin":"BTC","px":"100010.0","sz":"0.1","side":"A","time":1795089600100,"crossed":false,"tid":77,"oid":12}],["0xbb",{"coin":"BTC","px":"100010.0","sz":"0.1","side":"B","time":1795089600100,"crossed":true,"tid":77,"oid":40}]]}"#;
    append(&fills, format!("{fill}\n").as_bytes());

    let out = Command::new(env!("CARGO_BIN_EXE_hl-feed"))
        .args([
            "live",
            "--from-start",
            "--detect",
            "poll",
            "--duration-s",
            "1",
        ])
        .args(["--coins", "BTC", "--diffs"])
        .arg(diffs.parent().unwrap().parent().unwrap().parent().unwrap())
        .arg("--fills")
        .arg(fills.parent().unwrap().parent().unwrap().parent().unwrap())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let events: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0]["t"], "bbo");
    assert_eq!(events[0]["bid"], serde_json::json!(["100000", "0.5"]));
    assert_eq!(events[0]["ask"], serde_json::Value::Null);
    assert_eq!(events[0]["block"], 1001);
    assert_eq!(events[1]["ask"], serde_json::json!(["100010", "0.1"]));
    assert_eq!(events[2]["t"], "trade");
    assert_eq!(events[2]["side"], "B");
    assert_eq!(events[2]["px"], "100010");
    assert_eq!(events[2]["tid"], 77);
    assert_eq!(events[2]["block"], 1002);
    assert!(events.iter().all(|e| e["recv_ns"].as_u64().unwrap() > 0));

    let stderr = String::from_utf8(out.stderr).unwrap();
    let report: serde_json::Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(report["diff_lines"], 2);
    assert_eq!(report["fill_lines"], 1);
    assert_eq!(report["trades"], 1);
    assert_eq!(report["book"]["filtered"], 1);
    assert_eq!(report["bad_lines"], 0);
    assert_eq!(report["proc_ns"]["n"], 2);
    // local_time 12:00:00.130 minus block_time 12:00:00.100.
    assert_eq!(report["node_lag_ns"]["p50"], 30_000_000);

    // Usage errors exit 2.
    let bad = Command::new(env!("CARGO_BIN_EXE_hl-feed"))
        .arg("live")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}
