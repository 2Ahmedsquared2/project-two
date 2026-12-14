//! The hl-exec adapter behind the replay driver's `Engine` contract:
//! responses and raw book diffs in native's JSON schema.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_node_convert::node::{BookDiff, DiffKind};
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use serde_json::{json, Value};

const A: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn engine() -> HlExecEngine {
    HlExecEngine::new(&[AssetGrid {
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 3,
    }])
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
    };
    let mut out = e.execute_block(1_000_000_000, &[ua]);
    (out.results.remove(0), out.book_diffs)
}

fn order(b: bool, px: &str, sz: &str, tif: &str) -> Value {
    json!({"type":"order","orders":[{"a":0,"b":b,"p":px,"s":sz,"r":false,"t":{"limit":{"tif":tif}}}],"grouping":"na"})
}

#[test]
fn gtc_rests_then_ioc_fills_then_cancel_removes() {
    let mut e = engine();
    let (r, d) = run(&mut e, A, &order(true, "100", "0.01", "Gtc"));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":0}}]}}})
        )
    );
    assert_eq!(d.len(), 1);
    assert_eq!(
        (
            d[0].user.as_str(),
            d[0].oid,
            d[0].coin.as_str(),
            d[0].px.as_str()
        ),
        (A, 0, "BTC", "100.0")
    );
    assert_eq!(
        d[0].raw_book_diff,
        DiffKind::New {
            sz: "0.01".into(),
            insert_before: None
        }
    );

    let (r, d) = run(&mut e, B, &order(false, "100", "0.004", "Ioc"));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"filled":{"totalSz":"0.004","avgPx":"100.0","oid":1}}]}}})
        )
    );
    assert_eq!(d.len(), 1);
    assert_eq!(
        d[0].raw_book_diff,
        DiffKind::Update {
            orig_sz: "0.01".into(),
            new_sz: "0.006".into()
        }
    );

    let (r, d) = run(
        &mut e,
        A,
        &json!({"type":"cancel","cancels":[{"a":0,"o":0}]}),
    );
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"cancel","data":{"statuses":["success"]}}})
        )
    );
    assert_eq!(d[0].raw_book_diff, DiffKind::Remove);
}

#[test]
fn unmodelled_actions_are_unsupported_never_guessed() {
    let mut e = engine();
    assert_eq!(
        run(&mut e, A, &json!({"type":"usdSend"})).0,
        ActionResult::Unsupported
    );
    // reduce-only and trigger legs need state the engine does not model.
    let mut ro = order(true, "100", "0.01", "Gtc");
    ro["orders"][0]["r"] = json!(true);
    assert_eq!(run(&mut e, A, &ro).0, ActionResult::Unsupported);
    // a price off the grid is not guessed into a rejection string.
    assert_eq!(
        run(&mut e, A, &order(true, "100.05", "0.01", "Gtc")).0,
        ActionResult::Unsupported
    );
}

#[test]
fn resync_loads_native_state() {
    let mut e = engine();
    let native: Vec<BookDiff> = serde_json::from_value(json!([{"user":A,"oid":7,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":{"new":{"sz":"0.02"}}}])).unwrap();
    e.resync(5, &native);
    let (r, d) = run(
        &mut e,
        A,
        &json!({"type":"cancel","cancels":[{"a":0,"o":7}]}),
    );
    assert!(matches!(r, ActionResult::Response(_)));
    assert_eq!(d[0].oid, 7);
}

/// A native diff that does not fit our book is drift: it must reach the
/// report's `resync errors`, not be applied.
#[test]
fn resync_counts_a_diff_that_does_not_fit_the_book() {
    let mut e = engine();
    run(&mut e, A, &order(true, "100", "0.01", "Gtc"));
    e.execute_block(2_000_000_000, &[]);
    let native: Vec<BookDiff> = serde_json::from_value(json!([{"user":A,"oid":0,"coin":"BTC","px":"100.0","side":"B","raw_book_diff":{"update":{"origSz":"0.02","newSz":"0.005"}}}])).unwrap();
    e.resync(6, &native);
    assert_eq!(e.resync_errors(), 1);
}

/// The two known gaps after a resync (see the module docs): never a guess,
/// the block is Unsupported or its oid differs.
#[test]
fn resync_knows_no_cloid_and_no_oid_that_did_not_rest() {
    let mut e = engine();
    let cloid = "0x0000000000000000000000000000abcd";
    let mut o = order(true, "100", "0.01", "Gtc");
    o["orders"][0]["c"] = json!(cloid);
    let (_, native) = run(&mut e, A, &o);
    e.resync(5, &native);
    assert_eq!(e.resync_errors(), 0);
    let by_cloid = json!({"type":"cancelByCloid","cancels":[{"asset":0,"cloid":cloid}]});
    assert_eq!(run(&mut e, A, &by_cloid).0, ActionResult::Unsupported);
    // An IOC that fills nothing spends oid 1; the block has no diff to show it.
    run(&mut e, B, &order(false, "200", "0.01", "Ioc"));
    e.resync(6, &[]);
    let (_, d) = run(&mut e, B, &order(false, "200", "0.01", "Gtc"));
    assert_eq!(d[0].oid, 1);
}

#[test]
fn statuses_echo_cloid_and_print_whole_sizes_like_native() {
    let mut e = engine();
    let c = "0x7192c49bcadb32d394e38617ea99cc09";
    let mut o = order(true, "100", "1", "Gtc");
    o["orders"][0]["c"] = json!(c);
    let (r, _) = run(&mut e, A, &o);
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":0,"cloid":c}}]}}})
        )
    );
    let (r, _) = run(&mut e, B, &order(false, "100", "1", "Ioc"));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"filled":{"totalSz":"1.0","avgPx":"100.0","oid":1}}]}}})
        )
    );
}

fn run_vault(e: &mut HlExecEngine, action: &Value, vault: Option<&str>) -> ActionResult {
    let ua = UserAction {
        action_type: action["type"].as_str().unwrap(),
        action,
        nonce: 1,
        user: Some(A),
        vault_address: vault,
        expires_after: None,
    };
    e.execute_block(1_000_000_000, &[ua]).results.remove(0)
}

#[test]
fn vault_actions_are_unsupported() {
    let mut e = engine();
    let o = order(true, "100", "0.01", "Gtc");
    assert_eq!(run_vault(&mut e, &o, Some(B)), ActionResult::Unsupported);
    assert!(matches!(
        run_vault(&mut e, &o, None),
        ActionResult::Response(_)
    ));
}

#[test]
fn bad_grids_are_rejected_on_load() {
    let grid = |asset, coin: &str, px| AssetGrid {
        asset,
        coin: coin.into(),
        px_decimals: px,
        sz_decimals: 2,
    };
    assert!(HlExecEngine::try_new(&[grid(0, "BTC", 1)]).is_ok());
    assert!(HlExecEngine::try_new(&[grid(0, "BTC", 20)]).is_err());
    assert!(HlExecEngine::try_new(&[grid(0, "BTC", 1), grid(0, "ETH", 1)]).is_err());
    assert!(HlExecEngine::try_new(&[grid(0, "BTC", 1), grid(1, "BTC", 1)]).is_err());
}

#[test]
fn alo_that_would_cross_is_not_a_fill() {
    let mut e = engine();
    run(&mut e, A, &order(false, "100", "0.01", "Gtc"));
    let (r, d) = run(&mut e, B, &order(true, "100", "0.01", "Alo"));
    // Alo never takes: either Unsupported (rejection string unguessed) or no fill diff.
    if let ActionResult::Response(v) = &r {
        assert!(!v.to_string().contains("filled"), "{v}");
    }
    assert!(d
        .iter()
        .all(|x| !matches!(x.raw_book_diff, DiffKind::Remove)));
}

#[test]
fn cancel_by_cloid_removes_resting_order() {
    let mut e = engine();
    let cloid = "0x0000000000000000000000000000abcd";
    let mut o = order(true, "100", "0.01", "Gtc");
    o["orders"][0]["c"] = json!(cloid);
    run(&mut e, A, &o);
    let (r, d) = run(
        &mut e,
        A,
        &json!({"type":"cancelByCloid","cancels":[{"asset":0,"cloid":cloid}]}),
    );
    assert!(matches!(r, ActionResult::Response(_)), "{r:?}");
    assert!(matches!(d[0].raw_book_diff, DiffKind::Remove));
}

#[test]
fn expired_action_is_rejected_like_native() {
    let mut e = engine();
    let o = order(true, "100", "0.01", "Gtc");
    let ua = UserAction {
        action_type: "order",
        action: &o,
        nonce: 1,
        user: Some(A),
        vault_address: None,
        expires_after: Some(1),
    };
    let r = e.execute_block(1_000_000_000, &[ua]).results.remove(0);
    assert_eq!(
        r,
        ActionResult::Response(json!({"status":"err","response":"Action already expired"}))
    );
}

#[test]
fn same_input_twice_gives_same_output() {
    let go = || {
        let mut e = engine();
        let a = run(&mut e, A, &order(false, "100", "0.01", "Gtc"));
        let b = run(&mut e, B, &order(true, "101", "0.02", "Gtc"));
        format!("{a:?}{b:?}")
    };
    assert_eq!(go(), go());
}

/// One block of `(user, action)` in file order, with its bundle lengths.
fn run_bundled(
    e: &mut HlExecEngine,
    acts: &[(&str, &Value)],
    lens: &[u32],
) -> (Vec<ActionResult>, Vec<BookDiff>) {
    let uas: Vec<UserAction<'_>> = acts
        .iter()
        .map(|(u, a)| UserAction {
            action_type: a["type"].as_str().unwrap(),
            action: a,
            nonce: 1,
            user: Some(u),
            vault_address: None,
            expires_after: None,
        })
        .collect();
    let out = e.execute_block_bundled(1_000_000_000, &uas, lens);
    (out.results, out.book_diffs)
}

fn resting_oid(r: &ActionResult) -> u64 {
    let ActionResult::Response(v) = r else {
        panic!("not a response: {r:?}");
    };
    v["response"]["data"]["statuses"][0]["resting"]["oid"]
        .as_u64()
        .unwrap_or_else(|| panic!("not resting: {v}"))
}

/// File order says the GTC takes oid 0; native's bundle order runs the ALO
/// (class 0) first, so the ALO takes oid 0. Results stay in input order.
#[test]
fn bundle_order_runs_alo_before_gtc_and_answers_in_input_order() {
    let mut e = engine();
    let gtc = order(true, "90", "0.01", "Gtc");
    let alo = order(true, "95", "0.01", "Alo");
    let (r, d) = run_bundled(&mut e, &[(A, &gtc), (B, &alo)], &[2]);
    assert_eq!(resting_oid(&r[0]), 1, "the GTC runs second");
    assert_eq!(resting_oid(&r[1]), 0, "the ALO runs first");
    assert_eq!(d[0].oid, 0, "diffs in execution order");
    assert_eq!(d[1].oid, 1);
}

/// Bundles are not merged: with one action each, file order holds.
#[test]
fn separate_bundles_keep_file_order() {
    let mut e = engine();
    let gtc = order(true, "90", "0.01", "Gtc");
    let alo = order(true, "95", "0.01", "Alo");
    let (r, _) = run_bundled(&mut e, &[(A, &gtc), (B, &alo)], &[1, 1]);
    assert_eq!(resting_oid(&r[0]), 0);
    assert_eq!(resting_oid(&r[1]), 1);
}

/// Cancels (class 1) run after ALOs and before GTCs inside a bundle.
#[test]
fn bundle_order_runs_cancel_between_alo_and_gtc() {
    let mut e = engine();
    // oid 0 rests for A.
    run(&mut e, A, &order(true, "90", "0.01", "Gtc"));
    let gtc = order(false, "90", "0.01", "Gtc"); // would fill oid 0 if it ran before the cancel
    let cancel = json!({"type":"cancel","cancels":[{"a":0,"o":0}]});
    let (r, _) = run_bundled(&mut e, &[(B, &gtc), (A, &cancel)], &[2]);
    // cancel first: the GTC then finds nothing and rests.
    assert_eq!(resting_oid(&r[0]), 1);
}

/// An expired action stays expired in a bundle (expiry still handled).
#[test]
fn expiry_still_applies_in_bundles() {
    let mut e = engine();
    let o = order(true, "100", "0.01", "Gtc");
    let ua = UserAction {
        action_type: "order",
        action: &o,
        nonce: 1,
        user: Some(A),
        vault_address: None,
        expires_after: Some(1),
    };
    let r = e
        .execute_block_bundled(1_000_000_000, &[ua], &[1])
        .results
        .remove(0);
    assert_eq!(
        r,
        ActionResult::Response(json!({"status":"err","response":"Action already expired"}))
    );
}
