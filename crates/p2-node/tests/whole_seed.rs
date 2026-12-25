//! A seed that holds every resting order, and corrections after a miss that
//! keep what native's own block says. Addresses and oids are made up.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_block::decode_block;
use hl_node_convert::node::{BookDiff, DiffKind};
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::accounts::{AccountSeed, NativeFill};
use p2_node::engine::{bundle_lens, ActionResult, BlockOutcome, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::ReplayBlock;
use serde_json::{json, Value};

const A: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CLOID: &str = "0x0000000000000000000000000000abcd";

fn seeded(bids: &Value, next: u64) -> HlExecEngine {
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let snap = L4Snapshot::from_json(&json!([10, [["BTC", [bids, []]]]]).to_string()).unwrap();
    let (e, rep) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(next)).unwrap();
    assert_eq!(rep.skipped(), 0);
    e
}

fn bid(user: &str, oid: u64, extra: &Value) -> Value {
    let mut o = json!({"side":"B","limitPx":"100.0","sz":"1.0","oid":oid,"timestamp":1000});
    for (k, v) in extra.as_object().unwrap() {
        o[k] = v.clone();
    }
    json!([user, o])
}

fn order(b: bool, tif: &str, cloid: Option<&str>) -> Value {
    json!({"a":0,"b":b,"p":"100","s":"1","r":false,"t":{"limit":{"tif":tif}},"c":cloid})
}

fn orders(legs: &[Value], grouping: &Value) -> Value {
    json!({"type":"order","orders":legs,"grouping":grouping})
}

fn statuses(ty: &str, s: &Value) -> Value {
    json!({"status":"ok","response":{"type":ty,"data":{"statuses":s}}})
}

fn block(h: u64, acts: &[(&str, Value, Value)], diffs: &Value) -> ReplayBlock {
    let sig =
        json!({"r":format!("0x{}", "1".repeat(64)),"s":format!("0x{}", "2".repeat(64)),"v":27});
    let hash = format!("0x{}", "b4".repeat(32));
    let addr = format!("0x{}", "07".repeat(20));
    let signed: Vec<Value> = acts
        .iter()
        .map(|a| json!({"signature":sig,"action":a.1,"nonce":1_757_289_600_000_u64}))
        .collect();
    let resps: Vec<Value> = acts.iter().map(|a| json!({"user":a.0,"res":a.2})).collect();
    let line = json!({"abci_block":{"time":"2025-09-08T00:00:01.000000000","round":2,"parent_round":1,
        "proposer":addr,"hardfork":{"version":57,"round":1},
        "signed_action_bundles":[[hash,{"signed_actions":signed,"broadcaster":addr,"broadcaster_nonce":1}]]},
        "resps":{"Full":[[hash, resps]]}});
    let b = decode_block(&line.to_string()).unwrap();
    let ms = b.time_ns / 1_000_000;
    let d: Vec<BookDiff> = serde_json::from_value(diffs.clone()).unwrap();
    ReplayBlock::new(h, b, Some((ms, d))).unwrap()
}

fn run(e: &mut HlExecEngine, b: &ReplayBlock) -> BlockOutcome {
    let acts: Vec<UserAction<'_>> = b.user_actions();
    e.execute_block_bundled(b.block().time_ns, &acts, &bundle_lens(b.block()))
}

fn new_diff(user: &str, oid: u64, sz: &str) -> Value {
    json!({"user":user,"oid":oid,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":{"new":{"sz":sz}}})
}

fn by_cloid(cloid: &str) -> Value {
    json!({"type":"cancelByCloid","cancels":[{"asset":0,"cloid":cloid}]})
}

#[test]
fn a_seeded_reduce_only_order_is_on_the_book_and_can_be_cancelled() {
    let mut e = seeded(&json!([bid(A, 1, &json!({"reduceOnly":true}))]), 5);
    let ok = statuses("cancel", &json!(["success"]));
    let gone =
        json!([{"user":A,"oid":1,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":"remove"}]);
    let b = block(
        11,
        &[(
            A,
            json!({"type":"cancel","cancels":[{"a":0,"o":1}]}),
            ok.clone(),
        )],
        &gone,
    );
    let out = run(&mut e, &b);
    assert_eq!(out.results, [ActionResult::Response(ok)]);
    assert_eq!(out.book_diffs, b.native_diffs());
}

/// A priority ALO goes in front of younger orders with a lower fee, so a
/// seeded order's own fee decides who stays in front.
#[test]
fn a_seeded_priority_decides_the_queue_place() {
    let t = 1_757_289_600_999_u64;
    for (fee, before) in [(7, None), (1, Some(1))] {
        let mut e = seeded(
            &json!([bid(A, 1, &json!({"priority":fee,"timestamp":t}))]),
            5,
        );
        let act = orders(&[order(true, "Alo", None)], &json!({"p":3}));
        let b = block(
            11,
            &[(B, act, json!({"status":"err","response":"x"}))],
            &json!([]),
        );
        let out = run(&mut e, &b);
        let got = serde_json::to_string(&format!("{:?}", out.book_diffs[0].raw_book_diff)).unwrap();
        assert!(got.contains(&format!("insert_before: {before:?}")), "{got}");
    }
}

/// Native's block says which cloid each order it placed carries.
#[test]
fn a_correction_keeps_the_cloids_the_block_shows() {
    let mut e = seeded(&json!([]), 5);
    let placed = statuses("order", &json!([{"resting":{"oid":6,"cloid":CLOID}}]));
    let act = orders(&[order(true, "Gtc", Some(CLOID))], &json!("na"));
    let b = block(11, &[(A, act, placed)], &json!([new_diff(A, 6, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    assert_eq!((e.resync_errors(), &e.last_resync_error), (0, &None));
    let ok = statuses("cancel", &json!(["success"]));
    let err = "Order was never placed, already canceled, or filled. asset=0";
    let no = statuses("cancel", &json!([{"error":err}]));
    let c = block(
        12,
        &[
            (A, by_cloid(CLOID), json!({"status":"err","response":"x"})),
            (
                A,
                by_cloid("0x00000000000000000000000000000001"),
                json!({"status":"err","response":"x"}),
            ),
        ],
        &json!([]),
    );
    let want = [ActionResult::Response(ok), ActionResult::Response(no)];
    assert_eq!(run(&mut e, &c).results, want);
}

/// `modify` answers `default` with no oid: the new order is found by its
/// owner, side, price and size.
#[test]
fn a_correction_finds_the_order_of_a_single_modify() {
    let mut e = seeded(&json!([bid(A, 1, &json!({}))]), 5);
    let act = json!({"type":"modify","oid":1,"order":order(true, "Gtc", Some(CLOID))});
    let gone =
        json!({"user":A,"oid":1,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":"remove"});
    let ok = json!({"status":"ok","response":{"type":"default"}});
    let b = block(11, &[(A, act, ok)], &json!([gone, new_diff(A, 8, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let c = block(
        12,
        &[(A, by_cloid(CLOID), json!({"status":"err","response":"x"}))],
        &json!([]),
    );
    let ok = statuses("cancel", &json!(["success"]));
    assert_eq!(run(&mut e, &c).results, [ActionResult::Response(ok)]);
}

/// Only the owner of an order nothing in the block explains is in doubt.
#[test]
fn an_unexplained_order_puts_only_its_owner_in_doubt() {
    let mut e = seeded(&json!([]), 5);
    let b = block(11, &[], &json!([new_diff(A, 6, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let c = block(
        12,
        &[
            (A, by_cloid(CLOID), json!({"status":"err","response":"x"})),
            (B, by_cloid(CLOID), json!({"status":"err","response":"x"})),
        ],
        &json!([]),
    );
    let r = run(&mut e, &c).results;
    assert_eq!(r[0], ActionResult::Unsupported);
    assert!(matches!(r[1], ActionResult::Response(_)));
}

/// What native's own answers after the last printed oid spent decides, also
/// where we gave another answer: a margin refusal takes two, one off the tick
/// none. The passes run in native's order, not the file's.
#[test]
fn a_correction_takes_the_next_oid_from_natives_answers() {
    let margin = json!({"error": "Insufficient margin to place order. asset=0"});
    let tick = json!({"error": "Price must be divisible by tick size. asset=0"});
    let unknown = json!({"error": "Never recorded. asset=0"});
    for (last, next) in [
        (vec![margin.clone()], 53),
        (vec![margin.clone(), tick.clone(), margin], 55),
        (vec![tick], 51),
        // Ours rested: one oid.
        (vec![unknown], 52),
    ] {
        let mut e = seeded(&json!([]), 5);
        let legs = vec![order(true, "Gtc", None); last.len()];
        let alo = orders(&[order(true, "Alo", None)], &json!("na"));
        let rests = |oid: u64| json!([{"resting":{"oid":oid}}]);
        let acts = [
            (
                A,
                orders(&legs[..1], &json!("na")),
                statuses("order", &rests(50)),
            ),
            (
                A,
                orders(&legs, &json!("na")),
                statuses("order", &json!(last)),
            ),
            (A, alo, statuses("order", &rests(49))),
        ];
        let b = block(
            11,
            &acts,
            &json!([new_diff(A, 49, "1.0"), new_diff(A, 50, "1.0")]),
        );
        let out = run(&mut e, &b);
        e.resync_block(&b, &out);
        assert_eq!(e.next_oid(), next, "{last:?}");
    }
}

/// Native fills a merge, split or negate itself: four oids for one outcome,
/// eight for a question. A trailing stop takes one and prints it.
#[test]
fn outcome_actions_and_trailing_stops_take_oids() {
    let outcome = |k: &str, v: Value| {
        let mut act = json!({"type": "userOutcome"});
        act[k] = v;
        act
    };
    let done = json!({"status": "ok", "response": {"type": "default"}});
    let one = json!({"outcome": 7, "amount": "1"});
    let trailing = json!({"type": "trailingStop", "asset": 0, "isBuy": false, "sz": "1",
        "reduceOnly": true, "retracement": {"pct": "1%"}, "activationPx": null});
    let stop = |oid: u64| json!({"status": "ok", "response": {"type": "trailingStop", "data": {"oid": oid}}});
    for (act, answer, spent) in [
        (outcome("mergeOutcome", one.clone()), done.clone(), 4),
        (outcome("splitOutcome", one), done.clone(), 4),
        (
            outcome("mergeQuestion", json!({"question": 3, "amount": null})),
            done.clone(),
            8,
        ),
        (
            outcome(
                "negateOutcome",
                json!({"question": 3, "outcome": 7, "amount": "1"}),
            ),
            done,
            8,
        ),
        (trailing, stop(5), 1),
    ] {
        // Alone: the next block starts after them.
        let mut e = seeded(&json!([]), 5);
        let b = block(11, &[(A, act.clone(), answer.clone())], &json!([]));
        let out = run(&mut e, &b);
        assert_eq!(e.next_oid(), 5 + spent, "ours {act}");
        e.resync_block(&b, &out);
        assert_eq!(e.next_oid(), 5 + spent, "corrected {act}");
        // With an order after them, whose oid is then ours too.
        let mut e = seeded(&json!([]), 5);
        let rests = statuses("order", &json!([{"resting": {"oid": 5 + spent}}]));
        let buy = orders(&[order(true, "Gtc", None)], &json!("na"));
        let c = block(
            11,
            &[(A, act, answer), (A, buy, rests.clone())],
            &json!([new_diff(A, 5 + spent, "1.0")]),
        );
        let out = run(&mut e, &c);
        assert_eq!(out.results[1], ActionResult::Response(rests));
        e.resync_block(&c, &out);
        assert_eq!(e.next_oid(), 6 + spent);
    }
}

/// The last leg took an oid and printed none: ours, moved by the distance
/// between the last oid both sides printed, says what native assigns next.
#[test]
fn a_correction_counts_oids_that_native_does_not_print() {
    let mut e = seeded(&json!([]), 5);
    let err =
        json!({"error":"Order could not immediately match against any resting orders. asset=0"});
    let legs = [order(true, "Gtc", None), order(true, "Ioc", None)];
    let native = statuses("order", &json!([{"resting":{"oid":50}}, err]));
    let b = block(
        11,
        &[(A, orders(&legs, &json!("na")), native)],
        &json!([new_diff(A, 50, "1.0")]),
    );
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let c = block(
        12,
        &[(
            A,
            orders(&legs[..1], &json!("na")),
            json!({"status":"err","response":"x"}),
        )],
        &json!([]),
    );
    assert_eq!(run(&mut e, &c).book_diffs[0].oid, 52);
}

/// An IOC left without a match after it cancelled its own order, or that of
/// another child vault of its parent, took two oids. When the block does not
/// tell which leg or whether a cancel took the order away, ours decides.
#[test]
fn an_order_without_a_match_may_have_cancelled_a_sibling_s() {
    let no_match =
        json!({"error":"Order could not immediately match against any resting orders. asset=0"});
    let ioc = orders(&[order(false, "Ioc", None)], &json!("na"));
    // The last: an order of the same side is none it could have met.
    for (siblings, side, spent) in [
        (json!([[A, B]]), "B", 2),
        (json!([]), "B", 1),
        (json!([[A, B]]), "A", 1),
    ] {
        let gone = json!([{"user":B,"oid":1,"coin":"BTC","px":"100.0","side":side,
            "raw_book_diff":"remove"}]);
        let mut e = seeded(&json!([bid(B, 1, &json!({}))]), 5);
        let seed = json!({"height":10,"siblings":siblings.clone()});
        let seed: AccountSeed = serde_json::from_value(seed).unwrap();
        e.seed_accounts(&seed).unwrap();
        let rests = statuses("order", &json!([{"resting":{"oid":50}}]));
        let alo = orders(&[order(true, "Alo", None)], &json!("na"));
        let mut diffs = gone.clone();
        diffs.as_array_mut().unwrap().push(new_diff(A, 50, "1.0"));
        let native = statuses("order", &json!([no_match]));
        let b = block(11, &[(A, alo, rests), (A, ioc.clone(), native)], &diffs);
        let out = run(&mut e, &b);
        e.resync_block(&b, &out);
        assert_eq!(e.next_oid(), 51 + spent, "{siblings} {side}");
    }
}

#[test]
fn a_sibling_that_is_no_address_is_an_error() {
    let mut e = seeded(&json!([]), 5);
    let seed: AccountSeed =
        serde_json::from_value(json!({"height":10,"siblings":[["0x12", A]]})).unwrap();
    assert!(e.seed_accounts(&seed).is_err());
}

/// 26 of 26 where the oids around it can tell.
#[test]
fn an_outcome_action_runs_after_the_cancels() {
    let mut e = seeded(&json!([]), 5);
    let merge = json!({"type":"userOutcome","mergeOutcome":{"outcome":7,"amount":"1"}});
    let done = json!({"status":"ok","response":{"type":"default"}});
    let alo = orders(&[order(true, "Alo", None)], &json!("na"));
    let rests = statuses("order", &json!([{"resting":{"oid":5}}]));
    let b = block(
        11,
        &[(A, merge, done), (A, alo, rests.clone())],
        &json!([new_diff(A, 5, "1.0")]),
    );
    let out = run(&mut e, &b);
    assert_eq!(out.results[1], ActionResult::Response(rests));
    e.resync_block(&b, &out);
    assert_eq!(e.next_oid(), 10);
}

/// Native prints the nearest double at 10 decimals.
#[test]
fn sizes_print_and_read_as_native_prints_them() {
    let mut e = seeded(&json!([]), 5);
    let mut leg = order(true, "Gtc", None);
    leg["s"] = json!("3748301.7");
    let placed = statuses("order", &json!([{"resting":{"oid":5}}]));
    let d = json!([new_diff(A, 5, "3748301.7000000002")]);
    let b = block(11, &[(A, orders(&[leg], &json!("na")), placed)], &d);
    let out = run(&mut e, &b);
    assert_eq!(out.book_diffs, b.native_diffs());
    e.resync_block(&b, &out);
    assert_eq!(e.resync_errors(), 0);
}

/// 966,255 whole sizes in blocks 1232430001..=1232440000, all with `.0`.
#[test]
fn a_whole_size_prints_with_a_zero_decimal() {
    let mut e = seeded(&json!([]), 5);
    let act = orders(&[order(true, "Gtc", None)], &json!("na"));
    let b = block(
        11,
        &[(A, act, json!({"status":"err","response":"x"}))],
        &json!([new_diff(A, 5, "1.0")]),
    );
    assert_eq!(run(&mut e, &b).book_diffs, b.native_diffs());
}

/// In blocks 1232430001..=1232432000, 991 legs under $10 on outcome markets
/// rested or filled and none was refused for its value.
#[test]
fn an_outcome_market_has_no_minimum_value() {
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 100_000_010,
        coin: "#10".into(),
        px_decimals: 8,
        sz_decimals: 0,
    };
    let snap = L4Snapshot::from_json(r##"[10,[["#10",[[],[]]]]]"##).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(5)).unwrap();
    let leg =
        json!({"a":100_000_010,"b":true,"p":"0.5","s":"3","r":false,"t":{"limit":{"tif":"Alo"}}});
    let act = orders(&[leg], &json!("na"));
    let b = block(
        11,
        &[(A, act, json!({"status":"err","response":"x"}))],
        &json!([]),
    );
    let want = statuses("order", &json!([{"resting":{"oid":5}}]));
    assert_eq!(run(&mut e, &b).results, [ActionResult::Response(want)]);
}

fn trigger(cloid: &str) -> Value {
    json!({"a":0,"b":false,"p":"90","s":"1","r":false,"c":cloid,
        "t":{"trigger":{"isMarket":true,"triggerPx":"91","tpsl":"sl"}}})
}

/// Native holds a waiting trigger order and we do not: "never placed" would
/// be a guess, by cloid and by oid; another cloid, oid or user stays clear.
#[test]
fn a_waiting_trigger_order_is_never_called_unknown() {
    let mut e = seeded(&json!([]), 5);
    let waits = statuses("order", &json!(["waitingForTrigger"]));
    // How many oids this took was not recorded.
    let unknown = statuses("order", &json!([{"error": "Never recorded. asset=0"}]));
    let next = statuses("order", &json!([{"resting":{"oid":7}}]));
    let one = orders(&[order(true, "Gtc", None)], &json!("na"));
    let b = block(
        11,
        &[
            (A, orders(&[trigger(CLOID)], &json!("na")), waits),
            (B, one.clone(), unknown),
            (B, one, next),
        ],
        &json!([new_diff(B, 7, "1.0")]),
    );
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let refused = || json!({"status":"err","response":"x"});
    let oid = |o: u64| json!({"type":"cancel","cancels":[{"a":0,"o":o}]});
    let other = "0x00000000000000000000000000000001";
    let later = block(
        12,
        &[
            (A, by_cloid(CLOID), refused()),
            (A, oid(5), refused()),
            (A, by_cloid(other), refused()),
            (A, oid(4), refused()),
            (B, by_cloid(CLOID), refused()),
        ],
        &json!([]),
    );
    let r = run(&mut e, &later).results;
    assert_eq!(r[0], ActionResult::Unsupported);
    assert_eq!(r[1], ActionResult::Unsupported);
    for clear in &r[2..] {
        assert!(matches!(clear, ActionResult::Response(_)), "{clear:?}");
    }
}

/// Native prints no oid for a waiting trigger, but the orders around it say
/// which it took, whatever we answered: from the next one printed, or from the
/// one before.
#[test]
fn the_oids_native_prints_say_which_a_waiting_trigger_took() {
    let waits = || statuses("order", &json!(["waitingForTrigger"]));
    let stop = || orders(&[trigger(CLOID)], &json!("na"));
    let one = || orders(&[order(true, "Gtc", None)], &json!("na"));
    let rests = |oid: u64| statuses("order", &json!([{"resting":{"oid":oid}}]));
    // Two oids, and ours would have rested with one.
    let margin = statuses(
        "order",
        &json!([{"error":"Insufficient margin to place order. asset=0"}]),
    );
    let before = [
        (A, stop(), waits()),
        (B, one(), margin.clone()),
        (B, one(), rests(23)),
    ];
    let after = [
        (B, one(), rests(17)),
        (B, one(), margin),
        (A, stop(), waits()),
    ];
    for (acts, new) in [(before, 23), (after, 17)] {
        let e = &mut seeded(&json!([]), 5);
        let b = block(11, &acts, &json!([new_diff(B, new, "1.0")]));
        let out = run(e, &b);
        e.resync_block(&b, &out);
        assert_eq!(answer(e, 12, cancel(19)).0, never_placed());
        assert_eq!(answer(e, 13, cancel(20)).0, cancelled());
        assert_eq!(answer(e, 14, by_cloid(CLOID)).0, never_placed());
    }
}

/// Two printed oids with more between them than the answers spend: one of the
/// orders ran elsewhere, so the trigger's oid stays unknown.
#[test]
fn printed_oids_that_do_not_add_up_name_no_trigger() {
    let waits = statuses("order", &json!(["waitingForTrigger"]));
    let one = || orders(&[order(true, "Gtc", None)], &json!("na"));
    let rests = |oid: u64| statuses("order", &json!([{"resting":{"oid":oid}}]));
    let e = &mut seeded(&json!([]), 5);
    let b = block(
        11,
        &[
            (B, one(), rests(20)),
            (A, orders(&[trigger(CLOID)], &json!("na")), waits),
            (B, one(), rests(25)),
        ],
        &json!([new_diff(B, 20, "1.0"), new_diff(B, 25, "1.0")]),
    );
    let out = run(e, &b);
    e.resync_block(&b, &out);
    let later = block(
        12,
        &[(A, by_cloid(CLOID), refused()), (A, cancel(21), refused())],
        &json!([]),
    );
    let r = run(e, &later).results;
    assert_eq!(r, [ActionResult::Unsupported, ActionResult::Unsupported]);
    // Native cancels it: the cloid is free, and known to be.
    let b = block(
        13,
        &[(A, by_cloid(CLOID), statuses("cancel", &json!(["success"])))],
        &json!([]),
    );
    let out = run(e, &b);
    e.resync_block(&b, &out);
    assert_eq!(answer(e, 14, by_cloid(CLOID)).0, never_placed());
}

/// A trigger order of the snapshot is cancelled as native does it, once, and
/// by its owner only: 2,139 recorded.
#[test]
fn a_seeded_trigger_order_can_be_cancelled() {
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let t = bid(A, 3, &json!({"isTrigger":true,"cloid":CLOID}));
    let snap = L4Snapshot::from_json(&json!([10, [["BTC", [[t], []]]]]).to_string()).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(5)).unwrap();
    let c = block(
        11,
        &[
            (B, cancel(3), refused()),
            (A, by_cloid(CLOID), refused()),
            (A, cancel(3), refused()),
        ],
        &json!([]),
    );
    let out = run(&mut e, &c);
    assert_eq!(out.results, [never_placed(), cancelled(), never_placed()]);
    assert_eq!(out.book_diffs, []);
}

/// A too high estimate comes down again with the next block's oids.
#[test]
fn a_correction_can_lower_the_oid_counter() {
    let mut e = seeded(&json!([]), 90);
    let placed = statuses("order", &json!([{"resting":{"oid":50}}]));
    let act = orders(&[order(true, "Gtc", None)], &json!("na"));
    let b = block(
        11,
        &[(A, act.clone(), placed)],
        &json!([new_diff(A, 50, "1.0")]),
    );
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let c = block(
        12,
        &[(A, act, json!({"status":"err","response":"x"}))],
        &json!([]),
    );
    assert_eq!(run(&mut e, &c).book_diffs[0].oid, 51);
}

/// Three look-alike modifies with different cloids: nothing says which order
/// got which, so none may be cancelled by cloid.
#[test]
fn look_alike_modifies_leave_their_cloids_in_doubt() {
    let mut e = seeded(&json!([bid(A, 1, &json!({})), bid(A, 2, &json!({}))]), 5);
    let ok = json!({"status":"ok","response":{"type":"default"}});
    let other = "0x00000000000000000000000000000001";
    let modify =
        |oid: u64, c: &str| json!({"type":"modify","oid":oid,"order":order(true, "Gtc", Some(c))});
    let gone = |oid: u64| json!({"user":A,"oid":oid,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":"remove"});
    let b = block(
        11,
        &[(A, modify(1, CLOID), ok.clone()), (A, modify(2, other), ok)],
        &json!([
            gone(1),
            new_diff(A, 8, "1.0"),
            gone(2),
            new_diff(A, 9, "1.0")
        ]),
    );
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let x = json!({"status":"err","response":"x"});
    let later = block(12, &[(A, by_cloid(CLOID), x)], &json!([]));
    assert_eq!(run(&mut e, &later).results, [ActionResult::Unsupported]);
}

/// Native refuses a modify that changes the flag; its text is not modelled.
#[test]
fn a_modify_that_changes_the_reduce_only_flag_is_unsupported() {
    let mut e = seeded(&json!([bid(A, 1, &json!({"reduceOnly":true}))]), 5);
    let act = json!({"type":"modify","oid":1,"order":order(true, "Gtc", None)});
    let b = block(
        11,
        &[(A, act, json!({"status":"err","response":"x"}))],
        &json!([]),
    );
    let out = run(&mut e, &b);
    assert_eq!(out.results, [ActionResult::Unsupported]);
    assert_eq!(out.book_diffs, []);
}

/// The same with an oid printed after them: the modifies took the two before
/// it, in their order, so each cloid has its order.
#[test]
fn a_printed_oid_tells_look_alike_modifies_apart() {
    let mut e = seeded(&json!([bid(A, 1, &json!({})), bid(A, 2, &json!({}))]), 5);
    let ok = json!({"status":"ok","response":{"type":"default"}});
    let other = "0x00000000000000000000000000000001";
    let to = |oid: u64, c: &str| modify(oid, &order(true, "Gtc", Some(c)));
    let gone = |oid: u64| json!({"user":A,"oid":oid,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":"remove"});
    let next = orders(&[order(true, "Gtc", None)], &json!("na"));
    let acts = [
        (A, to(1, CLOID), ok.clone()),
        (A, to(2, other), ok),
        (B, next, statuses("order", &json!([{"resting":{"oid":10}}]))),
    ];
    let diffs = json!([
        gone(1),
        new_diff(A, 8, "1.0"),
        gone(2),
        new_diff(A, 9, "1.0"),
        new_diff(B, 10, "1.0")
    ]);
    let b = block(11, &acts, &diffs);
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let (r, d) = answer(&mut e, 12, by_cloid(CLOID));
    assert_eq!(r, cancelled());
    assert_eq!(d[0].oid, 8);
    assert_eq!(answer(&mut e, 13, by_cloid(CLOID)).0, never_placed());
}

/// An order whose cloid is not known puts its owner's cancels in doubt while
/// it rests, and no longer.
#[test]
fn the_doubt_about_a_cloid_ends_with_the_order() {
    let mut e = seeded(&json!([]), 5);
    let gone =
        json!({"user":A,"oid":6,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":"remove"});
    for (h, diffs, known) in [
        (11, json!([new_diff(A, 6, "1.0")]), false),
        (13, json!([gone]), true),
    ] {
        let b = block(h, &[], &diffs);
        let out = run(&mut e, &b);
        e.resync_block(&b, &out);
        let r = answer(&mut e, h + 1, by_cloid(CLOID)).0;
        assert_eq!(r == never_placed(), known, "{r:?}");
    }
}

/// The order inside a `multiSig` says its cloid like any other.
#[test]
fn an_order_inside_a_multi_sig_is_explained() {
    let mut e = seeded(&json!([]), 5);
    let inner = orders(&[order(true, "Gtc", Some(CLOID))], &json!("na"));
    let act = json!({"type":"multiSig","payload":{"multiSigUser":A,"action":inner}});
    let rests = statuses("order", &json!([{"resting":{"oid":6}}]));
    let b = block(11, &[(A, act, rests)], &json!([new_diff(A, 6, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    assert_eq!(answer(&mut e, 12, by_cloid(CLOID)).0, cancelled());
}

/// Native gives every leg past the static checks an oid. An order we do not
/// answer must spend them too, or every later answer of the block is wrong.
#[test]
fn an_order_without_an_answer_still_spends_its_oids() {
    let mut reduce_only = order(true, "Gtc", None);
    reduce_only["r"] = true.into();
    let mut zero = reduce_only.clone();
    zero["s"] = "0".into();
    let plain = order(true, "Gtc", None);
    let mut with_builder = orders(&[plain.clone(), plain.clone()], &json!("na"));
    with_builder["builder"] = json!({"b":B,"f":10});
    let cases = [
        (orders(&[reduce_only.clone()], &json!("na")), 1),
        (orders(&[plain.clone(), reduce_only], &json!("na")), 2),
        (orders(&[zero], &json!("na")), 0),
        (with_builder, 2),
    ];
    for (act, spent) in cases {
        let mut e = seeded(&json!([]), 5);
        let any = json!({"status":"err","response":"x"});
        let next = orders(std::slice::from_ref(&plain), &json!("na"));
        let b = block(
            11,
            &[(A, act.clone(), any.clone()), (B, next, any)],
            &json!([]),
        );
        let out = run(&mut e, &b);
        assert_eq!(out.results[0], ActionResult::Unsupported, "{act}");
        let want = statuses("order", &json!([{"resting":{"oid":5 + spent}}]));
        assert_eq!(out.results[1], ActionResult::Response(want), "{act}");
    }
}

fn approve(rate: &str) -> Value {
    json!({"type":"approveBuilderFee","builder":B,"maxFeeRate":rate})
}

/// Whether A's order that pays builder B the fee `f` gets an answer.
fn builder_answered(e: &mut HlExecEngine, height: u64, f: u64) -> bool {
    let mut act = orders(&[order(true, "Gtc", None)], &json!("na"));
    act["builder"] = json!({"b":B,"f":f});
    let any = json!({"status":"err","response":"x"});
    let b = block(height, &[(A, act, any)], &json!([]));
    let out = run(e, &b);
    e.resync_block(&b, &out);
    out.results[0] != ActionResult::Unsupported
}

/// Native's own answer says whether an approval counts: from the next block
/// on it is known. `0.1%` is 100 in the unit of an order's fee.
#[test]
fn a_correction_learns_an_accepted_approval() {
    let ok = json!({"status":"ok","response":{"type":"default"}});
    let refused = json!({"status":"err","response":"x"});
    let cases = [
        (approve("0.1%"), ok.clone(), 100),
        (approve("0.087%"), ok.clone(), 87),
        (approve("1%"), ok.clone(), 1000),
        // The approval from before stands.
        (approve("1%"), refused, 50),
        // An unreadable rate, or someone else's, says nothing: unknown.
        (approve("lots"), ok, 0),
    ];
    for (act, answer, max) in cases {
        let mut e = seeded(&json!([]), 5);
        assert!(e.approve_builder(A, B, 50));
        let b = block(11, &[(A, act.clone(), answer)], &json!([]));
        let out = run(&mut e, &b);
        assert_eq!(out.results, [ActionResult::Unsupported]);
        e.resync_block(&b, &out);
        assert!(max == 0 || builder_answered(&mut e, 12, max), "{act}");
        assert!(!builder_answered(&mut e, 13, max + 1), "{act}");
    }
}

fn cancel(oid: u64) -> Value {
    json!({"type":"cancel","cancels":[{"a":0,"o":oid}]})
}

fn modify(oid: u64, order: &Value) -> Value {
    json!({"type":"modify","oid":oid,"order":order})
}

fn refused() -> Value {
    json!({"status":"err","response":"x"})
}

/// The next order's oid tells what an action without an answer spent.
fn next_after(e: &mut HlExecEngine, act: &Value) -> Value {
    let next = orders(&[order(true, "Gtc", None)], &json!("na"));
    let b = block(
        11,
        &[(A, act.clone(), refused()), (B, next, refused())],
        &json!([]),
    );
    let out = run(e, &b);
    assert_eq!(out.results[0], ActionResult::Unsupported, "{act}");
    let ActionResult::Response(r) = &out.results[1] else {
        panic!("no answer to the plain order");
    };
    r["response"]["data"]["statuses"][0]["resting"]["oid"].clone()
}

fn attached(tif: &str) -> Value {
    let legs = [order(true, tif, None), trigger(CLOID), trigger(CLOID)];
    orders(&legs, &json!("normalTpsl"))
}

/// The order rests, fills or is refused; its triggers wait for the fill, wait
/// for their price, or never exist. Each leg that exists has an oid.
#[test]
fn an_order_with_attached_triggers_is_answered_by_how_it_went() {
    let filled = json!([{"filled":{"totalSz":"1.0","avgPx":"100.0","oid":6}},
        "waitingForTrigger", "waitingForTrigger"]);
    let rests = json!([{"resting":{"oid":5}}, "waitingForFill", "waitingForFill"]);
    let none =
        json!([{"error":"Order could not immediately match against any resting orders. asset=0"}]);
    let sell = orders(&[order(false, "Gtc", None)], &json!("na"));
    let next = orders(&[order(true, "Alo", None)], &json!("na"));
    for (first, tif, want, after) in [
        (None, "Gtc", rests, 8),
        (Some(sell), "Ioc", filled.clone(), 9),
        (None, "Ioc", none, 6),
    ] {
        let e = &mut seeded(&json!([]), 5);
        let mut acts: Vec<_> = first.into_iter().map(|s| (B, s, refused())).collect();
        acts.push((A, attached(tif), refused()));
        let out = run(e, &block(11, &acts, &json!([])));
        let want = ActionResult::Response(statuses("order", &want));
        assert_eq!(out.results.last(), Some(&want), "{tif}");
        let out = run(e, &block(12, &[(B, next.clone(), refused())], &json!([])));
        let id = statuses("order", &json!([{"resting":{"oid":after}}]));
        assert_eq!(out.results, [ActionResult::Response(id)], "{tif}");
    }
}

/// Never recorded: a group whose first leg waits itself.
#[test]
fn a_group_of_another_form_has_no_answer_and_spends_an_oid_per_leg() {
    let act = orders(&[trigger(CLOID), trigger(CLOID)], &json!("normalTpsl"));
    assert_eq!(next_after(&mut seeded(&json!([]), 5), &act), 7);
}

/// Native accepts nearly all of the reduce-only orders we cannot decide, so
/// the triggers attached to one take their oids.
#[test]
fn triggers_of_an_undecided_order_spend_their_oids() {
    let mut act = attached("Gtc");
    act["orders"][0]["r"] = true.into();
    assert_eq!(next_after(&mut seeded(&json!([]), 5), &act), 8);
}

/// The app's market order: an IOC under another name.
#[test]
fn a_frontend_market_order_fills_and_never_rests() {
    let sell = orders(&[order(false, "Gtc", None)], &json!("na"));
    let mut buy = order(true, "FrontendMarket", None);
    buy["s"] = "2".into();
    let e = &mut seeded(&json!([]), 5);
    let acts = [
        (B, sell, refused()),
        (A, orders(&[buy], &json!("na")), refused()),
    ];
    let out = run(e, &block(11, &acts, &json!([])));
    let want = json!([{"filled":{"totalSz":"1.0","avgPx":"100.0","oid":6}}]);
    assert_eq!(
        out.results[1],
        ActionResult::Response(statuses("order", &want))
    );
    let news = |d: &BookDiff| matches!(d.raw_book_diff, DiffKind::New { .. });
    assert_eq!(out.book_diffs.iter().filter(|d| news(d)).count(), 1);
}

/// The waiting trigger has the last oid of its block, and native prints none
/// for it: with no oid to compare ours with, a cancel of it stays without an
/// answer until a later block prints one. Other oids stay clear.
#[test]
fn the_last_oid_of_a_block_may_be_a_waiting_trigger() {
    let waits = statuses("order", &json!(["waitingForTrigger"]));
    let tpsl = orders(&[trigger(CLOID)], &json!("positionTpsl"));
    let multi = json!({"type":"multiSig","payload":{"multiSigUser":A,"action":tpsl}});
    for act in [tpsl, multi] {
        let mut e = seeded(&json!([]), 5);
        let b = block(11, &[(A, act.clone(), waits.clone())], &json!([]));
        let out = run(&mut e, &b);
        e.resync_block(&b, &out);
        let next = orders(&[order(true, "Gtc", None)], &json!("na"));
        let placed = statuses("order", &json!([{"resting":{"oid":6}}]));
        let b = block(
            12,
            &[
                (A, cancel(5), refused()),
                (A, by_cloid(CLOID), refused()),
                (A, cancel(4), refused()),
                (B, next, placed),
            ],
            &json!([new_diff(B, 6, "1.0")]),
        );
        let out = run(&mut e, &b);
        assert_eq!(out.results[0], ActionResult::Unsupported, "{act}");
        assert_eq!(out.results[1], ActionResult::Unsupported, "{act}");
        assert_ne!(out.results[2], ActionResult::Unsupported, "{act}");
        e.resync_block(&b, &out);
        let b = block(13, &[(A, cancel(7), refused())], &json!([]));
        assert_ne!(run(&mut e, &b).results[0], ActionResult::Unsupported);
    }
}

/// The old order goes and the new leg takes an oid, though there is no answer.
#[test]
fn a_reduce_only_modify_spends_an_oid_and_cancels() {
    let mut leg = order(true, "Gtc", None);
    leg["r"] = true.into();
    let batch = json!({"type":"batchModify","modifies":[{"oid":1,"order":leg}]});
    for act in [modify(1, &leg), batch] {
        let mut e = seeded(&json!([bid(A, 1, &json!({"reduceOnly":true}))]), 5);
        assert_eq!(next_after(&mut e, &act), 6, "{act}");
        let b = block(12, &[(A, cancel(1), refused())], &json!([]));
        let gone = statuses(
            "cancel",
            &json!([{"error":"Order was never placed, already canceled, or filled. asset=0"}]),
        );
        assert_eq!(run(&mut e, &b).results, [ActionResult::Response(gone)]);
    }
}

/// A fired trigger rests with no action to explain it: whether it is
/// reduce-only is unknown, so a modify of it has no answer.
#[test]
fn an_unexplained_order_has_an_unknown_reduce_only_flag() {
    let mut e = seeded(&json!([]), 5);
    let b = block(11, &[], &json!([new_diff(A, 3, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let act = modify(3, &order(true, "Gtc", None));
    let b = block(12, &[(A, act, refused())], &json!([]));
    assert_eq!(run(&mut e, &b).results, [ActionResult::Unsupported]);
}

/// Its old oid says nothing about the next one either.
#[test]
fn an_old_oid_does_not_lower_the_counter() {
    let mut e = seeded(&json!([]), 100);
    let b = block(11, &[], &json!([new_diff(A, 40, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let act = orders(&[order(true, "Gtc", None)], &json!("na"));
    let b = block(12, &[(B, act, refused())], &json!([]));
    assert_eq!(run(&mut e, &b).book_diffs[0].oid, 100);
}

/// The end check compares what corrections have to keep, not only the rows,
/// and a correction does keep it: flag, cloid and priority of native's legs.
#[test]
fn the_end_check_sees_flag_cloid_and_priority() {
    let mut leg = order(true, "Alo", Some(CLOID));
    leg["r"] = true.into();
    let act = orders(&[leg], &json!({"p":7}));
    let placed = statuses("order", &json!([{"resting":{"oid":5,"cloid":CLOID}}]));
    let b = block(11, &[(A, act, placed)], &json!([new_diff(A, 5, "1.0")]));
    let mut e = seeded(&json!([]), 5);
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let check = |extra: Value| {
        let o = bid(A, 5, &extra);
        let snap = json!([11, [["BTC", [[o], []]]]]).to_string();
        let c = e.end_check(&L4Snapshot::from_json(&snap).unwrap(), Some(11));
        c.difference
    };
    let right = json!({"reduceOnly":true,"cloid":CLOID,"priority":7});
    assert_eq!(check(right.clone()), None);
    for (key, wrong) in [
        ("reduceOnly", json!(false)),
        ("cloid", json!(null)),
        ("priority", json!(3)),
    ] {
        let mut other = right.clone();
        other[key] = wrong;
        assert!(check(other).is_some(), "{key}");
    }
}

/// 2^53 lots print like 2^53 + 1, so a correction must not take either.
#[test]
fn a_size_two_doubles_share_is_not_read() {
    for (size, fails) in [("900719925474099.0", 0), ("900719925474099.2", 1)] {
        let mut e = seeded(&json!([]), 5);
        let b = block(11, &[], &json!([new_diff(A, 5, size)]));
        let out = run(&mut e, &b);
        e.resync_block(&b, &out);
        assert_eq!(e.resync_errors, fails, "{size}");
    }
}

fn fill(user: &str, start: &str, side: &str, sz: &str) -> NativeFill {
    let f = json!({"coin":"BTC","side":side,"sz":sz,"startPosition":start});
    let mut f: NativeFill = serde_json::from_value(f).unwrap();
    f.user = user.into();
    f
}

/// Answers to A's `scheduleCancel` of `lead` ms from now, with the volume
/// `cents` in the seed.
fn timer(e: &mut HlExecEngine, height: u64, lead: Option<u64>) -> ActionResult {
    let mut act = json!({"type":"scheduleCancel"});
    let mut b = block(height, &[(A, act.clone(), refused())], &json!([]));
    if let Some(lead) = lead {
        act["time"] = (b.block().time_ns / 1_000_000 + lead).into();
        b = block(height, &[(A, act, refused())], &json!([]));
    }
    run(e, &b).results.remove(0)
}

fn with_volume(cents: u64) -> HlExecEngine {
    let mut e = seeded(&json!([bid(A, 1, &json!({}))]), 5);
    let seed = json!({"height":10,"volume_cents":[[A, cents]]});
    let seed: AccountSeed = serde_json::from_value(seed).unwrap();
    e.seed_accounts(&seed).unwrap();
    e
}

fn error(text: &str) -> ActionResult {
    ActionResult::Response(json!({"status":"err","response":text}))
}

/// The texts, the volume and its printing are recorded; users are made up.
#[test]
fn schedule_cancel_answers() {
    let early = "Scheduled cancel time too early, must be at least 5 seconds from now.";
    let volume = |v: &str| {
        error(&format!(
            "Cannot set scheduled cancel time until enough volume traded. \
             Required: $1000000. Traded: ${v}."
        ))
    };
    let done = ActionResult::Response(json!({"status":"ok","response":{"type":"default"}}));
    let e = &mut with_volume(100_000_000);
    assert_eq!(timer(e, 11, Some(5_000)), done);
    assert_eq!(timer(e, 12, None), done);
    assert_eq!(timer(e, 13, Some(4_999)), error(early));
    for (cents, text) in [
        (17_100_773, "171007.73"),
        (120, "1.2"),
        (99_999_900, "999999"),
    ] {
        let e = &mut with_volume(cents);
        assert_eq!(timer(e, 11, Some(5_000)), volume(text));
        assert_eq!(timer(e, 12, None), volume(text));
        // Both reasons at once were never recorded.
        assert_eq!(timer(e, 13, Some(10)), ActionResult::Unsupported);
    }
    // No volume in the seed.
    let e = &mut seeded(&json!([]), 5);
    assert_eq!(timer(e, 11, Some(60_000)), ActionResult::Unsupported);
}

/// A fill adds an unknown amount: enough volume stays enough, too little has
/// no text to print any more.
#[test]
fn a_fill_makes_the_volume_a_lower_bound() {
    for (cents, known) in [(100_000_000, true), (99_999_999, false)] {
        let e = &mut with_volume(cents);
        let sell = orders(&[order(false, "Gtc", None)], &json!("na"));
        let b = block(11, &[(B, sell, refused())], &json!([]));
        assert_eq!(run(e, &b).book_diffs.len(), 2);
        let after = timer(e, 12, Some(60_000));
        assert_eq!(after != ActionResult::Unsupported, known, "{cents}");
    }
}

/// A correction takes native's fills, so who traded is known only when the
/// caller passes them on.
#[test]
fn a_correction_needs_natives_fills_for_the_volume() {
    for (traders, known) in [(None, false), (Some(vec![B]), true), (Some(vec![A]), false)] {
        let e = &mut with_volume(5);
        let b = block(11, &[], &json!([]));
        let out = run(e, &b);
        e.resync_block(&b, &out);
        if let Some(t) = traders {
            let fills: Vec<NativeFill> = t.iter().map(|u| fill(u, "0.0", "B", "1.0")).collect();
            e.learn_fills(&fills);
        }
        let after = timer(e, 12, Some(60_000));
        assert_eq!(after != ActionResult::Unsupported, known);
    }
}

#[test]
fn an_account_seed_of_another_height_is_refused() {
    let mut e = seeded(&json!([]), 5);
    let mut s = AccountSeed {
        height: 9,
        ..AccountSeed::default()
    };
    assert!(e.seed_accounts(&s).is_err());
    s.height = 10;
    assert!(e.seed_accounts(&s).is_ok());
    s.volume_cents = vec![("no address".into(), 1)];
    assert!(e.seed_accounts(&s).is_err());
}

/// A is short 3.0 (30 lots) unless `users` leaves it out.
fn with_position(users: &Value) -> HlExecEngine {
    let mut e = seeded(&json!([bid(B, 1, &json!({}))]), 5);
    let seed = json!({"height":10,"users":users,"positions":[[A,"BTC",-30]]});
    let seed: AccountSeed = serde_json::from_value(seed).unwrap();
    e.seed_accounts(&seed).unwrap();
    e
}

/// A sub-account trades on its master's approval, up to the fee approved.
#[test]
fn a_sub_accounts_builder_fee_is_approved_by_its_master() {
    let m = "0xcccccccccccccccccccccccccccccccccccccccc";
    for (masters, approver, fee, answered) in [
        (json!([[A, m]]), m, 10, true),
        (json!([[A, m]]), m, 11, false),
        (json!([[A, m]]), A, 10, false),
        (json!([]), m, 10, false),
    ] {
        let mut e = seeded(&json!([]), 5);
        let seed = json!({"height":10,"approvals":[[approver, B, 10]],"masters":masters});
        let seed: AccountSeed = serde_json::from_value(seed).unwrap();
        e.seed_accounts(&seed).unwrap();
        let mut act = orders(&[order(true, "Gtc", None)], &json!("na"));
        act["builder"] = json!({"b":B,"f":fee});
        let ua = UserAction {
            action_type: "order",
            action: &act,
            nonce: 1,
            user: Some(A),
            vault_address: Some(A),
            expires_after: None,
            signature: None,
        };
        let out = e.execute_block(1_000_000_000, &[ua]);
        assert_eq!(out.results[0] != ActionResult::Unsupported, answered);
    }
}

fn reduce(px: &str, sz: &str, tif: &str) -> Value {
    let mut o = order(true, tif, None);
    o["p"] = px.into();
    o["s"] = sz.into();
    o["r"] = true.into();
    orders(&[o], &json!("na"))
}

fn answer(e: &mut HlExecEngine, height: u64, act: Value) -> (ActionResult, Vec<BookDiff>) {
    let mut out = run(e, &block(height, &[(A, act, refused())], &json!([])));
    (out.results.remove(0), out.book_diffs)
}

/// Cut to the position; the text of the refusal is recorded.
#[test]
fn a_reduce_only_order_follows_the_position() {
    let e = &mut with_position(&json!([A]));
    let (r, d) = answer(e, 11, reduce("99", "5", "Alo"));
    assert!(matches!(r, ActionResult::Response(_)));
    let native: Vec<BookDiff> = serde_json::from_value(json!([{"user":A,"oid":5,"coin":"BTC",
        "px":"99.0","side":"B","raw_book_diff":{"new":{"sz":"3.0"}}}]))
    .unwrap();
    assert_eq!(d, native);
    // The other way there is nothing to reduce.
    let mut sell = reduce("101", "5", "Gtc");
    sell["orders"][0]["b"] = false.into();
    let text = "Reduce only order would increase position. asset=0";
    let expect = ActionResult::Response(statuses("order", &json!([{"error":text}])));
    assert_eq!(answer(e, 12, sell), (expect, vec![]));
}

/// No position known: no answer, whatever the rest of the state says.
#[test]
fn a_reduce_only_order_of_an_unknown_account_has_no_answer() {
    let e = &mut with_position(&json!([]));
    let (r, d) = answer(e, 11, reduce("99", "1", "Alo"));
    assert_eq!((r, d), (ActionResult::Unsupported, vec![]));
}

/// After a correction the position is native's: the fill's start and size.
/// Without the fills it is unknown, for everyone.
#[test]
fn a_correction_takes_the_position_from_natives_fills() {
    for (fills, rests) in [
        (Some(vec![fill(A, "-3.0", "B", "1.0")]), Some("2.0")),
        (Some(vec![fill(A, "-3.0", "A", "1.0")]), Some("4.0")),
        (Some(vec![fill(B, "0.0", "A", "1.0")]), Some("3.0")),
        (Some(vec![fill(A, "what", "B", "1.0")]), None),
        (None, None),
    ] {
        let e = &mut with_position(&json!([A]));
        let b = block(11, &[], &json!([]));
        let out = run(e, &b);
        e.resync_block(&b, &out);
        if let Some(f) = &fills {
            e.learn_fills(f);
        }
        let (r, d) = answer(e, 12, reduce("99", "9", "Alo"));
        assert_eq!(r != ActionResult::Unsupported, rests.is_some());
        let sz = d.first().map(|d| match &d.raw_book_diff {
            DiffKind::New { sz, .. } => sz.as_str(),
            other => panic!("{other:?}"),
        });
        assert_eq!(sz, rests);
    }
}

/// An order that rests without an action to explain it may be reduce-only,
/// so what still fits the position is unknown.
#[test]
fn an_unexplained_order_makes_the_reduce_only_answer_unknown() {
    let e = &mut with_position(&json!([A]));
    let b = block(11, &[], &json!([new_diff(A, 3, "1.0")]));
    let out = run(e, &b);
    e.resync_block(&b, &out);
    e.learn_fills(&[]);
    let (r, _) = answer(e, 12, reduce("99", "1", "Alo"));
    assert_eq!(r, ActionResult::Unsupported);
}

fn cancelled() -> ActionResult {
    ActionResult::Response(statuses("cancel", &json!(["success"])))
}

fn never_placed() -> ActionResult {
    let text = "Order was never placed, already canceled, or filled. asset=0";
    ActionResult::Response(statuses("cancel", &json!([{ "error": text }])))
}

/// Our answer to one action after native placed oid 5 as `native` says.
fn correct(e: &mut HlExecEngine, act: &Value, native: Value, diffs: &Value) -> ActionResult {
    let b = block(11, &[(A, act.clone(), native)], diffs);
    let mut out = run(e, &b);
    e.resync_block(&b, &out);
    out.results.remove(0)
}

/// A trigger order sent on its own is answered `resting` with its oid, though
/// it is not on the book.
#[test]
fn a_trigger_on_its_own_rests_and_can_be_cancelled() {
    let act = orders(&[trigger(CLOID)], &json!("na"));
    for native in [5, 8] {
        for (then, want) in [
            (cancel(native), cancelled()),
            (by_cloid(CLOID), cancelled()),
            (cancel(4), never_placed()),
        ] {
            let e = &mut seeded(&json!([]), 5);
            let rests = |o: u64| statuses("order", &json!([{"resting":{"oid":o,"cloid":CLOID}}]));
            let ours = correct(e, &act, rests(native), &json!([]));
            assert_eq!(ours, ActionResult::Response(rests(5)));
            let (r, d) = answer(e, 12, then);
            assert_eq!((r, d), (want, vec![]), "native's oid {native}");
        }
    }
}

/// `positionTpsl`: text and no oid, also with size 0 for the whole position.
/// The order beside it says that native counts as we do.
#[test]
fn a_position_trigger_waits_and_the_oids_around_it_say_which_it_is() {
    let mut whole = trigger(CLOID);
    whole["s"] = "0".into();
    let act = orders(
        &[trigger("0x00000000000000000000000000000001"), whole],
        &json!("positionTpsl"),
    );
    let waits = || statuses("order", &json!(["waitingForTrigger", "waitingForTrigger"]));
    let next = orders(&[order(true, "Gtc", None)], &json!("na"));
    for native in [7, 9] {
        let e = &mut seeded(&json!([]), 5);
        let placed = statuses("order", &json!([{"resting":{"oid":native}}]));
        let b = block(
            11,
            &[(A, act.clone(), waits()), (B, next.clone(), placed)],
            &json!([new_diff(B, native, "1.0")]),
        );
        let out = run(e, &b);
        assert_eq!(out.results[0], ActionResult::Response(waits()));
        let ours = statuses("order", &json!([{"resting":{"oid":7}}]));
        assert_eq!(out.results[1], ActionResult::Response(ours));
        e.resync_block(&b, &out);
        assert_eq!(answer(e, 12, cancel(native - 1)).0, cancelled());
        assert_eq!(answer(e, 13, by_cloid(CLOID)).0, never_placed());
        assert_eq!(answer(e, 14, cancel(native - 2)).0, cancelled());
        assert_eq!(answer(e, 15, cancel(native - 3)).0, never_placed());
    }
}

/// Size 0 stands for the whole position in every kind of request: native took
/// 229 of 229 in `na` orders and modifies, all of them reduce-only.
#[test]
fn a_trigger_for_the_whole_position_waits_however_it_is_sent() {
    let whole = |reduce_only: bool| {
        let mut o = trigger(CLOID);
        o["s"] = "0".into();
        o["r"] = reduce_only.into();
        o
    };
    let rests = |o: u64| statuses("order", &json!([{"resting":{"oid":o,"cloid":CLOID}}]));
    let default = json!({"status":"ok","response":{"type":"default"}});
    let e = &mut seeded(&json!([]), 5);
    let mut sent = orders(&[whole(true)], &json!("na"));
    assert_eq!(
        answer(e, 11, sent.clone()).0,
        ActionResult::Response(rests(5))
    );
    let batch = json!({"type":"batchModify","modifies":[{"oid":5,"order":whole(true)}]});
    assert_eq!(answer(e, 12, batch).0, ActionResult::Response(rests(6)));
    let one = json!({"type":"modify","oid":6,"order":whole(true)});
    assert_eq!(answer(e, 13, one).0, ActionResult::Response(default));
    // Not recorded for one that may open a position.
    sent["orders"] = json!([whole(false)]);
    let b = block(14, &[(A, sent, rests(8))], &json!([]));
    assert_eq!(run(e, &b).results[0], ActionResult::Unsupported);
}

/// Native's block is read in the order of its actions: what it placed and then
/// cancelled, replaced or fired waits no more.
#[test]
fn a_trigger_placed_and_gone_in_one_block_does_not_wait() {
    let rests = |o: u64| statuses("order", &json!([{"resting":{"oid":o,"cloid":CLOID}}]));
    let place = || (A, orders(&[trigger(CLOID)], &json!("na")), rests(5));
    let batch = json!({"type":"batchModify","modifies":[{"oid":5,"order":trigger(CLOID)}]});
    let gone = statuses("cancel", &json!(["success"]));
    for (acts, diffs, left) in [
        (vec![place(), (A, cancel(5), gone)], json!([]), None),
        (vec![place(), (A, batch, rests(6))], json!([]), Some(6)),
        (vec![place()], json!([new_diff(A, 5, "1.0")]), None),
    ] {
        let e = &mut seeded(&json!([]), 5);
        let b = block(11, &acts, &diffs);
        let out = run(e, &b);
        e.resync_block(&b, &out);
        if diffs == json!([]) {
            assert_eq!(answer(e, 12, cancel(5)).0, never_placed(), "{acts:?}");
        } else {
            let (r, d) = answer(e, 12, cancel(5));
            assert_eq!((r, d.len()), (cancelled(), 1), "it is on the book");
            assert_eq!(answer(e, 13, cancel(5)).0, never_placed());
        }
        if let Some(o) = left {
            assert_eq!(answer(e, 13, cancel(o)).0, cancelled());
        }
    }
}

/// The old one is gone and the new one waits, also where native says so.
#[test]
fn a_trigger_replaces_a_trigger() {
    let t = json!({"isTrigger":true,"cloid":CLOID});
    let snap = json!([10, [["BTC", [[bid(A, 3, &t)], []]]]]).to_string();
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let snap = L4Snapshot::from_json(&snap).unwrap();
    let batch = json!({"type":"batchModify","modifies":[{"oid":CLOID,"order":trigger(CLOID)}]});
    let rests = statuses("order", &json!([{"resting":{"oid":5,"cloid":CLOID}}]));
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(5)).unwrap();
    let r = correct(&mut e, &batch, rests.clone(), &json!([]));
    assert_eq!(r, ActionResult::Response(rests));
    assert_eq!(answer(&mut e, 12, cancel(3)).0, never_placed());
    assert_eq!(answer(&mut e, 13, by_cloid(CLOID)).0, cancelled());
}

/// Fired: it rests or filled at once, and a cancel finds no waiting order.
#[test]
fn a_fired_trigger_waits_no_more() {
    let act = orders(&[trigger(CLOID)], &json!("na"));
    let rests = statuses("order", &json!([{"resting":{"oid":5,"cloid":CLOID}}]));
    let e = &mut seeded(&json!([]), 5);
    correct(e, &act, rests, &json!([]));
    let b = block(12, &[], &json!([]));
    let out = run(e, &b);
    e.resync_block(&b, &out);
    let fill = json!({"coin":"BTC","side":"A","sz":"1.0","startPosition":"1.0","oid":5});
    let fill = NativeFill {
        user: A.into(),
        ..serde_json::from_value(fill).unwrap()
    };
    e.learn_fills(&[fill]);
    assert_eq!(answer(e, 13, cancel(5)).0, never_placed());
}

/// When a trigger we were told of fires, its order rests with what the
/// trigger said: flag, cloid and priority are known.
#[test]
fn a_fired_trigger_is_explained_by_the_trigger() {
    let extra = json!({"isTrigger":true,"reduceOnly":true,"cloid":CLOID,"priority":0});
    let snap = json!([10, [["BTC", [[bid(A, 3, &extra)], []]]]]).to_string();
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let snap = L4Snapshot::from_json(&snap).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(5)).unwrap();
    let b = block(11, &[], &json!([new_diff(A, 3, "1.0")]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    let end = |extra: &Value| {
        let s = json!([11, [["BTC", [[bid(A, 3, extra)], []]]]]).to_string();
        e.end_check(&L4Snapshot::from_json(&s).unwrap(), Some(11))
    };
    let c = end(&json!({"reduceOnly":true,"cloid":CLOID,"priority":0}));
    assert_eq!((c.difference, c.in_doubt), (None, 0));
    assert!(end(&json!({"reduceOnly":false,"cloid":CLOID,"priority":0}))
        .difference
        .is_some());
}

fn twap_order(sz: &str, minutes: u64, reduce_only: bool) -> Value {
    json!({"type": "twapOrder", "twap":
        {"a": 0, "b": true, "s": sz, "r": reduce_only, "m": minutes, "t": false}})
}

fn twap_status(s: &Value) -> Value {
    json!({"status": "ok", "response": {"type": "twapOrder", "data": {"status": s}}})
}

fn answers(e: &mut HlExecEngine, h: u64, acts: &[Value]) -> Vec<Option<Value>> {
    let any = json!({"status": "err", "response": "x"});
    let acts: Vec<_> = acts.iter().map(|a| (A, a.clone(), any.clone())).collect();
    let b = block(h, &acts, &json!([]));
    let results = run(e, &b).results;
    let one = |r| match r {
        ActionResult::Response(v) => Some(v),
        ActionResult::Unsupported => None,
    };
    results.into_iter().map(one).collect()
}

/// The next ids after the last one native gave; nothing before it gave one,
/// nor for orders of a kind it was not seen to take.
#[test]
fn a_twap_order_gets_the_next_id() {
    let running = |id: u64| Some(twap_status(&json!({"running": {"twapId": id}})));
    let mut e = seeded(&json!([bid(A, 1, &json!({}))]), 5);
    let mut sell = order(false, "Gtc", None);
    sell["p"] = json!("101");
    let rests = statuses("order", &json!([{"resting": {"oid": 5}}]));
    let mut ask = new_diff(B, 5, "1.0");
    ask["side"] = json!("A");
    ask["px"] = json!("101.0");
    let first = twap_order("5", 30, false);
    let b = block(
        11,
        &[
            (B, orders(&[sell], &json!("na")), rests),
            (A, first.clone(), running(7).unwrap()),
        ],
        &json!([ask]),
    );
    let out = run(&mut e, &b);
    assert_eq!(out.results[1], ActionResult::Unsupported);
    e.resync_block(&b, &out);
    let asked = [
        first,
        twap_order("1.1", 30, false), // 110.55 dollars
        twap_order("5", 4, false),
        twap_order("5", 10_081, false),
        twap_order("5", 30, true),
        twap_order("1.2", 5, false),
    ];
    let want = [running(8), None, None, None, None, running(9)];
    assert_eq!(answers(&mut e, 12, &asked), want);
}

/// A TWAP of our own answer runs without a correction, and one that native
/// refused after all does not.
#[test]
fn a_twap_we_answered_runs_until_a_correction_takes_it_back() {
    let running = |id: u64| twap_status(&json!({"running": {"twapId": id}}));
    let mut sell = order(false, "Gtc", None);
    sell["p"] = json!("101");
    sell["s"] = json!("40");
    let rests = statuses("order", &json!([{"resting": {"oid": 5}}]));
    let mut ask = new_diff(B, 5, "40.0");
    ask["side"] = json!("A");
    ask["px"] = json!("101.0");
    for (corrected, ids, next) in [(false, vec![7, 8], 9), (true, vec![7], 8)] {
        let mut e = seeded(&json!([bid(A, 1, &json!({}))]), 5);
        let acts = [
            (B, orders(&[sell.clone()], &json!("na")), rests.clone()),
            (A, twap_order("5", 5, false), running(7)),
        ];
        let b = block(11, &acts, &json!([ask]));
        let out = run(&mut e, &b);
        e.resync_block(&b, &out);
        let no = json!({"status": "err", "response": "x"});
        let b = block(12, &[(A, twap_order("6", 5, false), no)], &json!([]));
        let out = run(&mut e, &b);
        assert_eq!(out.results, [ActionResult::Response(running(8))]);
        if corrected {
            e.resync_block(&b, &out);
        }
        e.execute_block(b.block().time_ns + 1_000_000_000, &[]);
        assert_eq!(e.compare_slices(&[]).only_ours, ids);
        let said = answers(&mut e, 13, &[twap_order("5", 5, false)]);
        assert_eq!(said, [Some(running(next))]);
    }
}

/// A market native called halted stays so until something says it trades.
#[test]
fn a_twap_order_on_a_halted_market_is_refused() {
    let halted = twap_status(&json!({"error": "Trading is halted."}));
    let ask = [twap_order("5", 30, false)];
    let mut e = seeded(&json!([]), 5);
    assert_eq!(answers(&mut e, 11, &ask), [None]);
    let b = block(12, &[(A, ask[0].clone(), halted.clone())], &json!([]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    assert_eq!(answers(&mut e, 13, &ask), [Some(halted.clone())]);
    let resume = json!({"type": "perpDeploy", "haltTrading": {"coin": "BTC", "isHalted": false}});
    let done = json!({"status": "ok", "response": {"type": "default"}});
    let b = block(14, &[(B, resume, done)], &json!([]));
    let out = run(&mut e, &b);
    e.resync_block(&b, &out);
    assert_eq!(answers(&mut e, 15, &ask), [None]);
}
