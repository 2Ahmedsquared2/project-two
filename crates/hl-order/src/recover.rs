//! The address that signed an action, from its signature.
//!
//! Reading only: this names the mainnet source because recorded blocks are
//! mainnet's, but nothing here signs, and [`crate::Network`], which
//! [`crate::Signer`] takes, still has testnet alone.

use std::sync::OnceLock;

use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, Secp256k1, VerifyOnly};

use sha3::{Digest, Keccak256};

use crate::ordered::{Json, OrderedError};
use crate::signing::{agent_digest, keccak, Signature};

/// Which chain a recorded L1 action was signed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Phantom-agent source `"a"`.
    Mainnet,
    /// Phantom-agent source `"b"`.
    Testnet,
}

/// The action hash of a recorded action, as [`crate::connection_id`] computes it
/// for the three actions this crate signs, but for any action: the msgpack
/// follows the key order of `action`.
pub fn connection_id_of(
    action: &Json,
    nonce: u64,
    vault: Option<&[u8; 20]>,
    expires_after: Option<u64>,
) -> Result<[u8; 32], OrderedError> {
    let mut h = Keccak256::new();
    action.write_msgpack(&mut h)?;
    h.update(nonce.to_be_bytes());
    match vault {
        None => h.update([0x00]),
        Some(addr) => {
            h.update([0x01]);
            h.update(addr);
        }
    }
    if let Some(t) = expires_after {
        h.update([0x00]);
        h.update(t.to_be_bytes());
    }
    Ok(h.finalize().into())
}

/// The signer of the L1 action with this [`crate::connection_id`]. `None` when
/// `sig` is no signature. A signature over something else gives the address of
/// nobody in particular, not `None`.
#[must_use]
pub fn recover_l1(source: Source, connection_id: &[u8; 32], sig: &Signature) -> Option<[u8; 20]> {
    let source = match source {
        Source::Mainnet => "a",
        Source::Testnet => "b",
    };
    recover(&agent_digest(source, connection_id), sig)
}

/// The address whose key signed `digest`. `v` is 27 or 28, or 0 or 1: recorded
/// blocks have both forms.
pub(crate) fn recover(digest: &[u8; 32], sig: &Signature) -> Option<[u8; 20]> {
    static CONTEXT: OnceLock<Secp256k1<VerifyOnly>> = OnceLock::new();
    let id = match sig.v {
        0 | 27 => 0,
        1 | 28 => 1,
        _ => return None,
    };
    let mut rs = [0u8; 64];
    rs[..32].copy_from_slice(&sig.r);
    rs[32..].copy_from_slice(&sig.s);
    let sig = RecoverableSignature::from_compact(&rs, RecoveryId::from_i32(id).ok()?).ok()?;
    let key = CONTEXT
        .get_or_init(Secp256k1::verification_only)
        .recover_ecdsa(&Message::from_digest(*digest), &sig)
        .ok()?;
    let hash = keccak(&key.serialize_uncompressed()[1..]);
    hash[12..].try_into().ok()
}
