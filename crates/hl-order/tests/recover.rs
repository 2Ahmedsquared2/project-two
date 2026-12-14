//! Recovery of the signer of an L1 action. Keys are drawn by the test.
#![allow(clippy::unwrap_used)]

use hl_order::{connection_id, recover_l1, Action, Network, Signature, Signer, Source};
use proptest::prelude::*;
use sha3::{Digest, Keccak256};

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let padded = format!("{s:0>width$}", width = 2 * N);
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&padded[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

/// A `noop` of mainnet block range 1256340000..=1256340599 as the chain
/// recorded it, and the `user` native answered with. `r` has a dropped zero.
fn recorded() -> ([u8; 32], Signature, [u8; 20]) {
    let mut h = Keccak256::new();
    h.update(b"\x81\xa4type\xa4noop");
    h.update(1_797_178_198_180u64.to_be_bytes());
    h.update([0]);
    let sig = Signature {
        r: hex("9656d755dcc5cd336cc20325c27a274187de5523d7fabe68fab72e1a4c9b6ba"),
        s: hex("400b8494ade810a11786dd4eeaa5ccbc92fc22b68b766db67adb182111be8ab4"),
        v: 28,
    };
    let user = hex("7839e2f2c375dd2935193f2736167514efff9916");
    (h.finalize().into(), sig, user)
}

#[test]
fn a_recorded_mainnet_action_gives_its_user() {
    let (cid, sig, user) = recorded();
    assert_eq!(recover_l1(Source::Mainnet, &cid, &sig), Some(user));
    assert_ne!(recover_l1(Source::Testnet, &cid, &sig), Some(user));
    // Both forms of the recovery id are on the chain: 27 and 28, 0 and 1.
    let short = Signature { v: 1, ..sig };
    assert_eq!(recover_l1(Source::Mainnet, &cid, &short), Some(user));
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
