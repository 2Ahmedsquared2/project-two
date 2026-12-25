//! Recovery of the signer of an L1 action. The signatures are the SDK's own
//! golden ones (testnet, throwaway key) or drawn by the test: no recorded
//! signature or address is kept here.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use hl_order::{
    connection_id, connection_id_of, parse_json, recover_l1, Action, Network, Signature, Signer,
    Source,
};
use proptest::prelude::*;
use serde_json::Value;

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let s = s.trim_start_matches("0x");
    let padded = format!("{s:0>width$}", width = 2 * N);
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&padded[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../golden/hl-order/vectors.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn signature(case: &Value) -> Signature {
    Signature {
        r: hex(case["r"].as_str().unwrap()),
        s: hex(case["s"].as_str().unwrap()),
        v: u8::try_from(case["v"].as_u64().unwrap()).unwrap(),
    }
}

/// The action of a golden request body, as the SDK wrote it.
fn action_text(case: &Value) -> &str {
    let body = case["body_json"].as_str().unwrap();
    let from = body.find(r#"{"type""#).unwrap();
    &body[from..body.rfind(r#","nonce":"#).unwrap()]
}

/// Orders, cancels, a vault, an expiry: hash and signer, from the text alone.
#[test]
fn every_golden_action_gives_the_sdks_hash_and_signer() {
    let v = vectors();
    let signer = hex(v["signer_address"].as_str().unwrap());
    let cases = v["signing"].as_array().unwrap();
    assert!(cases.len() >= 12);
    for c in cases {
        let vault = c["vault"].as_str().map(hex::<20>);
        let cid = connection_id_of(
            &parse_json(action_text(c)).unwrap(),
            c["nonce"].as_u64().unwrap(),
            vault.as_ref(),
            c["expires_after"].as_u64(),
        )
        .unwrap();
        assert_eq!(cid, hex(c["connection_id_hex"].as_str().unwrap()), "{c}");
        assert_eq!(
            recover_l1(Source::Testnet, &cid, &signature(c)),
            Some(signer),
            "{c}"
        );
    }
}

/// One golden signature read as mainnet's, over the golden hash and over two
/// made-up noops. It then belongs to nobody; the addresses were computed by a
/// separate implementation of keccak and the curve, which also gives the SDK's
/// address for the testnet reading.
#[test]
fn the_mainnet_source_gives_the_address_a_second_implementation_gives() {
    let v = vectors();
    let c = &v["signing"][0];
    let sig = signature(c);
    let noop = |expires| {
        let action = parse_json(r#"{"type":"noop"}"#).unwrap();
        connection_id_of(&action, 1_700_000_000_001, None, expires).unwrap()
    };
    for (cid, address) in [
        (
            hex(c["connection_id_hex"].as_str().unwrap()),
            "0924e3a2c3adb5c8de47254aa44af3e30cba46d5",
        ),
        (noop(None), "aac276ea9c299f63a110dc9fa859c721b0b08550"),
        (
            noop(Some(1_700_000_060_000)),
            "73b6c564c2cdcf5fdeb267a7af63ad392e3cfd39",
        ),
    ] {
        let want = Some(hex(address));
        assert_eq!(recover_l1(Source::Mainnet, &cid, &sig), want);
        // Both forms of the recovery id are on the chain: 27 and 28, 0 and 1.
        let short = Signature {
            v: sig.v - 27,
            ..sig
        };
        assert_eq!(recover_l1(Source::Mainnet, &cid, &short), want);
    }
}

/// The hash holds only when the text's key order is kept.
#[test]
fn moved_keys_give_another_address() {
    let v = vectors();
    let c = &v["signing"][0];
    let text = action_text(c);
    let (moved, tail) = text.split_at(text.find(r#","grouping""#).unwrap());
    let grouping = tail.trim_matches([',', '}']);
    let moved = format!("{{{grouping},{}}}", &moved[1..]);
    let sorted = |t: &str| serde_json::from_str::<Value>(t).unwrap();
    assert_eq!(sorted(&moved), sorted(text));
    let cid = connection_id_of(&parse_json(&moved).unwrap(), 1_700_000_000_001, None, None);
    let got = recover_l1(Source::Testnet, &cid.unwrap(), &signature(c));
    assert!(got.is_some());
    assert_ne!(got, Some(hex(v["signer_address"].as_str().unwrap())));
}

#[test]
fn what_is_no_signature_gives_no_address() {
    let v = vectors();
    let sig = signature(&v["signing"][0]);
    let get = |sig| recover_l1(Source::Mainnet, &[7; 32], &sig);
    assert!(get(sig).is_some());
    for v in [2, 3, 26, 29, 30, 255] {
        assert_eq!(get(Signature { v, ..sig }), None);
    }
    for bad in [[0u8; 32], [0xff; 32]] {
        assert_eq!(get(Signature { r: bad, ..sig }), None);
        assert_eq!(get(Signature { s: bad, ..sig }), None);
    }
}

proptest! {
    #[test]
    fn a_fresh_signature_gives_the_signer_and_a_changed_byte_does_not(
        key in any::<[u8; 32]>(), time in any::<u64>(), nonce in any::<u64>(),
        vault in any::<Option<[u8; 20]>>(), expires in any::<Option<u64>>(),
        at in 0usize..97, flip in 1u8..=255,
    ) {
        let Ok(signer) = Signer::from_bytes(&key) else { return Ok(()) };
        let action = Action::ScheduleCancel { time: Some(time) };
        let signed = signer
            .sign_l1(Network::Testnet, &action, nonce, vault.as_ref(), expires)
            .unwrap();
        let cid = connection_id(&action, nonce, vault.as_ref(), expires).unwrap();
        let got = recover_l1(Source::Testnet, &cid, &signed.signature);
        prop_assert_eq!(got, Some(signer.address()));

        // One changed byte of hash, r, s or v: another address or none.
        let (mut c, mut s) = (cid, signed.signature);
        match at {
            0..=31 => c[at] ^= flip,
            32..=63 => s.r[at - 32] ^= flip,
            64..=95 => s.s[at - 64] ^= flip,
            // 27 and 0 (28 and 1) mean the same.
            _ if s.v ^ flip == s.v - 27 => return Ok(()),
            _ => s.v ^= flip,
        }
        prop_assert_ne!(recover_l1(Source::Testnet, &c, &s), Some(signer.address()));
    }
}
