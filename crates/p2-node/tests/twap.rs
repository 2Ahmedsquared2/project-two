//! TWAP slices run by the adapter with no action in the block: which block,
//! which order, what size, and the oids they take.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use p2_node::engine::{ActionResult, BlockOutcome, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use p2_node::twap::TwapSeed;
use serde_json::{json, Value};

const MAKER: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const T1: &str = "0xb1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1";
const T2: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
const S: u64 = 1_000_000_000;

fn grid(asset: u32, coin: &str) -> AssetGrid {
    AssetGrid {
        asset,
        coin: coin.into(),
        px_decimals: 1,
        sz_decimals: 3,
        usdc_quote: true,
    }
}

/// Perp 0, a perp of the second dex, and a spot pair, each with a deep book
/// at 1000.0 / 1001.0.
fn engine() -> HlExecEngine {
    let grids = [grid(0, "BTC"), grid(110_000, "two:X"), grid(10_005, "@5")];
    let mut e = HlExecEngine::new(&grids);
    for a in [0, 110_000, 10_005] {
        for (b, p) in [(true, "1000"), (false, "1001")] {
            let o = json!({"type":"order","grouping":"na","orders":[
                {"a":a,"b":b,"p":p,"s":"500","r":false,"t":{"limit":{"tif":"Gtc"}}}]});
            assert!(matches!(
                run(&mut e, 5 * S, &o).results[0],
                ActionResult::Response(_)
            ));
        }
    }
    e
}

fn run(e: &mut HlExecEngine, t: u64, action: &Value) -> BlockOutcome {
    let ty = action["type"].as_str().unwrap().to_owned();
    let ua = UserAction {
        action_type: &ty,
        action,
        nonce: 1,
        user: Some(MAKER),
        vault_address: None,
        expires_after: None,
        signature: None,
    };
    e.execute_block_bundled(t, &[ua], &[1])
}

fn empty(e: &mut HlExecEngine, t: u64) -> BlockOutcome {
    e.execute_block_bundled(t, &[], &[])
}

fn twap(id: u64, user: &str, asset: u32, due_ns: u64) -> TwapSeed {
    TwapSeed {
        id,
        user: user.into(),
        asset,
        buy: true,
        lots: 101_000,
        secs: 3000,
        reduce_only: false,
        randomize: false,
        stop: None,
        due_ns,
        slice: 1,
        done: 0,
    }
}

/// `(taker's oid, size)` of the last block's fills.
fn fills(e: &HlExecEngine) -> Vec<(u64, String)> {
    e.last_fills()
        .into_iter()
        .map(|f| (f.taker, f.sz))
        .collect()
}

#[test]
fn a_due_slice_waits_for_the_first_block_of_a_new_second() {
    let mut e = engine();
    e.seed_twaps(&[twap(1, T1, 0, 6 * S + 300_000_000)])
        .unwrap();
    // Second 6 opens before the slice is due, and stays open.
    empty(&mut e, 6 * S + 100_000_000);
    assert_eq!(fills(&e), []);
    empty(&mut e, 6 * S + 900_000_000);
    assert_eq!(fills(&e), []);
    // 101,000 lots in 101 slices.
    let out = empty(&mut e, 7 * S + 50_000_000);
    assert_eq!(fills(&e), [(6, "1.0".to_owned())]);
    assert_eq!(out.book_diffs.len(), 1);
    assert_eq!(out.results.len(), 0);
    // The next one is due 30 s after the last was.
    empty(&mut e, 36 * S + 200_000_000);
    assert_eq!(fills(&e), []);
    empty(&mut e, 37 * S);
    assert_eq!(fills(&e), [(7, "1.0".to_owned())]);
}

#[test]
fn slices_run_before_the_actions_by_dex_then_spot_then_due_time() {
    let mut e = engine();
    e.seed_twaps(&[
        twap(1, T1, 10_005, 6 * S + 1),
        twap(2, T1, 110_000, 6 * S + 2),
        twap(3, T1, 0, 6 * S + 4),
        twap(4, T2, 0, 6 * S + 3),
    ])
    .unwrap();
    let o = json!({"type":"order","grouping":"na","orders":[
        {"a":0,"b":true,"p":"900","s":"1","r":false,"t":{"limit":{"tif":"Alo"}}}]});
    let out = run(&mut e, 7 * S, &o);
    let coins: Vec<String> = e.last_fills().into_iter().map(|f| f.coin).collect();
    assert_eq!(coins, ["BTC", "BTC", "two:X", "@5"]);
    let ActionResult::Response(r) = &out.results[0] else {
        panic!("no answer");
    };
    assert_eq!(r["response"]["data"]["statuses"][0]["resting"]["oid"], 10);
}

#[test]
fn a_small_slice_is_worth_12_dollars_at_the_limit_price_then_waits() {
    let mut e = engine();
    // 4 lots a slice. 12 dollars at 1.03 * 1000.5 are 11.6 lots.
    let mut t = twap(1, T1, 0, 6 * S);
    t.lots = 404;
    let mut sell = twap(2, T2, 0, 6 * S);
    sell.lots = 404;
    sell.buy = false;
    e.seed_twaps(&[t, sell]).unwrap();
    empty(&mut e, 7 * S);
    // 12 dollars at 0.97 * 1000.5 are 12.4 lots.
    assert_eq!(
        fills(&e),
        [(6, "0.012".to_owned()), (7, "0.013".to_owned())]
    );
    // On target or past it: no order and no oid. 12 done, the target is 8, 12, 16.
    empty(&mut e, 37 * S);
    assert_eq!(fills(&e), []);
    empty(&mut e, 67 * S);
    assert_eq!(fills(&e), []);
    empty(&mut e, 97 * S);
    assert_eq!(
        fills(&e),
        [(8, "0.012".to_owned()), (9, "0.013".to_owned())]
    );
}

#[test]
fn the_last_slice_takes_what_is_left_and_the_twap_ends() {
    let mut e = engine();
    let mut t = twap(1, T1, 0, 6 * S);
    (t.lots, t.secs, t.slice, t.done) = (100, 60, 2, 33);
    e.seed_twaps(&[t]).unwrap();
    empty(&mut e, 7 * S);
    assert_eq!(fills(&e), [(6, "0.033".to_owned())]);
    empty(&mut e, 37 * S);
    assert_eq!(fills(&e), [(7, "0.034".to_owned())]);
    empty(&mut e, 67 * S);
    assert_eq!(fills(&e), []);
}

#[test]
fn a_rest_under_the_minimum_goes_with_the_slice_before() {
    let mut e = engine();
    let mut t = twap(1, T1, 0, 6 * S);
    (t.lots, t.secs, t.slice, t.done) = (100, 3000, 90, 80);
    e.seed_twaps(&[t]).unwrap();
    empty(&mut e, 7 * S);
    assert_eq!(fills(&e), [(6, "0.02".to_owned())]);
}

#[test]
fn past_its_stop_price_or_with_nothing_to_reduce_a_slice_costs_no_oid() {
    let mut e = engine();
    let mut stop = twap(1, T1, 0, 6 * S);
    stop.stop = Some(9_000);
    let mut stop_sell = twap(2, T1, 0, 6 * S);
    (stop_sell.stop, stop_sell.buy) = (Some(11_000), false);
    let mut reduce = twap(3, T2, 0, 6 * S);
    reduce.reduce_only = true;
    e.seed_twaps(&[stop, stop_sell, reduce, twap(4, T1, 110_000, 6 * S)])
        .unwrap();
    e.know_positions(T2);
    empty(&mut e, 7 * S);
    let f = e.last_fills();
    assert_eq!((f.len(), f[0].coin.as_str(), f[0].taker), (1, "two:X", 6));
}

#[test]
fn what_is_not_known_is_not_run() {
    let mut e = engine();
    let mut reduce = twap(2, T2, 0, 6 * S);
    reduce.reduce_only = true;
    e.seed_twaps(&[reduce]).unwrap();
    empty(&mut e, 7 * S);
    assert_eq!(fills(&e), []);
    assert_eq!(e.slices_in_doubt(), 1);
}

#[test]
fn the_blocks_millisecond_sets_a_randomised_size() {
    const MS: u64 = 1_000_000;
    let mut e = engine();
    // 1,000 lots a slice for each, and one draw for the whole block.
    let mut a = twap(1, T1, 0, 6 * S);
    a.randomize = true;
    let b = TwapSeed {
        id: 2,
        user: T2.into(),
        ..a.clone()
    };
    e.seed_twaps(&[a, b]).unwrap();
    // 7,000 ms are a multiple of 40: 80 % of a slice.
    empty(&mut e, 7 * S + 999_999);
    assert_eq!(fills(&e), [(6, "0.8".to_owned()), (7, "0.8".to_owned())]);
    // 39 more: 119 %, and what the slice before left out.
    empty(&mut e, 37 * S + 39 * MS);
    assert_eq!(fills(&e), [(8, "1.39".to_owned()), (9, "1.39".to_owned())]);
    // 80 % again: 2,800 lots, of which 2,190 are done.
    empty(&mut e, 67 * S + 40 * MS);
    assert_eq!(
        fills(&e),
        [(10, "0.61".to_owned()), (11, "0.61".to_owned())]
    );
}

#[test]
fn a_randomised_twap_ahead_of_the_draw_waits_and_the_last_slice_takes_all() {
    let mut e = engine();
    // Slice 2 of 3: 80 % asks for 1,800 lots in all, 100 % for 2,000.
    let mut ahead = twap(1, T1, 0, 6 * S);
    ahead.randomize = true;
    (ahead.lots, ahead.secs, ahead.slice, ahead.done) = (3_000, 60, 2, 1_800);
    e.seed_twaps(&[ahead]).unwrap();
    empty(&mut e, 7 * S);
    assert_eq!(fills(&e), []);
    // 80 % again, and still everything that is left.
    empty(&mut e, 37 * S + 40_000_000);
    assert_eq!(fills(&e), [(6, "1.2".to_owned())]);
}

#[test]
fn a_bad_seed_is_refused() {
    let mut e = engine();
    for bad in [
        TwapSeed {
            asset: 77,
            ..twap(1, T1, 0, S)
        },
        TwapSeed {
            user: "0x12".into(),
            ..twap(1, T1, 0, S)
        },
        TwapSeed {
            done: 101_001,
            ..twap(1, T1, 0, S)
        },
        TwapSeed {
            slice: 0,
            ..twap(1, T1, 0, S)
        },
    ] {
        assert!(e.seed_twaps(&[bad]).is_err());
    }
    assert!(e
        .seed_twaps(&[twap(1, T1, 0, S), twap(1, T2, 0, S)])
        .is_err());
}

/// Native's side of a slice's fill.
fn native_fill(user: &str, id: u64, sz: &str) -> p2_node::accounts::NativeFill {
    p2_node::accounts::NativeFill {
        px: String::new(),
        fee: None,
        liquidation: None,
        user: user.into(),
        coin: "BTC".into(),
        side: "B".into(),
        sz: sz.into(),
        start_position: "0.0".into(),
        twap_id: Some(id),
        oid: None,
    }
}

#[test]
fn a_correction_takes_natives_size_and_ends_a_refused_twap() {
    let mut e = engine();
    e.seed_twaps(&[twap(1, T1, 0, 6 * S), twap(2, T2, 0, 6 * S)])
        .unwrap();
    empty(&mut e, 7 * S);
    let native = [native_fill(T1, 1, "0.4"), native_fill(T1, 1, "0.1")];
    let c = e.compare_slices(&native);
    assert_eq!(
        (c.equal, c.other_size, c.only_ours),
        (0, vec![(1, 500, 1000)], vec![2])
    );
    e.learn_fills(&native);
    // The first is 500 lots behind and catches up; the second is gone.
    empty(&mut e, 37 * S);
    assert_eq!(fills(&e), [(8, "1.5".to_owned())]);
}
