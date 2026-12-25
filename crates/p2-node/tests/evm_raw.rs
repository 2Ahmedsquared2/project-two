//! `evmRawTx` through the engine: decoded, answered in native's words, and
//! corrected after a miss. The transactions are made up (r = 1, s = 1).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_node_convert::snapshot::L4Snapshot;
use p2_node::accounts::AccountSeed;
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use serde_json::{json, Value};

/// Nonce 0, 21,000 gas, cap 0.2 gwei.
const RAW: &str =
    "0x02ea8203e7808203e8840bebc2008252089411111111111111111111111111111111111111118080c0800101";
const SENDER: &str = "0x5487d27b2aa8070d435f0baa995e63f294aea31f";
/// Another chain's.
const FOREIGN: &str =
    "0xe582012c840bebc2008252089411111111111111111111111111111111111111118080250101";
const NATIVE_USER: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn engine(evm: &Value) -> HlExecEngine {
    let grid = AssetGrid {
        usdc_quote: false,
        asset: 0,
        coin: "BTC".into(),
        px_decimals: 1,
        sz_decimals: 1,
    };
    let snap = L4Snapshot::from_json(r#"[10,[["BTC",[[],[]]]]]"#).unwrap();
    let (mut e, _) = HlExecEngine::from_snapshot(&[grid], &snap, 10, &NextOid::given(1)).unwrap();
    let seed: AccountSeed = serde_json::from_value(json!({"height": 10, "evm": evm})).unwrap();
    e.seed_accounts(&seed).unwrap();
    e
}

fn seed() -> Value {
    json!({"baseFee": 100_000_000, "lastSecond": 1000, "pending": [], "counts": [], "big": []})
}

fn send(e: &mut HlExecEngine, ms: u64, raws: &[&str]) -> Vec<ActionResult> {
    let actions: Vec<Value> = raws
        .iter()
        .map(|r| json!({"type": "evmRawTx", "data": r}))
        .collect();
    let acts: Vec<UserAction<'_>> = actions
        .iter()
        .map(|action| UserAction {
            action_type: "evmRawTx",
            action,
            nonce: 1,
            user: Some(NATIVE_USER),
            vault_address: None,
            expires_after: None,
            signature: None,
        })
        .collect();
    e.execute_block(ms * 1_000_000, &acts).results
}

fn ok() -> ActionResult {
    ActionResult::Response(json!({"status": "ok", "response": {"type": "default"}}))
}

fn refused(text: &str) -> ActionResult {
    ActionResult::Response(json!({"status": "err", "response": text}))
}

#[test]
fn accepted_then_known_then_too_low_once_a_block_took_it() {
    let mut e = engine(&seed());
    let known = refused("L1 eth api error: already known");
    assert_eq!(send(&mut e, 1_000_500, &[RAW, RAW]), [ok(), known.clone()]);
    // The first block of a second still sees the pool as it was.
    assert_eq!(send(&mut e, 1_001_010, &[RAW]), [known]);
    let low = refused("L1 eth api error: nonce too low: next nonce 1, tx nonce 0");
    assert_eq!(send(&mut e, 1_001_080, &[RAW]), [low]);
}

#[test]
fn no_seed_another_chain_or_no_transaction_has_no_answer() {
    let mut e = engine(&Value::Null);
    assert_eq!(send(&mut e, 1_000_500, &[RAW]), [ActionResult::Unsupported]);
    let mut e = engine(&seed());
    let all = send(&mut e, 1_000_500, &[FOREIGN, "0x02", "zz", ""]);
    assert!(all.iter().all(|r| *r == ActionResult::Unsupported));
}

#[test]
fn a_waiting_transaction_of_the_seed_has_no_answer() {
    let mut s = seed();
    s["pending"] = json!([[SENDER, 0]]);
    let mut e = engine(&s);
    assert_eq!(send(&mut e, 1_000_500, &[RAW]), [ActionResult::Unsupported]);
}

/// The seed gives the content of what came in since the pool's last block.
#[test]
fn a_fresh_transaction_of_the_seed_is_known() {
    let mut s = seed();
    s["pending"] = json!([[SENDER, 0]]);
    s["fresh"] = json!([RAW]);
    let mut e = engine(&s);
    let known = refused("L1 eth api error: already known");
    assert_eq!(send(&mut e, 1_000_500, &[RAW]), [known]);
}

#[test]
fn a_fresh_transaction_that_does_not_decode_is_refused() {
    let mut s = seed();
    s["fresh"] = json!(["0x02"]);
    let seed: AccountSeed = serde_json::from_value(json!({"height": 0, "evm": s})).unwrap();
    let mut e = HlExecEngine::new(&[]);
    assert!(e.seed_accounts(&seed).is_err());
}

#[test]
fn a_seed_that_does_not_parse_is_refused() {
    let mut s = seed();
    s["big"] = json!(["0x12"]);
    let seed: AccountSeed = serde_json::from_value(json!({"height": 0, "evm": s})).unwrap();
    let mut e = HlExecEngine::new(&[]);
    assert!(e.seed_accounts(&seed).is_err());
}
