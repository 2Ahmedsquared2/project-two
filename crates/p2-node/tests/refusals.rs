//! Order refusals in native's words. The legs (asset, decimals, price, size,
//! side) and the texts are from mainnet blocks 1256340000..=1256349999, found
//! with `scripts/refusal_scan.py`; the users are made up.
#![allow(clippy::unwrap_used)]

use hl_node_convert::node::{BookDiff, NodeSide};
use hl_node_convert::snapshot::{CoinBook, L4Snapshot, SnapshotOrder};
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use serde_json::{json, Value};

const B: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const A: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// (asset, szDecimals): perps, spot pairs, builder perps.
const ASSETS: [(u32, u32); 12] = [
    (0, 5),
    (1, 4),
    (5, 2),
    (8, 1),
    (10_142, 5),
    (10_151, 4),
    (10_206, 1),
    (10_286, 2),
    (10_308, 2),
    (110_007, 3),
    (110_116, 1),
    (200_014, 3),
];

fn grids() -> Vec<AssetGrid> {
    ASSETS
        .iter()
        .map(|&(asset, sz_decimals)| {
            let spot = (10_000..100_000).contains(&asset);
            serde_json::from_value(json!({
                "asset": asset, "coin": format!("C{asset}"), "szDecimals": sz_decimals,
                "pxDecimals": if spot { 8 } else { 6 } - sz_decimals, "usdcQuote": spot && asset != 10_308,
            }))
            .unwrap()
        })
        .collect()
}

fn engine() -> HlExecEngine {
    HlExecEngine::try_new(&grids()).unwrap()
}

fn run(e: &mut HlExecEngine, user: Option<&str>, action: &Value) -> (ActionResult, Vec<BookDiff>) {
    let ty = action["type"].as_str().unwrap().to_owned();
    let ua = UserAction {
        action_type: &ty,
        action,
        nonce: 1,
        user,
        vault_address: None,
        expires_after: None,
        signature: None,
    };
    let mut out = e.execute_block(1_000_000_000, &[ua]);
    (out.results.remove(0), out.book_diffs)
}

fn leg(a: u32, buy: bool, px: &str, sz: &str, tif: &str) -> Value {
    json!({"a":a,"b":buy,"p":px,"s":sz,"r":false,"t":{"limit":{"tif":tif}}})
}

fn order(legs: &[Value]) -> Value {
    json!({"type":"order","orders":legs,"grouping":"na"})
}

fn batch(oid: u64, leg: &Value) -> Value {
    json!({"type":"batchModify","modifies":[{"oid":oid,"order":leg}]})
}

fn statuses(s: &Value) -> ActionResult {
    ActionResult::Response(json!({"status":"ok","response":{"type":"order","data":{"statuses":s}}}))
}

/// One order leg on an empty book is refused with `text` and changes nothing.
fn refused(a: u32, buy: bool, px: &str, sz: &str, tif: &str, text: &str) {
    let mut e = engine();
    let (r, d) = run(&mut e, Some(A), &order(&[leg(a, buy, px, sz, tif)]));
    assert_eq!(r, statuses(&json!([{ "error": text }])), "{a} {px} {sz}");
    assert_eq!(d, [], "{a} {px} {sz}");
}

#[test]
fn recorded_tick_lot_and_zero_size_refusals() {
    let bad_px = "Order has invalid price.";
    let bad_sz = "Order has invalid size.";
    let zero = "Order has zero size.";
    // Price checks come first, whatever the size.
    refused(8, false, "0.046675", "1936.7", "Alo", bad_px);
    refused(0, true, "46820.97", "0.001047", "Alo", bad_px);
    refused(110_007, false, "0", "0", "Alo", bad_px);
    // Then the size's decimals, also when the price has too many figures.
    refused(10_151, false, "1461.4", "0.01459", "Alo", bad_sz);
    refused(0, true, "46839.1", "0.001046", "Alo", bad_sz);
    // Then significant figures.
    for (a, buy, px, sz) in [
        (0, false, "47845.1", "0.51522"),
        (10_206, false, "0.100453", "1986.2"),
        (110_007, false, "100.085", "135.885"),
    ] {
        let text = format!("Price must be divisible by tick size. asset={a}");
        refused(a, buy, px, sz, "Gtc", &text);
    }
    // Then size 0.
    refused(5, false, "57.57", "0", "Alo", zero);
    refused(10_308, false, "2645.8", "0", "Ioc", zero);
}

#[test]
fn a_whole_price_may_have_any_number_of_figures() {
    let mut e = engine();
    let o = order(&[leg(0, true, "123457", "0.001", "Gtc")]);
    let want = statuses(&json!([{"resting":{"oid":0}}]));
    assert_eq!(run(&mut e, Some(A), &o).0, want);
}

/// Prices and sizes made up; the rule is of blocks 1232430001..=1232440000.
#[test]
fn a_price_twenty_times_off_refuses_the_order_and_takes_no_oid() {
    let book = |e: &mut HlExecEngine| {
        let two = order(&[
            leg(0, true, "40000", "0.01", "Gtc"),
            leg(0, false, "40010", "0.01", "Gtc"),
        ]);
        run(e, Some(B), &two);
    };
    let text = "Order price cannot be more than 95% away from the reference price";
    let trigger = json!({"a":0,"b":true,"p":"950000","s":"0.01","r":true,
        "t":{"trigger":{"isMarket":true,"triggerPx":"890000","tpsl":"sl"}}});
    for (far, rests) in [
        (leg(0, true, "900", "0.001", "Ioc"), false),
        (leg(0, false, "950000", "0.01", "Alo"), false),
        (trigger, false),
        (leg(0, true, "2300", "0.01", "Gtc"), true),
        (leg(0, false, "650000", "0.01", "Gtc"), true),
    ] {
        let mut e = engine();
        book(&mut e);
        let good = leg(0, true, "39000", "0.01", "Gtc");
        // One answer for all the legs, in 60 of 60 orders with more than one.
        let both = order(&[good.clone(), far.clone(), good.clone()]);
        let (r, d) = run(&mut e, Some(A), &both);
        let (want, next) = if rests {
            let oids = [2, 3, 4].map(|o| json!({"resting":{"oid":o}}));
            (json!(oids), 5)
        } else {
            (json!([{ "error": text }]), 2)
        };
        assert_eq!(r, statuses(&want), "{far}");
        assert_eq!(d.len(), if rests { 3 } else { 0 });
        let (r, _) = run(&mut e, Some(A), &order(&[good]));
        assert_eq!(r, statuses(&json!([{"resting":{"oid":next}}])));
    }
    // Too close to the edge to tell, and never recorded on a modify.
    let mut e = engine();
    book(&mut e);
    for (buy, px) in [(true, "2000"), (true, "1000"), (false, "900000")] {
        let near = order(&[leg(0, buy, px, "0.01", "Gtc")]);
        assert_eq!(run(&mut e, Some(A), &near).0, ActionResult::Unsupported);
    }
    let far = batch(0, &leg(0, true, "900", "0.01", "Gtc"));
    assert_eq!(run(&mut e, Some(B), &far).0, ActionResult::Unsupported);
    // Without a book there is no price to be far from.
    let o = order(&[leg(1, true, "1", "20", "Gtc")]);
    let want = statuses(&json!([{"resting":{"oid":0}}]));
    assert_eq!(run(&mut engine(), Some(A), &o).0, want);
}

/// Every refusal is per leg, and a leg refused by these checks takes no oid.
#[test]
fn a_refused_leg_leaves_its_neighbours_alone() {
    let mut e = engine();
    let good = leg(0, true, "47845", "0.001", "Gtc");
    let o = order(&[good.clone(), leg(0, true, "47845.1", "0.001", "Gtc"), good]);
    let (r, d) = run(&mut e, Some(A), &o);
    let text = "Price must be divisible by tick size. asset=0";
    let want = json!([{"resting":{"oid":0}}, {"error":text}, {"resting":{"oid":1}}]);
    assert_eq!(r, statuses(&want));
    assert_eq!(d.len(), 2);
}

/// No text was recorded for these, so none is given.
#[test]
fn cases_with_no_recorded_answer_stay_unsupported() {
    let mut e = engine();
    // Size 0 with too many figures in the price; text that is no number.
    for (px, sz) in [
        ("47845.1", "0"),
        ("1e3", "1"),
        ("-1", "1"),
        ("47845", "x"),
        ("47845.123", "x"),
    ] {
        let o = order(&[leg(0, true, px, sz, "Gtc")]);
        assert_eq!(
            run(&mut e, Some(A), &o).0,
            ActionResult::Unsupported,
            "{px} {sz}"
        );
    }
    // Tick and lot faults, and a price of 0, on a modify; size 0 on a single one.
    let one = run(
        &mut e,
        Some(A),
        &order(&[leg(0, true, "47845", "0.001", "Gtc")]),
    );
    let ActionResult::Response(one) = one.0 else {
        panic!("rests")
    };
    let oid = one
        .pointer("/response/data/statuses/0/resting/oid")
        .unwrap();
    let oid = oid.as_u64().unwrap();
    for (px, sz) in [
        ("47845.1", "0.001"),
        ("47845.12", "0.001"),
        ("47845", "0.0000001"),
        ("0", "0.001"),
    ] {
        let m = batch(oid, &leg(0, true, px, sz, "Alo"));
        assert_eq!(
            run(&mut e, Some(A), &m).0,
            ActionResult::Unsupported,
            "{px} {sz}"
        );
    }
    let m = json!({"type":"modify","oid":oid,"order":leg(0, true, "47845", "0", "Alo")});
    assert_eq!(run(&mut e, Some(A), &m).0, ActionResult::Unsupported);
    // Recorded on `batchModify`: the text has no prefix, the old order stays.
    let (r, d) = run(
        &mut e,
        Some(A),
        &batch(oid, &leg(0, true, "47845", "0", "Alo")),
    );
    assert_eq!(r, statuses(&json!([{"error":"Order has zero size."}])));
    assert_eq!(d, []);
    let cancel = json!({"type":"cancel","cancels":[{"a":0,"o":oid}]});
    assert_eq!(run(&mut e, Some(A), &cancel).1.len(), 1);
}

/// Recorded on `batchModify` as (new side, old side): the old order stays.
#[test]
fn a_modify_to_the_other_side_is_refused() {
    let mut e = engine();
    let rest = order(&[leg(0, true, "47845", "0.001", "Alo")]);
    let oid = run(&mut e, Some(A), &rest).1[0].oid;
    let sell = batch(oid, &leg(0, false, "47900", "0.001", "Alo"));
    let (r, d) = run(&mut e, Some(A), &sell);
    let text = "Attempted to modify to invalid new order";
    assert_eq!(r, statuses(&json!([{ "error": text }])));
    assert_eq!(d, []);
    let cancel = json!({"type":"cancel","cancels":[{"a":0,"o":oid}]});
    assert_eq!(run(&mut e, Some(A), &cancel).1.len(), 1);
}

const PREFIX: &str = "Error placing new order during modify: ";

/// `Order must have minimum value of $10.`, limit price times size.
#[test]
fn recorded_minimum_value_refusals_of_resting_orders() {
    for (a, buy, px, sz, tif) in [
        (0, true, "47786", "0.00005", "Alo"),
        (1, false, "1485", "0.0053", "Gtc"),
        (110_116, true, "4.31", "2", "Alo"),
    ] {
        let text = format!("Order must have minimum value of $10. asset={a}");
        refused(a, buy, px, sz, tif, &text);
    }
    let text = "Order must have minimum value of 10 USDC. asset=10142";
    refused(10_142, true, "38233", "0.0002", "Alo", text);
}

/// Exactly $10 rests; one lot less does not.
#[test]
fn the_minimum_value_is_ten_dollars_exactly() {
    for (px, sz, rests) in [
        ("50000", "0.0002", true),
        ("50000", "0.00019", false),
        ("49999", "0.0002", false),
    ] {
        let mut e = engine();
        let d = run(&mut e, Some(A), &order(&[leg(0, true, px, sz, "Alo")])).1;
        assert_eq!(d.len(), usize::from(rests), "{px} {sz}");
    }
}

/// Unlike a tick refusal, this one spends an oid.
#[test]
fn a_minimum_value_refusal_takes_its_oid() {
    let mut e = engine();
    let good = leg(0, true, "47786", "0.001", "Gtc");
    let o = order(&[good.clone(), leg(0, true, "47786", "0.00005", "Gtc"), good]);
    let text = "Order must have minimum value of $10. asset=0";
    let want = json!([{"resting":{"oid":0}}, {"error":text}, {"resting":{"oid":2}}]);
    assert_eq!(run(&mut e, Some(A), &o).0, statuses(&want));
}

/// A post-only order that would cross is refused for that, whatever its value.
#[test]
fn crossing_comes_before_the_minimum_value() {
    let mut e = engine();
    run(
        &mut e,
        Some(A),
        &order(&[
            leg(0, false, "50000", "0.01", "Alo"),
            leg(0, true, "49000", "0.01", "Alo"),
        ]),
    );
    let (r, _) = run(
        &mut e,
        Some(A),
        &order(&[leg(0, true, "50000", "0.0001", "Alo")]),
    );
    let text = "Post only order would have immediately matched, bbo was 49000@50000. asset=0";
    assert_eq!(r, statuses(&json!([{ "error": text }])));
}

/// The old order is gone: native cancels it before it checks the new value.
#[test]
fn minimum_value_on_a_modify() {
    for (a, good, px, sz) in [
        (5, "57.57", "57.57", "0.01"),
        (110_116, "4.31", "4.31", "2"),
    ] {
        let mut e = engine();
        run(
            &mut e,
            Some(A),
            &order(&[leg(a, false, good, "100", "Alo")]),
        );
        let (r, d) = run(&mut e, Some(A), &batch(0, &leg(a, false, px, sz, "Alo")));
        let text = format!("{PREFIX}Order must have minimum value of $10.");
        assert_eq!(r, statuses(&json!([{ "error": text }])));
        assert_eq!(d.len(), 1, "the old order leaves");
    }
    // Never recorded: the single `modify`, and any modify on a spot pair.
    let mut e = engine();
    run(
        &mut e,
        Some(A),
        &order(&[
            leg(0, true, "47786", "0.001", "Alo"),
            leg(10_142, true, "38233", "0.001", "Alo"),
        ]),
    );
    let m = json!({"type":"modify","oid":0,"order":leg(0, true, "47786", "0.00005", "Alo")});
    assert_eq!(run(&mut e, Some(A), &m).0, ActionResult::Unsupported);
    let m = batch(1, &leg(10_142, true, "38233", "0.0002", "Alo"));
    assert_eq!(run(&mut e, Some(A), &m).0, ActionResult::Unsupported);
}

/// Native was seen both ways on spot sells, and a pair not quoted in USDC
/// needs a price of its quote.
#[test]
fn undecided_values_on_spot_stay_unsupported_under_their_own_name() {
    for (a, buy, name) in [
        (10_286, false, "minvalue-spot-sell"),
        (10_308, true, "minvalue-spot-quote"),
    ] {
        let mut e = engine();
        let (r, d) = run(
            &mut e,
            Some(A),
            &order(&[leg(a, buy, "0.03001", "258.11", "Gtc")]),
        );
        assert_eq!((r, d.len()), (ActionResult::Unsupported, 0));
        assert_eq!(e.undecided_legs().collect::<Vec<_>>(), [(name, 1)]);
    }
}

/// Token 0 is USDC; the pair's second token is its quote.
#[test]
fn the_usdc_quote_comes_from_spot_meta() {
    let spot = r#"{"universe":[{"name":"X","index":1,"tokens":[1,0]},{"name":"Y","index":2,"tokens":[1,2]}],
        "tokens":[{"index":0,"szDecimals":8},{"index":1,"szDecimals":2},{"index":2,"szDecimals":2}]}"#;
    let perps = r#"{"universe":[{"name":"BTC","szDecimals":5}]}"#;
    let grids = p2_node::grids::build(perps, spot, "[null]", &[]).unwrap();
    let flags: Vec<_> = grids.iter().map(|g| (g.asset, g.usdc_quote)).collect();
    assert_eq!(flags, [(0, false), (10_001, true), (10_002, false)]);
}

/// Native's list of (oracle, reference) prices, by perp asset.
fn prices(pxs: &Value) -> Value {
    json!({"type": "SetGlobalAction", "pxs": pxs})
}

/// What A's leg does against a large order of B at `at`: the size it filled,
/// or the name it was left undecided under.
fn take(e: &mut HlExecEngine, at: &str, taker: &Value) -> Result<String, &'static str> {
    let buy = taker["b"].as_bool().unwrap();
    let asset = u32::try_from(taker["a"].as_u64().unwrap()).unwrap();
    let before: Vec<_> = e.undecided_legs().collect();
    run(e, Some(B), &order(&[leg(asset, !buy, at, "1000", "Alo")]));
    let (r, d) = run(e, Some(A), &order(std::slice::from_ref(taker)));
    match r {
        ActionResult::Response(v) => {
            let filled = v.pointer("/response/data/statuses/0/filled/totalSz");
            Ok(filled.unwrap().as_str().unwrap().to_owned())
        }
        ActionResult::Unsupported => {
            assert_eq!(d, [], "an undecided leg changes nothing");
            let new = e.undecided_legs().find(|x| !before.contains(x));
            Err(new.unwrap().0)
        }
    }
}

const NO_REF: &str = "minvalue-taker-no-ref";
const AT_REF: &str = "minvalue-taker";

/// Builder perps, spot, and main perps before the first price list. Native
/// refused orders of up to 11.97 by limit price here, so 20 is the line.
#[test]
fn taking_without_a_reference_price_is_undecided_under_twenty() {
    for (a, px, sz, want) in [
        (200_014, "153.31", "0.078", Err(NO_REF)),
        (0, "48260", "0.00002", Err(NO_REF)),
        (0, "50000", "0.00039", Err(NO_REF)),
        (0, "50000", "0.0004", Ok("0.0004".to_owned())),
        (10_142, "50000", "0.00039", Err(NO_REF)),
        (10_142, "50000", "0.0004", Ok("0.0004".to_owned())),
    ] {
        for tif in ["Ioc", "Gtc"] {
            let got = take(&mut engine(), px, &leg(a, true, px, sz, tif));
            assert_eq!(got, want, "{a} {px} {sz} {tif}");
        }
    }
}

/// The reference value decides, not the limit: undecided under 10.01.
#[test]
fn taking_at_a_reference_price_is_undecided_under_ten_and_a_cent() {
    let pxs = json!([["1", "50000"], ["1", "1001.0"]]);
    for (a, at, px, sz, want) in [
        (0, "50000", "50000", "0.0002", Err(AT_REF)),
        (0, "50000", "50000", "0.00021", Ok("0.00021".to_owned())),
        // 10.01 to the cent, and one lot less.
        (1, "1001", "1001", "0.01", Ok("0.01".to_owned())),
        (1, "1001", "1001", "0.0099", Err(AT_REF)),
        // Worth 12 by its limit, 10 by the reference.
        (0, "50000", "60000", "0.0002", Err(AT_REF)),
    ] {
        let mut e = engine();
        assert_eq!(
            run(&mut e, Some(A), &prices(&pxs)).0,
            ActionResult::Unsupported
        );
        let got = take(&mut e, at, &leg(a, true, px, sz, "Ioc"));
        assert_eq!(got, want, "{a} {px} {sz}");
    }
}

/// A GTC may rest what it does not fill, so its limit value counts as well.
#[test]
fn a_crossing_gtc_under_ten_by_its_limit_is_undecided() {
    for (tif, want) in [
        ("Gtc", Err("minvalue-taker-limit")),
        ("Ioc", Ok("0.00021".to_owned())),
    ] {
        let mut e = engine();
        run(&mut e, None, &prices(&json!([["1", "50000"]])));
        let got = take(&mut e, "50000", &leg(0, false, "40000", "0.00021", tif));
        assert_eq!(got, want, "{tif}");
    }
}

/// The last non-empty list holds, also across a resync; an asset it leaves out
/// or gives no usable price has none.
#[test]
fn the_last_price_list_is_the_reference() {
    let small = leg(0, true, "50000", "0.0003", "Ioc"); // 15 dollars
    let mut e = engine();
    assert_eq!(take(&mut e, "50000", &small), Err(NO_REF));
    run(&mut e, None, &prices(&json!([["1", "50000"]])));
    for no_change in [json!([]), Value::Null] {
        run(&mut e, None, &prices(&no_change));
    }
    e.resync(1, &[]);
    assert_eq!(take(&mut e, "50000", &small).as_deref(), Ok("0.0003"));
    run(&mut e, None, &prices(&json!([["1", "30000"]])));
    assert_eq!(take(&mut e, "50000", &small), Err(AT_REF));
    for none in [
        json!(["1", null]),
        json!(["1", "0"]),
        json!(["1", "x"]),
        json!("1"),
    ] {
        let mut e = engine();
        run(&mut e, None, &prices(&json!([["1", "50000"]])));
        run(&mut e, None, &prices(&json!([none])));
        assert_eq!(take(&mut e, "50000", &small), Err(NO_REF));
    }
}

const NO_APPROVAL: &str = "builder-approval-unknown";

/// A 500 dollar order of A that pays builder B the fee `f`.
fn builder_order(f: u64) -> Value {
    let mut o = order(&[leg(0, true, "50000", "0.01", "Gtc")]);
    o["builder"] = json!({"b": B, "f": f});
    o
}

/// True when the order ran; false when it was left undecided for its builder.
fn builder_runs(e: &mut HlExecEngine, f: u64) -> bool {
    let count = |e: &HlExecEngine| e.undecided_legs().find(|x| x.0 == NO_APPROVAL);
    let before = count(e).map_or(0, |x| x.1);
    let (r, d) = run(e, Some(A), &builder_order(f));
    let counted = count(e).map_or(0, |x| x.1) - before;
    match r {
        ActionResult::Response(_) => {
            assert_eq!((d.len(), counted), (1, 0));
            true
        }
        ActionResult::Unsupported => {
            assert_eq!((d.len(), counted), (0, 1));
            false
        }
    }
}

/// Native refuses a builder fee the user did not approve. The engine runs the
/// order only when it knows an approval that covers the fee.
#[test]
fn a_builder_fee_needs_a_known_approval() {
    let mut e = engine();
    assert!(!builder_runs(&mut e, 10), "nothing known");
    // Someone else's approval, and A's approval of someone else.
    assert!(e.approve_builder(B, B, 100) && e.approve_builder(A, A, 100));
    assert!(!builder_runs(&mut e, 10));
    assert!(e.approve_builder(A, B, 10));
    assert!(builder_runs(&mut e, 10) && builder_runs(&mut e, 9));
    // Above a seeded fee: native's refusal is not claimed from a seed.
    assert!(!builder_runs(&mut e, 11));
    // The last seed holds.
    assert!(e.approve_builder(A, B, 0));
    assert!(!builder_runs(&mut e, 10));
    // Null is no builder.
    let mut o = builder_order(0);
    o["builder"] = Value::Null;
    assert_eq!(run(&mut e, Some(A), &o).1.len(), 1);
    // Not addresses.
    assert!(!e.approve_builder("0xzz", B, 10) && !e.approve_builder(A, "", 10));
}

/// Addresses match whatever their letter case.
#[test]
fn an_approval_matches_addresses_in_any_case() {
    let mut e = engine();
    let upper = |s: &str| format!("0x{}", s[2..].to_uppercase());
    assert!(e.approve_builder(&upper(A), &upper(B), 10));
    assert!(builder_runs(&mut e, 10));
}

/// Approval actions are not decoded, so one makes what was known stale.
#[test]
fn an_approval_action_makes_the_table_unknown_again() {
    let approve = json!({"type":"approveBuilderFee","builder":B,"maxFeeRate":"0%"});
    let multi = |inner: &Value| json!({"type":"multiSig","payload":{"action":inner}});
    for (user, action, still_known) in [
        (Some(A), approve.clone(), false),
        (Some(B), approve.clone(), true),
        (None, approve.clone(), false),
        (Some(B), multi(&approve), false),
        (Some(B), multi(&json!({"type":"noop"})), true),
        (Some(B), json!({"type":"multiSig"}), false),
    ] {
        let mut e = engine();
        assert!(e.approve_builder(A, B, 10));
        assert_eq!(run(&mut e, user, &action).0, ActionResult::Unsupported);
        assert_eq!(builder_runs(&mut e, 10), still_known, "{user:?} {action}");
    }
    // Also for an order earlier in the same block.
    let mut e = engine();
    assert!(e.approve_builder(A, B, 10));
    let o = builder_order(10);
    let ua = |action_type, action| UserAction {
        action_type,
        action,
        nonce: 1,
        user: Some(A),
        vault_address: None,
        expires_after: None,
        signature: None,
    };
    let block = [ua("order", &o), ua("approveBuilderFee", &approve)];
    let out = e.execute_block(1_000_000_000, &block);
    assert_eq!(
        out.results,
        [ActionResult::Unsupported, ActionResult::Unsupported]
    );
}

/// The master's approval counts, and here the master is not known.
#[test]
fn a_vault_order_with_a_builder_is_undecided() {
    let mut e = engine();
    assert!(e.approve_builder(A, B, 10));
    let o = builder_order(10);
    let ua = UserAction {
        action_type: "order",
        action: &o,
        nonce: 1,
        user: Some(A),
        vault_address: Some(A),
        expires_after: None,
        signature: None,
    };
    let out = e.execute_block(1_000_000_000, &[ua]);
    assert_eq!(out.results, [ActionResult::Unsupported]);
    assert_eq!(e.undecided_legs().collect::<Vec<_>>(), [(NO_APPROVAL, 1)]);
}

/// An engine that starts from native's snapshot refuses like an empty one.
#[test]
fn the_refusals_hold_on_an_engine_built_from_a_snapshot() {
    let ask = SnapshotOrder {
        coin: None,
        user: B.into(),
        side: NodeSide::Ask,
        limit_px: "50000.0".into(),
        sz: "1.0".into(),
        oid: 7,
        is_trigger: false,
        cloid: None,
        timestamp_ms: Some(1),
        reduce_only: false,
        priority: None,
    };
    let snap = L4Snapshot {
        height: 5,
        books: vec![CoinBook {
            coin: "C0".into(),
            bids: vec![],
            asks: vec![ask],
        }],
    };
    let (mut e, report) =
        HlExecEngine::from_snapshot(&grids(), &snap, 5, &NextOid::given(8)).unwrap();
    assert_eq!(report.loaded, 1);

    // Tick, lot, zero size and minimum value; only the last spends an oid (8).
    for (px, sz, text) in [
        (
            "47845.1",
            "0.51522",
            "Price must be divisible by tick size. asset=0",
        ),
        ("46839.1", "0.001046", "Order has invalid size."),
        ("46839", "0", "Order has zero size."),
        (
            "47786",
            "0.00005",
            "Order must have minimum value of $10. asset=0",
        ),
    ] {
        let (r, d) = run(&mut e, Some(A), &order(&[leg(0, true, px, sz, "Gtc")]));
        assert_eq!(r, statuses(&json!([{ "error": text }])));
        assert_eq!(d, []);
    }
    // A small order that meets the loaded ask: without and with a reference.
    let small = order(&[leg(0, true, "50000", "0.0003", "Ioc")]);
    assert_eq!(run(&mut e, Some(A), &small).0, ActionResult::Unsupported);
    run(&mut e, None, &prices(&json!([["1", "50000"]])));
    let (r, _) = run(&mut e, Some(A), &small);
    let filled = json!([{"filled":{"totalSz":"0.0003","avgPx":"50000.0","oid":10}}]);
    assert_eq!(r, statuses(&filled));
    // Builder fees.
    assert!(!builder_runs(&mut e, 10));
    assert!(e.approve_builder(A, B, 10));
    assert!(builder_runs(&mut e, 10));
    let names: Vec<_> = e.undecided_legs().collect();
    assert_eq!(names, [(NO_APPROVAL, 1), (NO_REF, 1)]);
}

/// A fee of 0 needs no approval: 1,090 plain and 6,887 vault legs without any
/// were accepted in blocks 1232430001..=1232440000.
#[test]
fn a_zero_builder_fee_needs_no_approval() {
    let mut e = engine();
    assert!(builder_runs(&mut e, 0));
    assert!(!builder_runs(&mut e, 1));
}
