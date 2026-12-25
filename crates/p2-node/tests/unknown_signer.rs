//! A `noop` whose signer native does not know. Native refuses it and names the
//! address that signed; the adapter gets that address from the signature and
//! answers only when native's own address table does not hold it.
//!
//! The signature is the SDK's golden one (`golden/hl-order/vectors.json`, first
//! case) put on a made-up mainnet noop, so the address belongs to nobody. It
//! was computed by a separate implementation of keccak and the curve.
#![allow(clippy::unwrap_used)]

use hl_block::decode_block;
use hl_node_convert::snapshot::L4Snapshot;
use hl_order::{connection_id_of, recover_l1, Json, Signature, Source};
use p2_node::engine::{bundle_lens, ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::signer::KnownAddresses;
use serde_json::{json, Value};

const R: &str = "0x39750b21f9057f63b48fef2a8a0902fd9a5c7196d50e8f1c3c15decd7d6be6c8";
const S: &str = "0x631c3674e095d0f9c7a770a4b7579abd2ffb762996579f10c2a07cc816c5c36d";
/// Who signed [`noop`].
const SIGNER: &str = "0x73b6c564c2cdcf5fdeb267a7af63ad392e3cfd39";
const OTHER: &str = "0x1111111111111111111111111111111111111111";
const HEIGHT: u64 = 10;
/// Block time of [`run`], ms.
const NOW: u64 = 1_700_000_000_000;
const DAY: u64 = 86_400_000;

fn noop() -> Value {
    json!({"signature": {"r": R, "s": S, "v": 28}, "action": {"type": "noop"},
        "nonce": NOW + 1, "expiresAfter": NOW + 60_000})
}

/// [`noop`] with one envelope field set, or taken away with `null`.
fn with(key: &str, value: Value) -> Value {
    let mut a = noop();
    if value.is_null() {
        a.as_object_mut().unwrap().remove(key);
    } else {
        a[key] = value;
    }
    a
}

fn table(known: &[&str]) -> KnownAddresses {
    let mut l: Vec<[u8; 20]> = known.iter().map(|a| bytes(a)).collect();
    l.sort_unstable();
    let mut file = HEIGHT.to_be_bytes().to_vec();
    file.extend(l.concat());
    KnownAddresses::from_bytes(&file).unwrap()
}

fn bytes(a: &str) -> [u8; 20] {
    let b: Vec<u8> = (2..42)
        .step_by(2)
        .map(|i| u8::from_str_radix(&a[i..i + 2], 16).unwrap())
        .collect();
    b.try_into().unwrap()
}

fn bare(height: u64) -> HlExecEngine {
    let grid: AssetGrid = serde_json::from_value(json!({
        "asset": 0, "coin": "BTC", "szDecimals": 5, "pxDecimals": 1,
    }))
    .unwrap();
    let snap = L4Snapshot::from_json(&json!([height, [["BTC", [[], []]]]]).to_string()).unwrap();
    let next = NextOid::given(1);
    HlExecEngine::from_snapshot(&[grid], &snap, height, &next)
        .unwrap()
        .0
}

fn engine(known: &[&str]) -> HlExecEngine {
    let mut e = bare(HEIGHT);
    e.seed_addresses(table(known)).unwrap();
    e
}

/// One block of `(signed action, the user native resolved)`.
fn run(e: &mut HlExecEngine, acts: &[(Value, Option<&str>)]) -> Vec<ActionResult> {
    let addr = format!("0x{}", "07".repeat(20));
    let signed: Vec<&Value> = acts.iter().map(|a| &a.0).collect();
    let resps: Vec<Value> = acts
        .iter()
        .map(|a| json!({"user": a.1, "res": {"status": "err", "response": "not read by the engine"}}))
        .collect();
    let line = json!({
        "abci_block": {"time": "2023-11-14T22:13:20", "round": 2, "parent_round": 1,
            "proposer": addr, "hardfork": {"version": 57, "round": 1},
            "signed_action_bundles": [["0xb1", {"signed_actions": signed,
                "broadcaster": addr, "broadcaster_nonce": 1}]]},
        "resps": {"Full": [["0xb1", resps]]}});
    let b = decode_block(&line.to_string()).unwrap();
    assert_eq!(b.time_ns, NOW * 1_000_000);
    let acts: Vec<UserAction<'_>> = b.actions().map(UserAction::from_signed).collect();
    let out = e.execute_block_bundled(b.time_ns, &acts, &bundle_lens(&b));
    assert_eq!(out.book_diffs, []);
    out.results
}

fn one(e: &mut HlExecEngine, act: Value, user: Option<&str>) -> ActionResult {
    run(e, &[(act, user)]).remove(0)
}

fn refused() -> ActionResult {
    let text = format!("User or API Wallet {SIGNER} does not exist.");
    ActionResult::Response(json!({"status": "err", "response": text}))
}

fn accepted() -> ActionResult {
    ActionResult::Response(json!({"status": "ok", "response": {"type": "default"}}))
}

#[test]
fn an_unknown_signer_is_refused_by_its_address() {
    let mut e = engine(&[OTHER]);
    assert_eq!(one(&mut e, noop(), None), refused());
    // A refusal makes nobody known: none of 2,092 refused signers is in
    // native's state after the recorded blocks.
    assert_eq!(one(&mut e, noop(), None), refused());
}

/// A user, or an API wallet, whose approval has perhaps expired: native has the
/// address and still resolved nobody, so we do not know its answer.
#[test]
fn a_signer_in_natives_table_has_no_answer() {
    let mut e = engine(&[OTHER, SIGNER]);
    assert_eq!(one(&mut e, noop(), None), ActionResult::Unsupported);
}

#[test]
fn a_known_signer_is_accepted_for_its_user_or_vault() {
    // An API wallet: signed by another address than the user.
    let mut e = engine(&[OTHER, SIGNER]);
    assert_eq!(one(&mut e, noop(), Some(OTHER)), accepted());
    let vault = with("vaultAddress", json!(OTHER));
    // The vault is signed too, so this signature is of another address.
    assert_eq!(
        one(&mut e, vault.clone(), Some(OTHER)),
        ActionResult::Unsupported
    );
    let sig = Signature {
        r: word(R),
        s: word(S),
        v: 28,
    };
    let action = Json::Obj(vec![("type".into(), Json::Str("noop".into()))]);
    let id = connection_id_of(&action, NOW + 1, Some(&bytes(OTHER)), Some(NOW + 60_000)).unwrap();
    let by = recover_l1(Source::Mainnet, &id, &sig).unwrap();
    let file = [&HEIGHT.to_be_bytes()[..], &by].concat();
    let mut e = bare(HEIGHT);
    e.seed_addresses(KnownAddresses::from_bytes(&file).unwrap())
        .unwrap();
    assert_eq!(one(&mut e, vault, Some(OTHER)), accepted());
}

/// The answer is ours: that native resolved a user does not make a signer we
/// do not know a known one.
#[test]
fn natives_user_does_not_decide_the_answer() {
    let mut e = engine(&[OTHER]);
    assert_eq!(one(&mut e, noop(), Some(OTHER)), refused());
    let mut e = bare(HEIGHT);
    assert_eq!(one(&mut e, noop(), Some(OTHER)), accepted(), "no table");
}

fn word(a: &str) -> [u8; 32] {
    let b: Vec<u8> = (2..66)
        .step_by(2)
        .map(|i| u8::from_str_radix(&a[i..i + 2], 16).unwrap())
        .collect();
    b.try_into().unwrap()
}

#[test]
fn without_the_table_of_the_same_height_there_is_no_answer() {
    let mut e = bare(HEIGHT);
    assert_eq!(one(&mut e, noop(), None), ActionResult::Unsupported);
    let mut e = bare(HEIGHT + 1);
    assert!(e.seed_addresses(table(&[OTHER])).is_err());
    assert_eq!(one(&mut e, noop(), None), ActionResult::Unsupported);
}

/// An approval, a transfer or anything else that names the address may have
/// made it known, wherever in the block it stands and whatever came of it.
#[test]
fn an_address_named_since_the_snapshot_has_no_answer() {
    let checksum = format!("0x{}", SIGNER[2..].to_uppercase());
    for named in [
        json!({"type": "approveAgent", "agentAddress": SIGNER, "agentName": null}),
        json!({"type": "usdSend", "destination": checksum, "amount": "1"}),
        json!({"type": "multiSig", "payload": {"action": {"signers": [OTHER, SIGNER]}}}),
        json!({"type": "neverSeen", "deep": [{"er": [SIGNER]}]}),
    ] {
        let mut approve = noop();
        approve["action"] = named;
        let approve = (approve, Some(OTHER));
        for acts in [
            [approve.clone(), (noop(), None)],
            [(noop(), None), approve.clone()],
        ] {
            let mut e = engine(&[OTHER]);
            let got = run(&mut e, &acts);
            assert!(got.iter().all(|r| *r == ActionResult::Unsupported));
            // And in every later block.
            assert_eq!(one(&mut e, noop(), None), ActionResult::Unsupported);
        }
    }
}

/// Every refused one of 2,092 was a bare noop with `expiresAfter` ahead and no
/// vault. Native's answer to any other form is not recorded.
#[test]
fn a_form_never_recorded_has_no_answer() {
    let order = json!({"type": "order", "orders": [{"a": 0, "b": true, "p": "30000", "s": "0.001",
        "r": false, "t": {"limit": {"tif": "Alo"}}}], "grouping": "na"});
    for act in [
        with("vaultAddress", json!(OTHER)),
        with("expiresAfter", Value::Null),
        with("expiresAfter", json!(NOW - 1)),
        with("action", json!({"type": "noop", "a": 1})),
        with("action", order),
        with("action", json!({"type": "evmRawTx", "data": "0x00"})),
        with(
            "action",
            json!({"type": "usdSend", "signatureChainId": "0x1"}),
        ),
    ] {
        let got = one(&mut engine(&[OTHER]), act.clone(), None);
        assert_eq!(got, ActionResult::Unsupported, "{act}");
    }
}

#[test]
fn a_malformed_signature_has_no_answer() {
    let long = format!("0x0{}", &R[2..]);
    let zero = "0x0";
    let order = "0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141";
    for (r, s, v) in [
        (zero, S, 28),
        (R, zero, 28),
        (order, S, 28),
        (R, order, 28),
        (&R[2..], S, 28),
        ("0x", S, 28),
        ("0xzz", S, 28),
        (&long, S, 28),
        (R, S, 2),
        (R, S, 255),
    ] {
        let act = with("signature", json!({"r": r, "s": s, "v": v}));
        let got = one(&mut engine(&[OTHER]), act, None);
        assert_eq!(got, ActionResult::Unsupported, "{r} {s} {v}");
    }
}

/// Docs: a nonce must be within two days before and one day after the block's
/// time. Which refusal native gives outside of it to an unknown signer is not
/// recorded.
#[test]
fn a_nonce_outside_the_documented_window_has_no_answer() {
    for (nonce, answered) in [
        (0, false),
        (NOW - 2 * DAY, false),
        (NOW - 2 * DAY + 1, true),
        (NOW + DAY - 1, true),
        (NOW + DAY, false),
        (1 << 53, false),
        (u64::MAX, false),
    ] {
        let got = one(&mut engine(&[OTHER]), with("nonce", json!(nonce)), None);
        // Another nonce is another hash, so another address.
        assert_ne!(got, refused());
        let answer = matches!(&got, ActionResult::Response(v)
            if v["response"].as_str().unwrap().starts_with("User or API Wallet 0x"));
        assert_eq!(answer, answered, "{nonce} {got:?}");
    }
}

#[test]
fn a_damaged_address_file_is_refused() {
    let (a, b) = (bytes(OTHER), bytes(SIGNER));
    let file = |l: &[[u8; 20]]| [HEIGHT.to_be_bytes().as_slice(), l.concat().as_slice()].concat();
    assert!(KnownAddresses::from_bytes(&file(&[a, b])).is_ok());
    let cut = file(&[a, b]);
    for bad in [
        &cut[..cut.len() - 1],
        &cut[..7],
        &cut[..8],
        &[],
        &file(&[b, a]),
        &file(&[a, a]),
    ] {
        assert!(KnownAddresses::from_bytes(bad).is_err());
    }
}
