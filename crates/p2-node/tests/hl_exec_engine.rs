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
        usdc_quote: false,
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
        signature: None,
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
    let (r, d) = run(&mut e, A, &order(true, "100000", "0.01", "Gtc"));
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
        (A, 0, "BTC", "100000.0")
    );
    assert_eq!(
        d[0].raw_book_diff,
        DiffKind::New {
            sz: "0.01".into(),
            insert_before: None
        }
    );

    let (r, d) = run(&mut e, B, &order(false, "100000", "0.004", "Ioc"));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"filled":{"totalSz":"0.004","avgPx":"100000.0","oid":1}}]}}})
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
    let mut ro = order(true, "100000", "0.01", "Gtc");
    ro["orders"][0]["r"] = json!(true);
    assert_eq!(run(&mut e, A, &ro).0, ActionResult::Unsupported);
    // a price with text that is no number has no recorded answer.
    assert_eq!(
        run(&mut e, A, &order(true, "1e2", "0.01", "Gtc")).0,
        ActionResult::Unsupported
    );
}

#[test]
fn resync_loads_native_state() {
    let mut e = engine();
    let native: Vec<BookDiff> = serde_json::from_value(json!([{"user":A,"oid":7,"coin":"BTC","px":"100000.0","side":"B","raw_book_diff":{"new":{"sz":"0.02"}}}])).unwrap();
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
    run(&mut e, A, &order(true, "100000", "0.01", "Gtc"));
    e.execute_block(2_000_000_000, &[]);
    let native: Vec<BookDiff> = serde_json::from_value(json!([{"user":A,"oid":0,"coin":"BTC","px":"100000.0","side":"B","raw_book_diff":{"update":{"origSz":"0.02","newSz":"0.005"}}}])).unwrap();
    e.resync(6, &native);
    assert_eq!(e.resync_errors(), 1);
}

/// The two known gaps after a resync (see the module docs): never a guess,
/// the block is Unsupported or its oid differs.
#[test]
fn resync_knows_no_cloid_and_no_oid_that_did_not_rest() {
    let mut e = engine();
    let cloid = "0x0000000000000000000000000000abcd";
    let mut o = order(true, "100000", "0.01", "Gtc");
    o["orders"][0]["c"] = json!(cloid);
    let (_, native) = run(&mut e, A, &o);
    e.resync(5, &native);
    assert_eq!(e.resync_errors(), 0);
    let by_cloid = json!({"type":"cancelByCloid","cancels":[{"asset":0,"cloid":cloid}]});
    assert_eq!(run(&mut e, A, &by_cloid).0, ActionResult::Unsupported);
    // An IOC that fills nothing spends oid 1; the block has no diff to show it.
    run(&mut e, B, &order(false, "200000", "0.01", "Ioc"));
    e.resync(6, &[]);
    let (_, d) = run(&mut e, B, &order(false, "200000", "0.01", "Gtc"));
    assert_eq!(d[0].oid, 1);
}

/// After a resync the engine does not know the cloids of the orders native's
/// diffs added, so a modify by cloid that it refuses may only mean "cloid
/// unknown": the block is Unsupported, as for cancelByCloid. By oid the order
/// is found, but the diffs alone do not say whether it is reduce-only, and
/// native refuses a modify that changes that: Unsupported too.
#[test]
fn modify_by_cloid_after_a_resync_is_unsupported_not_refused() {
    let mut e = engine();
    let cloid = "0x0000000000000000000000000000abcd";
    let mut o = order(true, "100000", "0.01", "Gtc");
    o["orders"][0]["c"] = json!(cloid);
    let (_, native) = run(&mut e, A, &o);
    e.resync(5, &native);
    let (r, _) = run(&mut e, A, &modify(&json!(cloid), "99000", "0.01", "Alo"));
    assert_eq!(r, ActionResult::Unsupported);
    let (r, _) = run(&mut e, A, &modify(&json!(0), "99000", "0.01", "Alo"));
    assert_eq!(r, ActionResult::Unsupported);
}

#[test]
fn batch_modify_by_cloid_after_a_resync_is_unsupported_not_refused() {
    let mut eng = engine();
    let cloid = "0x0000000000000000000000000000abcd";
    let mut placed = order(true, "100000", "0.01", "Gtc");
    placed["orders"][0]["c"] = json!(cloid);
    let (_, native) = run(&mut eng, A, &placed);
    eng.resync(5, &native);
    let leg = modify(&json!(cloid), "99000", "0.01", "Alo");
    let batch =
        json!({"type":"batchModify","modifies":[{"oid": leg["oid"], "order": leg["order"]}]});
    let (res, _) = run(&mut eng, A, &batch);
    assert_eq!(res, ActionResult::Unsupported);
}

#[test]
fn statuses_echo_cloid_and_print_whole_sizes_like_native() {
    let mut e = engine();
    let c = "0x7192c49bcadb32d394e38617ea99cc09";
    let mut o = order(true, "100000", "1", "Gtc");
    o["orders"][0]["c"] = json!(c);
    let (r, _) = run(&mut e, A, &o);
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":0,"cloid":c}}]}}})
        )
    );
    let (r, _) = run(&mut e, B, &order(false, "100000", "1", "Ioc"));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"filled":{"totalSz":"1.0","avgPx":"100000.0","oid":1}}]}}})
        )
    );
}

fn run_vault(
    e: &mut HlExecEngine,
    user: Option<&str>,
    vault: Option<&str>,
    action: &Value,
) -> (ActionResult, Vec<BookDiff>) {
    let ua = UserAction {
        action_type: action["type"].as_str().unwrap(),
        action,
        nonce: 1,
        user,
        vault_address: vault,
        expires_after: None,
        signature: None,
    };
    let mut out = e.execute_block(1_000_000_000, &[ua]);
    (out.results.remove(0), out.book_diffs)
}

const NEVER: &str = "Order was never placed, already canceled, or filled. asset=0";

fn cancel_of(oid: u64) -> Value {
    json!({"type":"cancel","cancels":[{"a":0,"o":oid}]})
}

/// Recorded (blocks 1256340000 and 1256350000, counted by `scripts/vault_scan.py`):
/// native's response `user` of an action with `vaultAddress` V is V, so V owns
/// the order. Cancel answers have the same shape with and without a vault
/// (height 1256340002: `success`, and the "never placed" text).
#[test]
fn vault_order_rests_under_the_vault_and_the_vault_cancels_it() {
    let mut e = engine();
    let (r, d) = run_vault(
        &mut e,
        Some(B),
        Some(B),
        &order(true, "100000", "0.01", "Gtc"),
    );
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":0}}]}}})
        )
    );
    assert_eq!(d[0].user, B);
    let (r, d) = run_vault(&mut e, Some(B), Some(B), &cancel_of(0));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"cancel","data":{"statuses":["success"]}}})
        )
    );
    assert_eq!(d[0].raw_book_diff, DiffKind::Remove);
}

/// Without a native `user` the vault address is the owner.
#[test]
fn vault_owner_is_the_vault_when_no_user_is_given() {
    let mut e = engine();
    let (_, d) = run_vault(&mut e, None, Some(B), &order(true, "100000", "0.01", "Gtc"));
    assert_eq!(d[0].user, B);
    let (r, _) = run_vault(&mut e, Some(B), Some(B), &cancel_of(0));
    assert!(
        matches!(&r, ActionResult::Response(v) if v["response"]["data"]["statuses"][0] == "success")
    );
}

/// Another user (here the plain signer A, no vault) does not own the vault's
/// order: native answers "never placed" (41 recorded cases, 0 successes).
#[test]
fn another_user_cannot_cancel_a_vault_order() {
    let mut e = engine();
    run_vault(
        &mut e,
        Some(B),
        Some(B),
        &order(true, "100000", "0.01", "Gtc"),
    );
    let (r, d) = run_vault(&mut e, Some(A), None, &cancel_of(0));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"cancel","data":{"statuses":[{"error":NEVER}]}}})
        )
    );
    assert_eq!(d.len(), 0);
}

/// Cases with no recorded answer stay Unsupported: a native `user` that is not
/// the vault, and an unparsable vault address.
#[test]
fn vault_cases_not_seen_in_recorded_data_stay_unsupported() {
    let mut e = engine();
    let o = order(true, "100000", "0.01", "Gtc");
    assert_eq!(
        run_vault(&mut e, Some(A), Some(B), &o).0,
        ActionResult::Unsupported
    );
    assert_eq!(
        run_vault(&mut e, None, Some("0xzz"), &o).0,
        ActionResult::Unsupported
    );
    assert_eq!(
        run_vault(&mut e, None, None, &o).0,
        ActionResult::Unsupported
    );
}

#[test]
fn bad_grids_are_rejected_on_load() {
    let grid = |asset, coin: &str, px| AssetGrid {
        usdc_quote: false,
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
    run(&mut e, A, &order(false, "100000", "0.01", "Gtc"));
    let (r, d) = run(&mut e, B, &order(true, "100000", "0.01", "Alo"));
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
    let mut o = order(true, "100000", "0.01", "Gtc");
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
    let o = order(true, "100000", "0.01", "Gtc");
    let ua = UserAction {
        action_type: "order",
        action: &o,
        nonce: 1,
        user: Some(A),
        vault_address: None,
        expires_after: Some(1),
        signature: None,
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
        let a = run(&mut e, A, &order(false, "100000", "0.01", "Gtc"));
        let b = run(&mut e, B, &order(true, "101000", "0.02", "Gtc"));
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
            signature: None,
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
    let gtc = order(true, "90000", "0.01", "Gtc");
    let alo = order(true, "95000", "0.01", "Alo");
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
    let gtc = order(true, "90000", "0.01", "Gtc");
    let alo = order(true, "95000", "0.01", "Alo");
    let (r, _) = run_bundled(&mut e, &[(A, &gtc), (B, &alo)], &[1, 1]);
    assert_eq!(resting_oid(&r[0]), 0);
    assert_eq!(resting_oid(&r[1]), 1);
}

/// Cancels (class 1) run after ALOs and before GTCs inside a bundle.
#[test]
fn bundle_order_runs_cancel_between_alo_and_gtc() {
    let mut e = engine();
    // oid 0 rests for A.
    run(&mut e, A, &order(true, "90000", "0.01", "Gtc"));
    let gtc = order(false, "90000", "0.01", "Gtc"); // would fill oid 0 if it ran before the cancel
    let cancel = json!({"type":"cancel","cancels":[{"a":0,"o":0}]});
    let (r, _) = run_bundled(&mut e, &[(B, &gtc), (A, &cancel)], &[2]);
    // cancel first: the GTC then finds nothing and rests.
    assert_eq!(resting_oid(&r[0]), 1);
}

/// An expired action stays expired in a bundle (expiry still handled).
#[test]
fn expiry_still_applies_in_bundles() {
    let mut e = engine();
    let o = order(true, "100000", "0.01", "Gtc");
    let ua = UserAction {
        action_type: "order",
        action: &o,
        nonce: 1,
        user: Some(A),
        vault_address: None,
        expires_after: Some(1),
        signature: None,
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

fn ok_default() -> ActionResult {
    ActionResult::Response(json!({"status":"ok","response":{"type":"default"}}))
}

fn statuses(statuses: &Value) -> ActionResult {
    ActionResult::Response(
        json!({"status":"ok","response":{"type":"order","data":{"statuses":statuses}}}),
    )
}

fn modify(oid: &Value, px: &str, sz: &str, tif: &str) -> Value {
    json!({"type":"modify","oid":oid,"order":{"a":0,"b":true,"p":px,"s":sz,"r":false,"t":{"limit":{"tif":tif}}}})
}

/// `grouping: {"p": N}` is an order with a priority fee: same response shape
/// as `"na"` (38,009 of 74,586 order actions in 400 recorded blocks).
#[test]
fn priority_fee_grouping_is_modelled_and_other_groupings_are_not() {
    let mut e = engine();
    let mut o = order(true, "100000", "0.01", "Gtc");
    o["grouping"] = json!({"p": 68});
    let (r, _) = run(&mut e, A, &o);
    assert_eq!(r, statuses(&json!([{"resting":{"oid":0}}])));
    for g in [
        json!({"p": 1, "x": 2}),
        json!({"p": "1"}),
        json!("normalTpsl"),
    ] {
        o["grouping"] = g;
        assert_eq!(run(&mut e, A, &o).0, ActionResult::Unsupported);
    }
}

/// An approved builder fee changes what the user pays, not the book or the
/// answer. Without a known approval: `tests/refusals.rs`.
#[test]
fn a_builder_fee_order_runs_like_any_other() {
    let mut e = engine();
    assert!(e.approve_builder(A, B, 10));
    let mut o = order(true, "100000", "0.01", "Gtc");
    o["builder"] = json!({"b": B, "f": 10});
    let (r, d) = run(&mut e, A, &o);
    assert_eq!(r, statuses(&json!([{"resting":{"oid":0}}])));
    assert_eq!((d.len(), d[0].user.as_str()), (1, A));
    // Not the form of a builder fee: never recorded.
    for b in [
        json!({"b": "0xzz", "f": 10}),
        json!({"b": B, "f": "10"}),
        json!({"b": B}),
        json!(1),
    ] {
        o["builder"] = b;
        assert_eq!(run(&mut e, A, &o).0, ActionResult::Unsupported);
    }
}

/// The fee in `{"p": N}` reaches the engine: a later ALO bid that pays one
/// stands in front of an earlier bid that pays none, so it is the maker.
#[test]
fn a_priority_fee_puts_a_later_alo_in_front() {
    let mut e = engine();
    let first = order(true, "100000", "0.01", "Alo");
    let mut paid = order(true, "100000", "0.01", "Alo");
    paid["grouping"] = json!({"p": 5});
    let (r, d) = run_bundled(&mut e, &[(A, &first), (B, &paid)], &[2]);
    assert_eq!((resting_oid(&r[0]), resting_oid(&r[1])), (0, 1));
    assert_eq!(
        d[1].raw_book_diff,
        DiffKind::New {
            sz: "0.01".into(),
            insert_before: Some(0)
        }
    );
    let (_, d) = run(&mut e, A, &order(false, "100000", "0.01", "Ioc"));
    // A full fill prints an update to 0 and the remove, both of the maker.
    assert_eq!(d.iter().map(|d| d.oid).collect::<Vec<_>>(), [1, 1]);
    assert_eq!(d[1].raw_book_diff, DiffKind::Remove);
}

#[test]
fn modify_replaces_the_order_and_answers_default() {
    let mut e = engine();
    run(&mut e, A, &order(true, "100000", "0.01", "Gtc"));
    let (r, d) = run(&mut e, A, &modify(&json!(0), "99000", "0.02", "Alo"));
    assert_eq!(r, ok_default());
    assert_eq!(d.len(), 2);
    assert_eq!(d[0].raw_book_diff, DiffKind::Remove);
    assert_eq!((d[1].oid, d[1].px.as_str()), (1, "99000.0"));
}

#[test]
fn modify_by_cloid_string() {
    let mut eng = engine();
    let c = "0x0000000000000000000000000000abcd";
    let mut o = order(true, "100000", "0.01", "Gtc");
    o["orders"][0]["c"] = json!(c);
    run(&mut eng, A, &o);
    let (r, d) = run(&mut eng, A, &modify(&json!(c), "99000", "0.02", "Alo"));
    assert_eq!(r, ok_default());
    assert_eq!(d[0].raw_book_diff, DiffKind::Remove);
}

/// 10 refused modifies in 400 recorded blocks answer this action-level error.
#[test]
fn modify_of_a_missing_order_is_native_s_text() {
    let mut e = engine();
    let (r, d) = run(&mut e, A, &modify(&json!(77), "99000", "0.02", "Alo"));
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"err","response":"Cannot modify canceled or filled order"})
        )
    );
    assert_eq!(d.len(), 0);
}

/// 9 modifies refused when placing, with the bbo and no asset suffix.
#[test]
fn modify_into_a_crossing_alo_is_native_s_text() {
    let mut e = engine();
    run(&mut e, B, &order(false, "101000", "0.01", "Gtc"));
    run(&mut e, B, &order(true, "99000", "0.01", "Gtc"));
    run(&mut e, A, &order(true, "98000", "0.01", "Gtc")); // oid 2
    let (r, _) = run(&mut e, A, &modify(&json!(2), "101000", "0.01", "Alo"));
    assert_eq!(
        r,
        ActionResult::Response(json!({"status":"err","response":
            "Error placing new order during modify: Post only order would have immediately matched, bbo was 99000@101000."}))
    );
}

#[test]
fn batch_modify_answers_one_status_per_leg() {
    let mut eng = engine();
    let c = "0x0000000000000000000000000000abcd";
    let mut o = order(true, "100000", "0.01", "Gtc");
    o["orders"][0]["c"] = json!(c);
    run(&mut eng, A, &o);
    let leg = |oid: Value, px: &str, c: Option<&str>| {
        let mut m = modify(&oid, px, "0.01", "Alo");
        if let Some(c) = c {
            m["order"]["c"] = json!(c);
        }
        json!({"oid": m["oid"], "order": m["order"]})
    };
    let new_c = "0x0000000000000000000000000000beef";
    let b = json!({"type":"batchModify","modifies":[
        leg(json!(0), "99000", Some(new_c)), leg(json!(55), "98000", None)]});
    let (r, _) = run(&mut eng, A, &b);
    assert_eq!(
        r,
        statuses(&json!([
            {"resting":{"oid":1,"cloid":new_c}},
            {"error":"Cannot modify canceled or filled order"}
        ]))
    );
    // a crossing ALO leg: native's text in the leg.
    run(&mut eng, B, &order(false, "101000", "0.01", "Gtc"));
    run(&mut eng, B, &order(true, "99000", "0.01", "Gtc"));
    let b = json!({"type":"batchModify","modifies":[leg(json!(1), "101000", None)]});
    let (r, _) = run(&mut eng, A, &b);
    assert_eq!(
        r,
        statuses(&json!([{"error":
            "Error placing new order during modify: Post only order would have immediately matched, bbo was 99000@101000."}]))
    );
}

/// A batchModify leg that fills was never seen in the recorded blocks: no guess.
#[test]
fn batch_modify_leg_that_fills_is_unsupported() {
    let mut e = engine();
    run(&mut e, B, &order(false, "100000", "0.01", "Gtc")); // oid 0
    run(&mut e, A, &order(true, "90000", "0.01", "Gtc")); // oid 1
    let b = json!({"type":"batchModify","modifies":[{"oid":1,"order":
        {"a":0,"b":true,"p":"100000","s":"0.01","r":false,"t":{"limit":{"tif":"Gtc"}}}}]});
    assert_eq!(run(&mut e, A, &b).0, ActionResult::Unsupported);
}

/// What the engine does not model stays Unsupported inside a modify.
#[test]
fn modify_reduce_only_or_trigger_is_unsupported() {
    let mut e = engine();
    run(&mut e, A, &order(true, "100000", "0.01", "Gtc"));
    let mut m = modify(&json!(0), "99000", "0.01", "Alo");
    m["order"]["r"] = json!(true);
    assert_eq!(run(&mut e, A, &m).0, ActionResult::Unsupported);
    let mut m = modify(&json!(0), "99000", "0.01", "Alo");
    m["order"]["t"] = json!({"trigger":{"isMarket":true,"triggerPx":"1","tpsl":"tp"}});
    assert_eq!(run(&mut e, A, &m).0, ActionResult::Unsupported);
}

/// 70,264 post-only refusals in 400 recorded blocks, all with the asset suffix.
#[test]
fn refused_alo_ioc_and_cancel_have_native_s_texts() {
    let mut e = engine();
    run(&mut e, B, &order(false, "101000", "0.01", "Gtc"));
    run(&mut e, B, &order(true, "99000", "0.01", "Gtc"));
    let (r, _) = run(&mut e, A, &order(true, "101000", "0.01", "Alo"));
    assert_eq!(
        r,
        statuses(&json!([{"error":
            "Post only order would have immediately matched, bbo was 99000@101000. asset=0"}]))
    );
    let (r, _) = run(&mut e, A, &order(true, "100000", "0.01", "Ioc"));
    assert_eq!(
        r,
        statuses(&json!([{"error":
            "Order could not immediately match against any resting orders. asset=0"}]))
    );
    let (r, _) = run(
        &mut e,
        A,
        &json!({"type":"cancel","cancels":[{"a":0,"o":999}]}),
    );
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"cancel","data":{"statuses":
            [{"error":"Order was never placed, already canceled, or filled. asset=0"}]}}})
        )
    );
    let c = "0x0000000000000000000000000000abcd";
    let (r, _) = run(
        &mut e,
        A,
        &json!({"type":"cancelByCloid","cancels":[{"asset":0,"cloid":c}]}),
    );
    assert_eq!(
        r,
        ActionResult::Response(
            json!({"status":"ok","response":{"type":"cancel","data":{"statuses":
            [{"error":"Order was never placed, already canceled, or filled. asset=0"}]}}})
        )
    );
}

/// A one-sided book has no bbo text we can print.
#[test]
fn alo_refusal_without_both_sides_is_unsupported() {
    let mut e = engine();
    run(&mut e, B, &order(false, "101000", "0.01", "Gtc"));
    assert_eq!(
        run(&mut e, A, &order(true, "101000", "0.01", "Alo")).0,
        ActionResult::Unsupported
    );
}

/// 10 of 10 partly filled GTCs in 400 recorded blocks answer `filled` with the
/// filled part; 2 later cancels of those orders succeeded, so the rest rests.
#[test]
fn gtc_partial_fill_then_rest_answers_filled_with_the_filled_part() {
    let mut e = engine();
    run(&mut e, B, &order(false, "100000", "0.004", "Gtc"));
    let (r, d) = run(&mut e, A, &order(true, "100000", "0.01", "Gtc"));
    assert_eq!(
        r,
        statuses(&json!([{"filled":{"totalSz":"0.004","avgPx":"100000.0","oid":1}}]))
    );
    assert!(d
        .iter()
        .any(|x| matches!(x.raw_book_diff, DiffKind::New { .. }) && x.oid == 1));
}

/// Docs: with `a: true` native places the new order whether or not the old one
/// was there. No recorded case, so no answer of ours.
#[test]
fn always_place_modify_of_a_missing_order_is_unsupported() {
    let mut single = modify(&json!(77), "99000", "0.02", "Alo");
    single["a"] = json!(true);
    let batch = json!({"type":"batchModify","a":true,"modifies":[
        {"oid": 77, "order": single["order"]}]});
    for action in [single, batch] {
        let mut e = engine();
        assert_eq!(run(&mut e, A, &action).0, ActionResult::Unsupported);
    }
}

/// Native cancels the old order before it places the new one: of the old orders
/// of post-only refusals in blocks 1256340000..=1256359999, 0 were later seen
/// alive and 258 gone. Every order here is worth over $10, or none would rest.
#[test]
fn modify_into_a_crossing_alo_removes_the_old_order() {
    let mut e = engine();
    run(&mut e, B, &order(false, "101000", "0.01", "Gtc"));
    run(&mut e, B, &order(true, "99000", "0.01", "Gtc"));
    let (r, _) = run(&mut e, A, &order(true, "98000", "0.01", "Gtc"));
    assert_eq!(r, statuses(&json!([{"resting":{"oid":2}}])));
    let (r, d) = run(&mut e, A, &modify(&json!(2), "101000", "0.01", "Alo"));
    let ActionResult::Response(r) = r else {
        panic!("{r:?}")
    };
    let text = r["response"].as_str().unwrap();
    assert!(
        text.starts_with("Error placing new order during modify: Post only"),
        "{text}"
    );
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].oid, &d[0].raw_book_diff), (2, &DiffKind::Remove));
}
