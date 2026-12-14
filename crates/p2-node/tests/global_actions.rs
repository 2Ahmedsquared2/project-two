//! `SetGlobalAction` and `validatorL1UpdateReferenceOracle`. Every one in
//! mainnet blocks 1256340000..=1256359999 (472 and 8,583) has the keys used
//! here and the same answer. Values are the first entries of recorded lists
//! (blocks 1256340001 and 1256340008); the users are made up.
#![allow(clippy::unwrap_used)]

use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use serde_json::{json, Value};

const V1: &str = "0x1111111111111111111111111111111111111111";
const V2: &str = "0x2222222222222222222222222222222222222222";

fn engine() -> HlExecEngine {
    let grid: AssetGrid = serde_json::from_value(json!({
        "asset": 0, "coin": "BTC", "szDecimals": 5, "pxDecimals": 1,
    }))
    .unwrap();
    HlExecEngine::try_new(&[grid]).unwrap()
}

fn set_global() -> Value {
    json!({"type": "SetGlobalAction",
        "pxs": [["47817", "47786"], ["1477", "1476.3"], ["0.979", "0.9777"], [null, null]],
        "externalPerpPxs": [["0G", "0.078085"], ["2Z", "0.013215000000000001"]],
        "usdtUsdcPx": "0.9994503023337165", "nativePx": "61.317499999999995"})
}

fn oracle(zero_g: &str) -> Value {
    json!({"type": "validatorL1UpdateReferenceOracle",
        "oraclePxs": [["0G", zero_g], ["2Z", "0.013255"]],
        "externalPerpPxs": [["0G", "0.07805"], ["2Z", "0.013215"]],
        "scalarUpdates": {"usdtUsdcPx": "0.9994503023337165", "nativePx": "61.3085"}})
}

/// `user`'s action at block time 1,000 ms.
fn act<'a>(user: &'a str, action: &'a Value) -> UserAction<'a> {
    UserAction {
        action_type: action["type"].as_str().unwrap(),
        action,
        nonce: 1,
        user: Some(user),
        vault_address: None,
        expires_after: None,
    }
}

fn run(e: &mut HlExecEngine, a: UserAction<'_>) -> ActionResult {
    let mut out = e.execute_block(1_000_000_000, &[a]);
    assert_eq!(out.book_diffs, []);
    out.results.remove(0)
}

fn recorded_answer() -> ActionResult {
    ActionResult::Response(json!({"status": "ok", "response": {"type": "setGlobal", "data": []}}))
}

fn kept(e: &HlExecEngine, validator: &str) -> Option<Vec<(String, String)>> {
    e.oracle_prices(validator).map(<[_]>::to_vec)
}

#[test]
fn both_get_the_recorded_answer() {
    let mut e = engine();
    assert_eq!(run(&mut e, act(V1, &set_global())), recorded_answer());
    assert_eq!(run(&mut e, act(V1, &oracle("0.0783"))), recorded_answer());
}

/// How native combines the validators' prices is not known, so each
/// validator's last list is kept by itself.
#[test]
fn oracle_prices_are_kept_by_validator() {
    let mut e = engine();
    assert_eq!(kept(&e, V1), None);
    run(&mut e, act(V1, &oracle("0.0783")));
    run(&mut e, act(V2, &oracle("0.078")));
    run(&mut e, act(V1, &oracle("0.0784")));
    let list = |p: &str| {
        Some(vec![
            ("0G".to_owned(), p.to_owned()),
            ("2Z".to_owned(), "0.013255".to_owned()),
        ])
    };
    assert_eq!(kept(&e, V1), list("0.0784"));
    assert_eq!(kept(&e, V2), list("0.078"));
}

#[test]
fn an_expired_update_changes_nothing() {
    let mut e = engine();
    let o = oracle("0.0783");
    let mut a = act(V1, &o);
    a.expires_after = Some(999);
    let expired = json!({"status": "err", "response": "Action already expired"});
    assert_eq!(run(&mut e, a), ActionResult::Response(expired));
    assert_eq!(kept(&e, V1), None);
}

#[test]
fn a_shape_never_recorded_is_unsupported() {
    for (base, key, bad) in [
        (set_global(), "pxs", json!([])),
        (set_global(), "pxs", json!([["47817"]])),
        (set_global(), "pxs", json!([["47817", 47786]])),
        (set_global(), "externalPerpPxs", json!([["0G"]])),
        (set_global(), "usdtUsdcPx", json!(1)),
        (set_global(), "nativePx", Value::Null),
        (set_global(), "extra", json!(1)),
        (oracle("1"), "oraclePxs", json!([["0G", null]])),
        (oracle("1"), "oraclePxs", json!([["0G", "a"]])),
        (oracle("1"), "externalPerpPxs", Value::Null),
        (oracle("1"), "scalarUpdates", json!({"nativePx": "1"})),
        (oracle("1"), "extra", json!(1)),
    ] {
        let mut e = engine();
        let mut v = base;
        v[key] = bad;
        assert_eq!(run(&mut e, act(V1, &v)), ActionResult::Unsupported, "{v}");
        assert_eq!(kept(&e, V1), None, "{v}");
    }
    for v in [set_global(), oracle("1")] {
        let mut vault = act(V1, &v);
        vault.vault_address = Some(V1);
        assert_eq!(run(&mut engine(), vault), ActionResult::Unsupported);
        let mut nobody = act(V1, &v);
        nobody.user = None;
        assert_eq!(run(&mut engine(), nobody), ActionResult::Unsupported);
    }
}
