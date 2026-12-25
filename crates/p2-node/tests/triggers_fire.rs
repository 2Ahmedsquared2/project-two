//! Trigger orders fire at new prices: those of the snapshot, once a seed says
//! what they do, and those sent since. Addresses and oids are made up.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_block::decode_block;
use hl_node_convert::node::BookDiff;
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::engine::{ActionResult, BlockOutcome, Engine};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::ReplayBlock;
use serde_json::{json, Value};

const HOLDER: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MAKER: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const VALIDATOR: &str = "0xcccccccccccccccccccccccccccccccccccccccc";

/// BTC in tenths of a dollar and of a coin: the holder is long 2.0, the maker
/// bids 5.0 at 99 and asks 5.0 at 101. Order 3 is a stop at 95.
fn seeded(triggers: &Value) -> HlExecEngine {
    seeded_with(triggers, &Value::Null)
}

fn seeded_with(triggers: &Value, votes: &Value) -> HlExecEngine {
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let quote = |side: &str, px: &str, oid: u64| json!([MAKER, {"side":side,"limitPx":px,"sz":"5.0","oid":oid,"timestamp":1000}]);
    let stop = json!([HOLDER, {"side":"A","limitPx":"0","sz":"0","oid":3,"timestamp":1000,"isTrigger":true}]);
    let book = json!([[quote("B", "99.0", 1), stop], [quote("A", "101.0", 2)]]);
    let snap = L4Snapshot::from_json(&json!([10, [["BTC", book]]]).to_string()).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(5)).unwrap();
    let mut seed = json!({"height":10,"users":[HOLDER, MAKER],"positions":[[HOLDER,"BTC",20]],
        "margin":{"dexes":[0],"assets":[["BTC",1000,1000,20,false]],
            "users":[[HOLDER,"i"],[MAKER,"i"]],"cash":[[HOLDER,0,1_000_000_000],[MAKER,0,1_000_000_000]],
            "positions":[[HOLDER,"BTC",20,20,false,0]],"tracker":[],"tracked":[],"spot":[]}});
    if !triggers.is_null() {
        seed["triggers"] = triggers.clone();
    }
    if !votes.is_null() {
        seed["margin"]["votes"] = votes.clone();
    }
    e.seed_accounts(&serde_json::from_value(seed).unwrap())
        .unwrap();
    e
}

fn stop_at_95() -> Value {
    json!({"orders":[{"oid":3,"px":950,"tpsl":"sl","buy":false,"limit":900,"sz":null,
        "reduce_only":true,"rests":false,"parent":null,"pair":null}],
        "users":[HOLDER],"positions":[[HOLDER,"BTC",20]]})
}

fn block(height: u64, acts: &[(&str, Value, Value)], diffs: &Value) -> ReplayBlock {
    let sig =
        json!({"r":format!("0x{}", "1".repeat(64)),"s":format!("0x{}", "2".repeat(64)),"v":27});
    let hash = format!("0x{}", "b4".repeat(32));
    let signed = acts
        .iter()
        .map(|a| json!({"signature":sig,"action":a.1,"nonce":1}));
    let signed: Vec<Value> = signed.collect();
    let answers = acts.iter().map(|a| json!({"user":a.0,"res":a.2}));
    let answers: Vec<Value> = answers.collect();
    let line = json!({"abci_block":{"time":"2025-09-08T00:00:01.000000000","round":2,"parent_round":1,
        "proposer":VALIDATOR,"hardfork":{"version":57,"round":1},
        "signed_action_bundles":[[hash,{"signed_actions":signed,
            "broadcaster":VALIDATOR,"broadcaster_nonce":1}]]},
        "resps":{"Full":[[hash, answers]]}});
    let b = decode_block(&line.to_string()).unwrap();
    let ms = b.time_ns / 1_000_000;
    let d: Vec<BookDiff> = serde_json::from_value(diffs.clone()).unwrap();
    ReplayBlock::new(height, b, Some((ms, d))).unwrap()
}

/// A block with nothing but BTC's price; the changes it made to the book.
fn price(e: &mut HlExecEngine, px: &str) -> BlockOutcome {
    let set = json!({"type":"SetGlobalAction","pxs":[[px, px]],"externalPerpPxs":[],
        "usdtUsdcPx":"1.0","nativePx":"61.31"});
    let ok = json!({"status":"ok","response":{"type":"default"}});
    let b = block(12, &[(VALIDATOR, set, ok)], &json!([]));
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    e.learn_block(&b, Some(&[]), false);
    out
}

/// The maker's bid, 5.0 before, after the holder's 2.0 were sold to it.
fn sold() -> Vec<BookDiff> {
    serde_json::from_value(
        json!([{"user":MAKER,"oid":1,"coin":"BTC","px":"99.0","side":"B",
        "raw_book_diff":{"update":{"origSz":"5.0","newSz":"3.0"}}}]),
    )
    .unwrap()
}

#[test]
fn a_seeded_stop_fires() {
    let mut e = seeded(&stop_at_95());
    assert_eq!(price(&mut e, "95.1").book_diffs, []);
    assert_eq!(price(&mut e, "95.0").book_diffs, sold());
    assert_eq!(price(&mut e, "94.0").book_diffs, [], "once");
}

#[test]
fn nothing_fires_without_the_seed() {
    let mut e = seeded(&Value::Null);
    assert_eq!(price(&mut e, "95.0").book_diffs, []);
}

#[test]
fn a_seeded_trigger_that_the_snapshot_lacks_is_an_error() {
    let mut e = seeded(&Value::Null);
    let mut t = stop_at_95();
    t["orders"][0]["oid"] = 4.into();
    let seed = json!({"height":10,"triggers":t});
    let r = e.seed_accounts(&serde_json::from_value(seed).unwrap());
    assert!(r.unwrap_err().contains("not in the snapshot"));
}

fn trigger(px: &str, tpsl: &str) -> Value {
    json!({"a":0,"b":false,"p":"90","s":"0","r":true,
        "t":{"trigger":{"isMarket":true,"triggerPx":px,"tpsl":tpsl}}})
}

/// A pair sent for the whole position, learnt from a block like native's and
/// from a corrected one. The order behind it says which oids the pair took.
#[test]
fn a_pair_sent_since_fires_once() {
    for equal in [true, false] {
        let mut none = stop_at_95();
        none["orders"] = json!([]);
        let mut e = seeded(&none);
        let both = json!({"type":"order","orders":[trigger("120", "tp"), trigger("96", "sl")],
            "grouping":"positionTpsl"});
        let waits = json!({"status":"ok","response":{"type":"order",
            "data":{"statuses":["waitingForTrigger","waitingForTrigger"]}}});
        let bid = json!({"type":"order","grouping":"na","orders":[
            {"a":0,"b":true,"p":"98","s":"3","r":false,"t":{"limit":{"tif":"Gtc"}}}]});
        let rests = json!({"status":"ok","response":{"type":"order",
            "data":{"statuses":[{"resting":{"oid":7}}]}}});
        let new = json!([{"user":MAKER,"oid":7,"coin":"BTC","px":"98.0","side":"B",
            "raw_book_diff":{"new":{"sz":"3.0"}}}]);
        let b = block(11, &[(HOLDER, both, waits), (MAKER, bid, rests)], &new);
        let out = e.execute_block(b.block().time_ns, &b.user_actions());
        if !equal {
            e.resync_block(&b, &out);
            e.learn_fills(&[]);
        }
        e.learn_block(&b, Some(&[]), !equal);
        assert_eq!(price(&mut e, "97.0").book_diffs, []);
        assert_eq!(price(&mut e, "96.0").book_diffs, sold(), "equal: {equal}");
    }
}

/// A take-profit with a limit fires and rests with its old oid. Its action
/// explains it, also when the block that brought it needed no correction: its
/// owner's position stays known, and the stop of the snapshot fires.
#[test]
fn a_trigger_native_fired_leaves_its_owners_position_known() {
    for equal in [true, false] {
        let mut e = seeded(&stop_at_95());
        let act = json!({"type":"order","grouping":{"p":0},"orders":[
            {"a":0,"b":false,"p":"102","s":"1","r":false,
             "t":{"trigger":{"isMarket":false,"triggerPx":"110","tpsl":"tp"}}}]});
        let ok = json!({"status":"ok","response":{"type":"order",
            "data":{"statuses":[{"resting":{"oid":5}}]}}});
        let b = block(11, &[(HOLDER, act, ok)], &json!([]));
        let out = e.execute_block(b.block().time_ns, &b.user_actions());
        assert_eq!(
            out.results,
            [ActionResult::Response(b.native_responses()[0].clone())]
        );
        if !equal {
            e.resync_block(&b, &out);
            e.learn_fills(&[]);
        }
        e.learn_block(&b, Some(&[]), !equal);
        let rests = json!([{"user":HOLDER,"oid":5,"coin":"BTC","px":"102.0","side":"A",
            "raw_book_diff":{"new":{"sz":"1.0"}}}]);
        let b = block(12, &[], &rests);
        let out = e.execute_block(b.block().time_ns, &b.user_actions());
        assert_eq!(out.book_diffs, []);
        e.resync_block(&b, &out);
        e.learn_fills(&[]);
        e.learn_block(&b, Some(&[]), true);
        assert_eq!(price(&mut e, "95.0").book_diffs, sold(), "equal: {equal}");
    }
}

/// The price sent is under the stop's 95, the book and the validators' votes
/// are not: native does not fire it. With a vote at 94 it does.
#[test]
fn the_validators_votes_are_part_of_the_mark() {
    for voted in [false, true] {
        // Ten seconds before the blocks: the medians are taken anew.
        let votes = json!({"last_ms":1_757_289_591_000_u64,"voters":[VALIDATOR],"assets":[
            {"coin":"BTC","sum":0,"weight":380_000,"taken":[1000,1000],"votes":[[1000,1000]]}]});
        let mut e = seeded_with(&stop_at_95(), &votes);
        if voted {
            let vote = json!({"type":"validatorL1UpdateReferenceOracle",
                "oraclePxs":[["BTC","94.0"]],"externalPerpPxs":[["BTC","94.0"]],
                "scalarUpdates":{"usdtUsdcPx":"1.0","nativePx":"61.31"}});
            let ok = json!({"status":"ok","response":{"type":"default"}});
            let b = block(11, &[(VALIDATOR, vote, ok)], &json!([]));
            e.execute_block(b.block().time_ns, &b.user_actions());
            e.learn_block(&b, Some(&[]), false);
        }
        let fired = price(&mut e, "94.0").book_diffs;
        assert_eq!(fired, if voted { sold() } else { vec![] }, "voted: {voted}");
    }
}

#[test]
fn votes_that_do_not_fit_the_voters_are_an_error() {
    let votes = json!({"last_ms":1,"voters":[VALIDATOR],"assets":[
        {"coin":"BTC","sum":0,"weight":1,"taken":[1,1],"votes":[]}]});
    let mut e = seeded(&Value::Null);
    let seed = json!({"height":10,"margin":{"dexes":[0],"assets":[],"users":[],"cash":[],
        "positions":[],"tracker":[],"tracked":[],"spot":[],"votes":votes}});
    let r = e.seed_accounts(&serde_json::from_value(seed).unwrap());
    assert!(r.unwrap_err().contains("one for each voter"));
}
