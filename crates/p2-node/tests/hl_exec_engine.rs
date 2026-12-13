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
