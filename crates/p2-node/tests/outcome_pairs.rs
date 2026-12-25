//! The two coins of an outcome through the adapter: which grids are paired,
//! and native's shapes and texts for what the pair rule answers. Texts and
//! counts: recorded blocks 1232430001..=1232440000 (84 + 55 post-only
//! refusals on outcome coins, 1,106 + 1,244 legs with fills).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_node_convert::node::{BookDiff, DiffKind};
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use serde_json::{json, Value};

const A: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const YES: u32 = 100_000_010;
const NO: u32 = 100_000_011;

fn grid(asset: u32) -> AssetGrid {
    AssetGrid {
        usdc_quote: false,
        asset,
        coin: format!("#{}", asset - 100_000_000),
        px_decimals: 8,
        sz_decimals: 0,
    }
}

fn engine() -> HlExecEngine {
    HlExecEngine::new(&[grid(YES), grid(NO)])
}

fn run(e: &mut HlExecEngine, user: &str, action: &Value) -> (ActionResult, Vec<BookDiff>) {
    let ty = action["type"].as_str().unwrap_or_default().to_owned();
    let ua = UserAction {
        action_type: &ty,
        action,
        nonce: 1,
        user: Some(user),
        vault_address: None,
        expires_after: None,
        signature: None,
    };
    let mut out = e.execute_block(1_000_000_000, &[ua]);
    (out.results.remove(0), out.book_diffs)
}

fn leg(asset: u32, buy: bool, px: &str, sz: &str, tif: &str) -> Value {
    json!({"a":asset,"b":buy,"p":px,"s":sz,"r":false,"t":{"limit":{"tif":tif}}})
}

fn order(asset: u32, buy: bool, px: &str, sz: &str, tif: &str) -> Value {
    json!({"type":"order","orders":[leg(asset, buy, px, sz, tif)],"grouping":"na"})
}

fn statuses(s: &Value) -> ActionResult {
    ActionResult::Response(json!({"status":"ok","response":{"type":"order","data":{"statuses":s}}}))
}

#[test]
fn a_buy_fills_against_a_buy_of_the_partner_coin() {
    let mut e = engine();
    run(&mut e, B, &order(NO, true, "0.41", "4", "Gtc"));
    run(&mut e, B, &order(NO, true, "0.4", "5", "Gtc"));
    let (r, d) = run(&mut e, A, &order(YES, true, "0.6", "7", "Ioc"));
    // 4 at 0.59 and 3 at 0.6: the average is cut, not rounded.
    let want = json!([{"filled":{"totalSz":"7.0","avgPx":"0.59428571","oid":2}}]);
    assert_eq!(r, statuses(&want));
    let seen: Vec<(&str, u64, &str, &DiffKind)> = d
        .iter()
        .map(|d| (d.coin.as_str(), d.oid, d.px.as_str(), &d.raw_book_diff))
        .collect();
    let upd = |orig: &str, new: &str| DiffKind::Update {
        orig_sz: orig.into(),
        new_sz: new.into(),
    };
    let want = [
        ("#11", 0, "0.41", &upd("4.0", "0.0")),
        ("#11", 1, "0.4", &upd("5.0", "2.0")),
        ("#11", 0, "0.41", &DiffKind::Remove),
    ];
    assert_eq!(seen, want);
    // A fill is told in the taker's coin at the taker's price.
    let fills = e.last_fills();
    let told: Vec<(&str, &str, &str, u64, u64)> = fills
        .iter()
        .map(|f| {
            (
                f.coin.as_str(),
                f.px.as_str(),
                f.sz.as_str(),
                f.taker,
                f.maker,
            )
        })
        .collect();
    assert_eq!(
        told,
        [("#10", "0.59", "4.0", 2, 0), ("#10", "0.6", "3.0", 2, 1)]
    );
}

#[test]
fn a_coin_whose_partner_has_no_grid_is_a_book_of_its_own() {
    let mut e = HlExecEngine::new(&[grid(YES), grid(NO + 10)]);
    run(&mut e, B, &order(NO + 10, true, "0.4", "5", "Gtc"));
    let (r, _) = run(&mut e, A, &order(YES, true, "0.6", "3", "Ioc"));
    let text = "Order could not immediately match against any resting orders. asset=100000010";
    assert_eq!(r, statuses(&json!([{"error": text}])));
}

#[test]
fn a_post_only_order_the_partner_coin_would_fill_is_refused_without_prices() {
    let mut e = engine();
    run(&mut e, B, &order(NO, true, "0.4", "5", "Gtc"));
    let (r, d) = run(&mut e, A, &order(YES, true, "0.6", "3", "Alo"));
    let text = "Post only order would have immediately matched. asset=100000010";
    assert_eq!(r, statuses(&json!([{"error": text}])));
    assert_eq!(d.len(), 0);
    // In a modify the text has no asset, and the old order is gone.
    let modified = "Error placing new order during modify: \
                    Post only order would have immediately matched.";
    run(&mut e, A, &order(YES, true, "0.3", "5", "Gtc")); // oid 2
    let m = json!({"oid": 2, "order": leg(YES, true, "0.6", "3", "Alo")});
    let batch = json!({"type":"batchModify","modifies":[m]});
    let (r, d) = run(&mut e, A, &batch);
    assert_eq!(r, statuses(&json!([{"error": modified}])));
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].oid, &d[0].raw_book_diff), (2, &DiffKind::Remove));
    run(&mut e, A, &order(YES, true, "0.3", "5", "Gtc")); // oid 4
    let mut single = json!({"oid": 4, "order": leg(YES, true, "0.6", "3", "Alo")});
    single["type"] = json!("modify");
    let (r, _) = run(&mut e, A, &single);
    let want = json!({"status":"err","response": modified});
    assert_eq!(r, ActionResult::Response(want));
}

#[test]
fn a_post_only_order_the_own_coin_alone_would_fill_is_refused_with_its_prices() {
    let mut e = engine();
    run(&mut e, B, &order(YES, true, "0.5", "5", "Gtc"));
    run(&mut e, B, &order(YES, false, "0.58", "5", "Gtc"));
    run(&mut e, B, &order(NO, true, "0.4", "5", "Gtc"));
    let (r, _) = run(&mut e, A, &order(YES, true, "0.6", "5", "Alo"));
    let text = "Post only order would have immediately matched, bbo was 0.5@0.58. asset=100000010";
    assert_eq!(r, statuses(&json!([{"error": text}])));
}
