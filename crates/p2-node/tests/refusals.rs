//! Order refusals in native's words. The legs (asset, decimals, price, size,
//! side) and the texts are from mainnet blocks 1256340000..=1256349999, found
//! with `scripts/refusal_scan.py`; the users are made up.
#![allow(clippy::unwrap_used)]

use hl_node_convert::node::BookDiff;
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use serde_json::{json, Value};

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

fn engine() -> HlExecEngine {
    let grids: Vec<AssetGrid> = ASSETS
        .iter()
        .map(|&(asset, sz_decimals)| {
            let spot = (10_000..100_000).contains(&asset);
            serde_json::from_value(json!({
                "asset": asset, "coin": format!("C{asset}"), "szDecimals": sz_decimals,
                "pxDecimals": if spot { 8 } else { 6 } - sz_decimals, "usdcQuote": spot && asset != 10_308,
            }))
            .unwrap()
        })
        .collect();
    HlExecEngine::try_new(&grids).unwrap()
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
    let c = json!({"type":"cancel","cancels":[{"a":0,"o":oid}]});
    assert_eq!(run(&mut e, Some(A), &c).1.len(), 1);
}
