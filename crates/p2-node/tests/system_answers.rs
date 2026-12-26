//! Answers to actions that are not orders: leverage, isolated margin, referrer,
//! account mode, votes of validators and prices. Addresses are made up; texts
//! and shapes are native's.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_block::decode_block;
use hl_node_convert::node::BookDiff;
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::ReplayBlock;
use serde_json::{json, Value};

/// Block time, ms.
const T: u64 = 1_757_289_601_000;
const SWITCH: &str = "Cannot switch leverage type with open position.";
const NO_CROSS: &str = "Cross margin is not allowed for this asset.";
const TOO_HIGH: &str = "Invalid leverage value";

/// The `n`-th made-up address.
fn u(n: u8) -> String {
    format!("0x{}", format!("{n:02x}").repeat(20))
}

/// BTC: 40x, 20x in its last tier. GOLD: 25x, isolated only. `xyz:AA`: a
/// builder dex. User 1 is long BTC, user 2 has a BTC order at 100, user 3
/// nothing.
fn engine(system: &Value) -> HlExecEngine {
    let grid = |asset, coin: &str| AssetGrid {
        usdc_quote: false,
        asset,
        coin: coin.into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let grids = [grid(0, "BTC"), grid(1, "GOLD"), grid(110_000, "xyz:AA")];
    let o = |side: &str, px: &str, oid: u64| json!([u(2), {"side":side,"limitPx":px,"sz":"1.0","oid":oid,"timestamp":1000}]);
    let books = json!([
        10,
        [
            ["BTC", [[o("B", "100.0", 1)], []]],
            ["GOLD", [[], []]],
            ["xyz:AA", [[o("B", "99.9", 2)], [o("A", "100.1", 3)]]]
        ]
    ]);
    let snap = L4Snapshot::from_json(&books.to_string()).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&grids, &snap, 10, &NextOid::given(5)).unwrap();
    let mut s = json!({
        "assets": [{"coin":"BTC","max":40,"last_tier":20,"cross":true},
            {"coin":"GOLD","max":25,"last_tier":25,"cross":false},
            {"coin":"xyz:AA","max":10,"last_tier":10,"cross":true}],
        "leverage": [], "modes": [], "referred": [], "referral_closed": [], "referral_codes": [],
        "bridge_signers": [], "validators": [], "oracle_dexes": [], "multisigs": []});
    for (k, v) in system.as_object().unwrap() {
        s[k] = v.clone();
    }
    // The margin seed is no part of the system's.
    let margin = s.as_object_mut().unwrap().remove("margin");
    let seed = json!({"height":10, "users":[u(1), u(2), u(3)], "positions":[[u(1), "BTC", 5]],
        "system":s, "margin":margin});
    e.seed_accounts(&serde_json::from_value(seed).unwrap())
        .unwrap();
    e
}

fn act<'a>(user: &'a str, action: &'a Value) -> UserAction<'a> {
    UserAction {
        action_type: action["type"].as_str().unwrap(),
        action,
        nonce: 1,
        user: Some(user),
        vault_address: None,
        expires_after: None,
        signature: None,
    }
}

fn at(e: &mut HlExecEngine, ms: u64, a: UserAction<'_>) -> Option<Value> {
    match e.execute_block(ms * 1_000_000, &[a]).results.remove(0) {
        ActionResult::Response(v) => Some(v),
        ActionResult::Unsupported => None,
    }
}

fn ask(e: &mut HlExecEngine, user: u8, action: &Value) -> Option<Value> {
    at(e, T, act(&u(user), action))
}

/// Runs one action that native answered with `native`, then corrects.
fn corrected(e: &mut HlExecEngine, user: u8, action: &Value, native: &Value) -> Option<Value> {
    let sig =
        json!({"r":format!("0x{}", "1".repeat(64)),"s":format!("0x{}", "2".repeat(64)),"v":27});
    let (hash, addr) = (format!("0x{}", "b4".repeat(32)), u(7));
    let line = json!({"abci_block":{"time":"2025-09-08T00:00:01.000000000","round":2,"parent_round":1,
        "proposer":addr,"hardfork":{"version":57,"round":1},
        "signed_action_bundles":[[hash,{"signed_actions":[{"signature":sig,"action":action,"nonce":1}],
            "broadcaster":addr,"broadcaster_nonce":1}]]},
        "resps":{"Full":[[hash, [{"user":u(user),"res":native}]]]}});
    let b = decode_block(&line.to_string()).unwrap();
    let ms = b.time_ns / 1_000_000;
    let b = ReplayBlock::new(11, b, Some((ms, Vec::<BookDiff>::new()))).unwrap();
    let out = e.execute_block(b.block().time_ns, &b.user_actions());
    e.resync_block(&b, &out);
    e.learn_fills(&[]);
    e.learn_block(&b, Some(&[]), true);
    match &out.results[0] {
        ActionResult::Response(v) => Some(v.clone()),
        ActionResult::Unsupported => None,
    }
}

#[allow(clippy::unnecessary_wraps)]
fn ok() -> Option<Value> {
    Some(json!({"status":"ok","response":{"type":"default"}}))
}

#[allow(clippy::unnecessary_wraps)]
fn set_global() -> Option<Value> {
    Some(json!({"status":"ok","response":{"type":"setGlobal","data":[]}}))
}

#[allow(clippy::unnecessary_wraps)]
fn err(text: &str) -> Option<Value> {
    Some(json!({"status":"err","response":text}))
}

fn lev(asset: u32, cross: bool, leverage: u64) -> Value {
    json!({"type":"updateLeverage","asset":asset,"isCross":cross,"leverage":leverage})
}

#[test]
#[allow(clippy::too_many_lines)]
fn leverage_answers() {
    // User 1 holds a position, user 2 an order, user 3 nothing.
    for (name, set, user, action, want) in [
        ("unset is cross 20", json!([]), 1, lev(0, true, 20), ok()),
        (
            "unset cannot switch",
            json!([]),
            1,
            lev(0, false, 20),
            err(SWITCH),
        ),
        ("unset can switch", json!([]), 3, lev(0, false, 3), ok()),
        (
            "same",
            json!([[u(1), "BTC", false, 7]]),
            1,
            lev(0, false, 7),
            ok(),
        ),
        (
            "switch",
            json!([[u(1), "BTC", false, 7]]),
            1,
            lev(0, true, 7),
            err(SWITCH),
        ),
        (
            "raise",
            json!([[u(1), "BTC", true, 7]]),
            1,
            lev(0, true, 20),
            ok(),
        ),
        (
            "raise past the last tier",
            json!([[u(1), "BTC", true, 7]]),
            1,
            lev(0, true, 21),
            None,
        ),
        (
            "the same without a position",
            json!([[u(3), "BTC", true, 7]]),
            3,
            lev(0, true, 21),
            ok(),
        ),
        (
            "lower cross needs margin",
            json!([[u(3), "BTC", true, 7]]),
            3,
            lev(0, true, 6),
            None,
        ),
        (
            "lower isolated",
            json!([[u(3), "BTC", false, 7]]),
            3,
            lev(0, false, 6),
            ok(),
        ),
        (
            "lower with a position",
            json!([[u(1), "BTC", false, 7]]),
            1,
            lev(0, false, 6),
            None,
        ),
        (
            "lower with an order",
            json!([[u(2), "BTC", false, 7]]),
            2,
            lev(0, false, 6),
            None,
        ),
        ("switch with an order", json!([]), 2, lev(0, false, 6), None),
        (
            "to a lower cross",
            json!([[u(3), "BTC", false, 7]]),
            3,
            lev(0, true, 6),
            None,
        ),
        (
            "to a higher cross",
            json!([[u(3), "BTC", false, 7]]),
            3,
            lev(0, true, 8),
            ok(),
        ),
        ("no cross", json!([]), 3, lev(1, true, 5), err(NO_CROSS)),
        ("no cross, too high", json!([]), 3, lev(1, true, 26), None),
        ("isolated only", json!([]), 3, lev(1, false, 5), ok()),
        ("too high", json!([]), 3, lev(0, true, 41), err(TOO_HIGH)),
        (
            "too high with a position",
            json!([]),
            1,
            lev(0, true, 41),
            None,
        ),
        ("zero", json!([]), 3, lev(0, true, 0), None),
        ("no such asset", json!([]), 3, lev(9, true, 5), None),
        (
            "a user we know nothing of",
            json!([]),
            4,
            lev(0, true, 20),
            None,
        ),
    ] {
        let mut e = engine(&json!({"leverage":set}));
        assert_eq!(ask(&mut e, user, &action), want, "{name}");
    }
}

/// User 1 is long 5 lots at a mark of 1,000, with an equity of 1,000.
#[test]
fn lower_cross_leverage_needs_free_margin() {
    let start = || {
        engine(
            &json!({"margin":{"dexes":[0,0],"assets":[["BTC",1000,1000,20,false]],
            "users":[[u(1),"i"]],"cash":[[u(1),0,-4000]],
            "positions":[[u(1),"BTC",5,20,false,0]],"tracker":[],"tracked":[],"spot":[]}}),
        )
    };
    assert_eq!(ask(&mut start(), 1, &lev(0, true, 5)), ok());
    let mut e = start();
    let no = err("Cross position does not have sufficient margin available to decrease leverage. To decrease leverage, deposit more collateral.");
    assert_eq!(ask(&mut e, 1, &lev(0, true, 4)), no);
    // The refusal left it at 20.
    assert_eq!(ask(&mut e, 1, &lev(0, true, 20)), ok());
    // Lending takes spot funds, which are no part of a standard account's
    // margin; a withdrawal takes perp funds and is not modelled.
    let lend = json!({"type":"borrowLend","operation":"supply","token":0,"amount":"9.5"});
    let leave = json!({"type":"withdraw3","destination":u(1),"amount":"1","time":1});
    for (action, want) in [(lend, no), (leave, None)] {
        let mut e = start();
        corrected(&mut e, 1, &action, &ok().unwrap());
        assert_eq!(ask(&mut e, 1, &lev(0, true, 4)), want, "{action}");
    }
}

#[test]
fn portfolio_margin_accounts_have_no_leverage_answer() {
    let mut e = engine(&json!({"modes":[[u(3), "p"]]}));
    assert_eq!(ask(&mut e, 3, &lev(0, true, 20)), None);
}

#[test]
fn an_accepted_leverage_is_kept() {
    let mut e = engine(&json!({}));
    assert_eq!(ask(&mut e, 3, &lev(0, true, 30)), ok());
    assert_eq!(ask(&mut e, 3, &lev(0, true, 29)), None);
    assert_eq!(ask(&mut e, 3, &lev(0, true, 30)), ok());
    // A refusal changes nothing.
    assert_eq!(ask(&mut e, 3, &lev(0, true, 41)), err(TOO_HIGH));
    assert_eq!(ask(&mut e, 3, &lev(0, true, 30)), ok());
}

#[test]
fn a_correction_takes_the_leverage_native_accepted() {
    let mut e = engine(&json!({}));
    let native = ok().unwrap();
    assert_eq!(corrected(&mut e, 3, &lev(0, true, 5), &native), None);
    assert_eq!(ask(&mut e, 3, &lev(0, true, 5)), ok());
    assert_eq!(ask(&mut e, 3, &lev(0, true, 4)), None);
    // Native refused what we took: the old one stands.
    let no = err("something else").unwrap();
    assert_eq!(corrected(&mut e, 3, &lev(0, true, 9), &no), ok());
    assert_eq!(ask(&mut e, 3, &lev(0, true, 6)), ok());
    // And one it refused that we did not answer changes nothing.
    assert_eq!(corrected(&mut e, 3, &lev(0, true, 3), &no), None);
    assert_eq!(ask(&mut e, 3, &lev(0, true, 6)), ok());
}

/// The action of a `multiSig` changes the account it is for.
#[test]
fn a_correction_reads_the_action_inside_a_multisig() {
    let mut e = engine(&json!({}));
    let inner = json!({"type":"multiSig","signatureChainId":"0x1","signatures":[],
        "payload":{"multiSigUser":u(3),"outerSigner":u(9),"action":lev(0, true, 5)}});
    assert_eq!(corrected(&mut e, 3, &inner, &ok().unwrap()), None);
    assert_eq!(ask(&mut e, 3, &lev(0, true, 6)), ok());
}

/// The position at the action's place is not known when the account trades the
/// asset in the same block.
#[test]
fn a_position_that_moves_in_the_block_gives_no_answer() {
    let mut e = engine(&json!({}));
    let sell = json!({"type":"order","grouping":"na","orders":[
        {"a":0,"b":false,"p":"100","s":"0.5","r":false,"t":{"limit":{"tif":"Ioc"}}}]});
    let (one, set) = (u(1), lev(0, false, 20));
    let out = e.execute_block(T * 1_000_000, &[act(&one, &set), act(&one, &sell)]);
    assert_eq!(out.results[0], ActionResult::Unsupported);
    assert_eq!(e.last_fills().len(), 1);
}

#[test]
fn isolated_margin_of_an_empty_position() {
    let mut e = engine(&json!({"leverage":[[u(3), "BTC", false, 5], [u(1), "BTC", false, 5]]}));
    let a =
        |asset| json!({"type":"updateIsolatedMargin","asset":asset,"isBuy":true,"ntli":1_000_000});
    let empty = err("Cannot update margin for empty position.");
    assert_eq!(ask(&mut e, 3, &a(0)), empty);
    assert_eq!(ask(&mut e, 1, &a(0)), None, "needs margin");
    assert_eq!(ask(&mut e, 3, &a(110_000)), None, "cross was not recorded");
}

#[test]
fn referrers() {
    let mut e =
        engine(&json!({"referred":[u(1)],"referral_closed":[u(2)],"referral_codes":["GOODCODE"]}));
    let set = |code: &str| json!({"type":"setReferrer","code":code});
    let already = err("Referrer already set");
    assert_eq!(ask(&mut e, 1, &set("GOODCODE")), already);
    assert_eq!(ask(&mut e, 2, &set("GOODCODE")), ok());
    assert_eq!(ask(&mut e, 2, &set("GOODCODE")), ok());
    assert_eq!(ask(&mut e, 2, &set("NOSUCHCODE")), None);
    assert_eq!(ask(&mut e, 3, &set("GOODCODE")), None);
    // Native's refusal says that user 3 has one from now on.
    corrected(&mut e, 3, &set("GOODCODE"), &already.clone().unwrap());
    assert_eq!(ask(&mut e, 3, &set("GOODCODE")), already);
}

#[test]
fn account_modes() {
    let mut e = engine(&json!({"modes":[[u(1), "u"], [u(2), "i"], [u(4), "p"]]}));
    let own = |n, to: &str| {
        json!({"type":"userSetAbstraction","signatureChainId":"0x1","hyperliquidChain":"Mainnet",
        "user":u(n),"abstraction":to,"nonce":1})
    };
    let agent = |to: &str| json!({"type":"agentSetAbstraction","abstraction":to});
    let no = err("Abstraction transition not allowed");
    assert_eq!(ask(&mut e, 1, &own(1, "u")), ok());
    assert_eq!(ask(&mut e, 1, &own(2, "u")), None, "for another account");
    assert_eq!(ask(&mut e, 1, &own(1, "i")), None);
    assert_eq!(ask(&mut e, 2, &own(2, "u")), None);
    assert_eq!(ask(&mut e, 1, &agent("u")), no);
    assert_eq!(ask(&mut e, 2, &agent("u")), no);
    assert_eq!(ask(&mut e, 4, &agent("u")), None);
    assert_eq!(ask(&mut e, 3, &agent("u")), None);
    corrected(&mut e, 2, &own(2, "u"), &ok().unwrap());
    assert_eq!(ask(&mut e, 2, &own(2, "u")), ok());
}

/// Bridge signers 1 to 4; validators 11 to 14 vote (signers 21 to 24), 15 and
/// 16 (signers 25, 26) are outside the voting set.
fn voters() -> Value {
    let v = |n: u8, votes| json!({"validator":u(n),"signer":u(n + 10),"votes":votes});
    json!({"bridge_signers":[u(1), u(2), u(3), u(4)],
        "validators":[v(11, true), v(12, true), v(13, true), v(14, true), v(15, false), v(16, false)]})
}

fn vote(height: u64, digest: &str) -> Value {
    json!({"type":"voteAbciDigest","height":height,"abciDigest":digest,"signature":{"r":"0x1","s":"0x2","v":27}})
}

#[allow(clippy::unnecessary_wraps)]
fn voted(quorum: bool) -> Option<Value> {
    Some(json!({"status":"ok","response":{"type":"validatorVote","data":quorum}}))
}

#[test]
fn a_vote_says_whether_it_made_the_quorum() {
    let mut e = engine(&voters());
    // More than half of the validators and more than two thirds of the signers.
    for (user, quorum) in [
        (21, false),
        (22, false),
        (23, false),
        (1, false),
        (2, false),
        (3, true),
        (4, false),
        (24, false),
    ] {
        assert_eq!(ask(&mut e, user, &vote(20, "0xa")), voted(quorum), "{user}");
    }
    // The other way round; half of the validators is not enough.
    for (user, quorum) in [
        (1, false),
        (2, false),
        (3, false),
        (21, false),
        (22, false),
        (23, true),
    ] {
        assert_eq!(ask(&mut e, user, &vote(30, "0xa")), voted(quorum), "{user}");
    }
    let hash = json!({"type":"voteL1Hash","height":30,"l1Hash":"0xa","signature":{"r":"0x1","s":"0x2","v":27}});
    assert_eq!(ask(&mut e, 1, &hash), voted(false), "counted by itself");
}

#[test]
fn votes_never_recorded_have_no_answer() {
    let mut e = engine(&voters());
    assert_eq!(ask(&mut e, 1, &vote(20, "0xa")), voted(false));
    assert_eq!(ask(&mut e, 1, &vote(20, "0xa")), None, "twice");
    assert_eq!(ask(&mut e, 2, &vote(20, "0xb")), None, "another digest");
    assert_eq!(
        ask(&mut e, 1, &vote(9, "0xa")),
        None,
        "votes before the seed"
    );
    assert_eq!(ask(&mut e, 9, &vote(20, "0xa")), None, "no validator");
    assert_eq!(ask(&mut e, 11, &vote(20, "0xa")), None, "not the signer");
}

/// Which validators outside the voting set native takes is not in its state:
/// each got the same answer every time, so the last one says it.
#[test]
fn a_validator_outside_the_set_is_answered_as_the_time_before() {
    let mut e = engine(&voters());
    let unknown = err("Unknown validator");
    assert_eq!(
        corrected(&mut e, 25, &vote(20, "0xa"), &unknown.clone().unwrap()),
        None
    );
    assert_eq!(
        corrected(&mut e, 26, &vote(20, "0xa"), &voted(false).unwrap()),
        None
    );
    assert_eq!(ask(&mut e, 25, &vote(30, "0xa")), unknown);
    assert_eq!(ask(&mut e, 26, &vote(30, "0xa")), voted(false));
}

#[test]
fn a_correction_counts_the_votes_native_took() {
    let mut e = engine(&voters());
    for user in [1, 2, 21, 22, 23] {
        assert_eq!(ask(&mut e, user, &vote(20, "0xa")), voted(false));
    }
    let no = err("something else").unwrap();
    assert_eq!(corrected(&mut e, 3, &vote(20, "0xa"), &no), voted(true));
    assert_eq!(ask(&mut e, 4, &vote(20, "0xa")), voted(true));
}

#[test]
fn deposit_votes_and_status() {
    let mut e = engine(&voters());
    let id = json!({"b":1,"t":1,"e":"Deposit","i":0,"h":"0x1"});
    let l1 =
        json!({"type":"l1ValidatorVoteBridgeDeposit","action":{"user":u(9),"usd":1,"ethId":id}});
    let bridge = json!({"type":"VoteEthDepositAction","user":u(9),"usd":1,"ethId":id});
    let status = json!({"type":"validatorL1Status","v":"0x1"});
    assert_eq!(ask(&mut e, 11, &l1), ok());
    assert_eq!(ask(&mut e, 11, &l1), None, "twice");
    assert_eq!(ask(&mut e, 22, &l1), ok(), "a signer");
    assert_eq!(ask(&mut e, 15, &l1), None, "outside the set");
    assert_eq!(ask(&mut e, 1, &l1), None);
    assert_eq!(ask(&mut e, 1, &bridge), ok());
    assert_eq!(ask(&mut e, 1, &bridge), None, "twice");
    assert_eq!(ask(&mut e, 11, &bridge), None);
    assert_eq!(ask(&mut e, 11, &status), ok());
    assert_eq!(ask(&mut e, 9, &status), None);
}

fn global() -> Value {
    json!({"type":"SetGlobalAction","pxs":[["47817","47786"],[null,null]],
        "externalPerpPxs":[["0G","0.078085"]],"usdtUsdcPx":"0.9994503023337165","nativePx":"61.31"})
}

fn reference() -> Value {
    json!({"type":"validatorL1UpdateReferenceOracle","oraclePxs":[["0G","0.0783"]],
        "externalPerpPxs":[["0G","0.07805"]],"scalarUpdates":{"usdtUsdcPx":"0.9994","nativePx":"61.3"}})
}

#[test]
fn prices_of_validators() {
    let mut e = engine(&voters());
    assert_eq!(ask(&mut e, 1, &global()), set_global());
    assert_eq!(ask(&mut e, 11, &global()), None);
    assert_eq!(ask(&mut e, 11, &reference()), set_global());
    assert_eq!(ask(&mut e, 21, &reference()), set_global());
    assert_eq!(ask(&mut e, 15, &reference()), None);
    assert_eq!(ask(&mut e, 1, &reference()), None);
    for (user, base, key, bad) in [
        (1, global(), "pxs", json!([])),
        (1, global(), "pxs", json!([["47817"]])),
        (1, global(), "externalPerpPxs", json!([["0G"]])),
        (1, global(), "nativePx", Value::Null),
        (1, global(), "extra", json!(1)),
        (11, reference(), "oraclePxs", json!([["0G", "a"]])),
        (11, reference(), "scalarUpdates", json!({"nativePx":"1"})),
        (11, reference(), "extra", json!(1)),
    ] {
        let mut v = base;
        v[key] = bad;
        assert_eq!(ask(&mut e, user, &v), None, "{v}");
    }
}

fn dex(user: u8) -> Value {
    json!({"oracle_dexes":[{"dex":"xyz","updaters":[u(user)],"last_ms":T - 10_000}],
        "multisigs":[[u(5), [u(6), u(7), u(8)], 2]]})
}

fn oracle(a: &str, b: &str) -> Value {
    let l = |p: &str| json!([["xyz:AA", p]]);
    json!({"type":"perpDeploy","setOracle":{"dex":"xyz","oraclePxs":l(a),"markPxs":[l(a), l(b)],"externalPerpPxs":l(a)}})
}

/// The mark is the middle one of the two prices sent and our own book's
/// (99.9 to 100.1); native clamps a move of 1% and says so in its answer.
#[test]
fn prices_of_a_builder_dex() {
    let mut e = engine(&dex(1));
    let who = u(1);
    let mut send = |ms, a: &Value| at(&mut e, ms, act(&who, a));
    assert_eq!(
        send(T, &oracle("100", "100")),
        None,
        "the mark before is not known"
    );
    assert_eq!(send(T + 3_000, &oracle("100.5", "100.5")), set_global());
    assert_eq!(send(T + 5_499, &oracle("100.5", "100.5")), None, "too soon");
    assert_eq!(
        send(T + 9_000, &oracle("101.6", "101.6")),
        None,
        "moved by over 1%"
    );
    assert_eq!(send(T + 12_000, &oracle("101.6", "101.6")), set_global());
    // Far apart, but the book is in the middle before and after.
    assert_eq!(send(T + 15_000, &oracle("100", "100")), None);
    assert_eq!(send(T + 18_000, &oracle("95", "105")), set_global());
    assert_eq!(send(T + 21_000, &oracle("90", "110")), set_global());
}

#[test]
fn a_builder_dex_takes_prices_of_its_updater_only() {
    let mut e = engine(&dex(1));
    let (a, o) = ((u(1), u(2)), oracle("100", "100"));
    at(&mut e, T, act(&a.0, &o));
    assert_eq!(at(&mut e, T + 3_000, act(&a.1, &o)), None);
    let mut other = o.clone();
    other["setOracle"]["dex"] = json!("abc");
    assert_eq!(at(&mut e, T + 9_000, act(&a.0, &other)), None);
    let fee = json!({"type":"perpDeploy","setFundingInterestRates":[["xyz:AA", "0.1"]]});
    assert_eq!(at(&mut e, T + 9_000, act(&a.0, &fee)), None);
}

#[test]
fn a_clamped_price_leaves_the_mark_unknown() {
    let mut e = engine(&dex(1));
    let o = oracle("100", "100");
    let clamped =
        json!({"status":"ok","response":{"type":"setGlobal","data":["Price moved too far"]}});
    corrected(&mut e, 1, &o, &clamped);
    assert_eq!(at(&mut e, T + 3_000, act(&u(1), &o)), None);
    assert_eq!(at(&mut e, T + 6_000, act(&u(1), &o)), set_global());
}

#[test]
fn prices_sent_by_a_multisig() {
    let mut e = engine(&dex(5));
    let multi = |outer: u8, n: usize| {
        json!({"type":"multiSig","signatureChainId":"0x1",
        "signatures":vec![json!({"r":"0x1","s":"0x2","v":27}); n],
        "payload":{"multiSigUser":u(5),"outerSigner":u(outer),"action":oracle("100", "100")}})
    };
    let who = u(5);
    let mut send = |ms, a: &Value| at(&mut e, ms, act(&who, a));
    assert_eq!(send(T, &multi(6, 2)), None);
    assert_eq!(send(T + 3_000, &multi(6, 2)), set_global());
    assert_eq!(send(T + 6_000, &multi(6, 1)), None, "too few signatures");
    assert_eq!(
        send(T + 9_000, &multi(9, 2)),
        None,
        "not one of the signers"
    );
}

#[test]
fn netting_of_child_vaults() {
    let mut e = engine(&json!({}));
    let a =
        json!({"type":"NetChildVaultPositionsAction","childVaultAddresses":[u(1)],"assets":[0]});
    let who = u(9);
    let mut x = act(&who, &a);
    assert_eq!(at(&mut e, T, x), None, "recorded with a vault only");
    x.vault_address = Some(&who);
    assert_eq!(at(&mut e, T, x), ok());
    // The child's positions may have changed.
    assert_eq!(ask(&mut e, 1, &lev(0, false, 20)), None);
}

#[test]
fn an_expired_action_changes_nothing() {
    let mut e = engine(&json!({}));
    let (who, a) = (u(3), lev(0, true, 30));
    let mut x = act(&who, &a);
    x.expires_after = Some(T - 1);
    assert_eq!(at(&mut e, T, x), err("Action already expired"));
    assert_eq!(ask(&mut e, 3, &lev(0, true, 20)), ok());
}

#[test]
fn a_seed_that_does_not_fit_is_an_error() {
    for (key, bad) in [
        ("leverage", json!([["0x1", "BTC", true, 5]])),
        ("leverage", json!([[u(1), "NOPE", true, 5]])),
        ("bridge_signers", json!(["x"])),
    ] {
        let mut e = engine(&json!({}));
        let mut s = json!({"height":10,"system":{}});
        s["system"][key] = bad;
        let seed = serde_json::from_value(s).unwrap();
        assert!(e.seed_accounts(&seed).is_err(), "{key}");
    }
}

/// One second into round 9,762,720 the price has fallen by 1/180 of the way
/// from 10.1 to 0.1 HYPE.
#[test]
fn gossip_bids_meet_a_falling_price() {
    const PRICE: u64 = 1_004_444_444;
    let bid = |slot: u64, max: u64| json!({"type":"gossipPriorityBid","slotId":slot,"ip":"192.0.2.1","maxGas":max});
    let low = || err("Gas fee is greater than the maximum fee set by user");
    let late = || err("Gas auction completed. Try again later.");
    let auction = json!({"round":9_762_720,"round_ms":180_000,"start":1_010_000_000,
        "end":null,"min":10_000_000,"ratio":10});
    let mut e = engine(&json!({"gossip": [auction, auction]}));
    let won = ok().unwrap();
    assert_eq!(ask(&mut e, 3, &bid(0, PRICE - 1)), low());
    // Who can pay is not known, nor a slot the state does not have.
    assert_eq!(ask(&mut e, 3, &bid(0, PRICE)), None);
    assert_eq!(ask(&mut e, 3, &bid(2, 1)), None);
    // Half a millisecond before counts as the whole one.
    let (who, high) = (u(3), bid(0, PRICE + 1));
    let near = [act(&who, &high)];
    let early = e.execute_block(T * 1_000_000 - 500_000, &near);
    assert_eq!(early.results, [ActionResult::Unsupported]);
    let earlier = e.execute_block(T * 1_000_000 - 500_001, &near);
    assert_eq!(earlier.results, [ActionResult::Response(low().unwrap())]);
    // Won at the price, not at the bid.
    assert_eq!(corrected(&mut e, 3, &bid(0, PRICE + 9), &won), None);
    assert_eq!(ask(&mut e, 3, &bid(0, u64::MAX)), late());
    assert_eq!(ask(&mut e, 3, &bid(1, 1)), low());
    // The next round starts at ten times that.
    let next = T + 179_000;
    let start = PRICE * 10;
    for (max, want) in [(start - 1, low()), (start, None)] {
        assert_eq!(at(&mut e, next, act(&u(3), &bid(0, max))), want);
    }
    // Nobody won: what the one after starts at was not recorded.
    assert_eq!(at(&mut e, next + 180_000, act(&u(3), &bid(0, 1))), None);
    assert_eq!(at(&mut e, next, act(&u(3), &bid(1, 1))), None);
}
