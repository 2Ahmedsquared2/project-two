//! Recovery of the signer of an L1 action. Keys are drawn by the test.
#![allow(clippy::unwrap_used)]

use hl_order::{
    connection_id, connection_id_of, parse_json, recover_l1, Action, Network, Signature, Signer,
    Source,
};
use proptest::prelude::*;

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let padded = format!("{s:0>width$}", width = 2 * N);
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&padded[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

/// A `noop` of mainnet block 1256340000 as the chain recorded it. Native refused
/// it with "User or API Wallet 0x49f6.. does not exist.", which names the signer.
fn recorded() -> ([u8; 32], Signature, [u8; 20]) {
    let cid = connection_id_of(
        &parse_json(r#"{"type":"noop"}"#).unwrap(),
        1_797_178_141_382,
        None,
        Some(1_797_178_228_482),
    )
    .unwrap();
    let sig = Signature {
        r: hex("6da908ad66c1c19a257d58c1c223cfaf12872df284406a3e2ad96129baaee74e"),
        s: hex("045d30706f9806ed3ed663d9ac486c58b2a579993a3e4e22f2c1bac0e3dff12d"),
        v: 28,
    };
    (cid, sig, hex("49f6debd315f0b8cf50bcad536336f3cbc0dc228"))
}

#[test]
fn a_recorded_mainnet_action_gives_the_address_native_named() {
    let (cid, sig, signer) = recorded();
    assert_eq!(recover_l1(Source::Mainnet, &cid, &sig), Some(signer));
    assert_ne!(recover_l1(Source::Testnet, &cid, &sig), Some(signer));
    // Both forms of the recovery id are on the chain: 27 and 28, 0 and 1.
    let short = Signature { v: 1, ..sig };
    assert_eq!(recover_l1(Source::Mainnet, &cid, &short), Some(signer));
}

/// A validator's vote: its keys are not in the order of a sorted map, so the
/// hash holds only when the file's order is kept, and native's `user` is the
/// signer itself.
#[test]
fn a_recorded_vote_gives_its_validator_and_needs_the_files_key_order() {
    let text = r#"{"type":"voteL1Hash","height":1256340000,"l1Hash":"0x1ee08cad8af03ff1663bbeeebc19cc665decfb0b1e6b71365e7ee36dfc7b0fea","signature":{"r":"0x898ce91c89961b5ec4b8a8e4f1a29be714762cb7a0c1fee01a679f22c0c37501","s":"0x49d8e4c9ff0e43054f6a38d18bd63a93101684f001e00f967942a79639eb7bf1","v":27}}"#;
    let sig = Signature {
        r: hex("7f682922fda1e1c5579a6594bf337e38357d9a4fe9d70afb8c9c7eb0d128f79d"),
        s: hex("39bd920af7b3c00b1b679f78b76286a71bd1105fc886f7bcbfb34c4fb79f35ce"),
        v: 28,
    };
    let validator = hex("a82fe73bbd768bc15d1ef2f6142a21ff8bd762ad");
    let cid = |t: &str| {
        connection_id_of(
            &parse_json(t).unwrap(),
            1_797_178_204_166,
            None,
            Some(1_797_178_234_166),
        )
        .unwrap()
    };
    assert_eq!(
        recover_l1(Source::Mainnet, &cid(text), &sig),
        Some(validator)
    );
    // `height` moved before `type`: another msgpack, another address.
    let swapped = r#"{"height":1256340000,"type":"voteL1Hash","l1Hash":"0x1ee08cad8af03ff1663bbeeebc19cc665decfb0b1e6b71365e7ee36dfc7b0fea","signature":{"r":"0x898ce91c89961b5ec4b8a8e4f1a29be714762cb7a0c1fee01a679f22c0c37501","s":"0x49d8e4c9ff0e43054f6a38d18bd63a93101684f001e00f967942a79639eb7bf1","v":27}}"#;
    assert_ne!(
        recover_l1(Source::Mainnet, &cid(swapped), &sig),
        Some(validator)
    );
}

#[test]
fn what_is_no_signature_gives_no_address() {
    let (cid, sig, _) = recorded();
    for v in [2, 3, 26, 29, 30, 255] {
        assert_eq!(
            recover_l1(Source::Mainnet, &cid, &Signature { v, ..sig }),
            None
        );
    }
    for bad in [[0u8; 32], [0xff; 32]] {
        assert_eq!(
            recover_l1(Source::Mainnet, &cid, &Signature { r: bad, ..sig }),
            None
        );
        assert_eq!(
            recover_l1(Source::Mainnet, &cid, &Signature { s: bad, ..sig }),
            None
        );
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
