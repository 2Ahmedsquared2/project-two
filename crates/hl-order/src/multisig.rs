//! The signers of a `multiSig` action.
//!
//! The outer signature (the signed action's own) signs the typed-data struct
//! `HyperliquidTransaction:SendMultiSig {hyperliquidChain, multiSigActionHash,
//! nonce}`; `multiSigActionHash` is the L1 action hash of the multi-sig action
//! without its `type` tag. Each inner signature signs the wrapped action with the
//! multi-sig user and the outer signer added: as typed data for user-signed kinds,
//! as the L1 hash of the msgpack list `[multiSigUser, outerSigner, action]` for
//! the rest. Mirrors the Python SDK's `sign_multi_sig_*`. Reading only.

use crate::ordered::Json;
use crate::recover::{connection_id_of, recover, recover_l1, Source};
use crate::signing::Signature;
use crate::typed::{chain_id_of, digest, recover_typed_in};

fn lower(j: &Json) -> Option<Json> {
    Some(Json::Str(j.as_str()?.to_ascii_lowercase()))
}

fn sig_of(j: &Json) -> Option<Signature> {
    fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
        let s = s.strip_prefix("0x")?;
        if s.is_empty() || s.len() > 2 * N {
            return None;
        }
        let padded = format!("{s:0>width$}", width = 2 * N);
        let mut out = [0u8; N];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(padded.get(2 * i..2 * i + 2)?, 16).ok()?;
        }
        Some(out)
    }
    let v = match j.get("v")? {
        Json::Uint(n) => u8::try_from(*n).ok()?,
        _ => return None,
    };
    Some(Signature {
        r: unhex(j.get("r")?.as_str()?)?,
        s: unhex(j.get("s")?.as_str()?)?,
        v,
    })
}

/// The address that signed the outer envelope of this `multiSig` action: the
/// payload's `outerSigner`. `nonce`, `vault` and `expires_after` are the signed
/// action's own. `None` when the action lacks a field or `sig` is no signature.
#[must_use]
pub fn recover_multisig_outer(
    action: &Json,
    nonce: u64,
    vault: Option<&[u8; 20]>,
    expires_after: Option<u64>,
    sig: &Signature,
) -> Option<[u8; 20]> {
    let Json::Obj(fields) = action else {
        return None;
    };
    let untagged = Json::Obj(
        fields
            .iter()
            .filter(|(k, _)| k != "type")
            .cloned()
            .collect(),
    );
    let hash = connection_id_of(&untagged, nonce, vault, expires_after).ok()?;
    let chain_id = chain_id_of(action)?;
    // The envelope names the network the inner action was signed for.
    let net = action
        .get("payload")?
        .get("action")?
        .get("hyperliquidChain")
        .and_then(Json::as_str)
        .unwrap_or("Mainnet");
    let chain_word = crate::signing::keccak(net.as_bytes());
    let mut n = [0u8; 32];
    n[24..].copy_from_slice(&nonce.to_be_bytes());
    let d = digest(
        "SendMultiSig",
        chain_id,
        &[
            ("hyperliquidChain", "string", chain_word),
            ("multiSigActionHash", "bytes32", hash),
            ("nonce", "uint64", n),
        ],
    );
    recover(&d, sig)
}

/// The signers of the inner signatures, in order, each `None` when its
/// signature does not recover. `None` for the whole when the action is not a
/// well-formed `multiSig`.
#[must_use]
pub fn recover_multisig_inner(
    action: &Json,
    nonce: u64,
    vault: Option<&[u8; 20]>,
    expires_after: Option<u64>,
) -> Option<Vec<Option<[u8; 20]>>> {
    let Some(Json::Arr(sigs)) = action.get("signatures") else {
        return None;
    };
    let payload = action.get("payload")?;
    let user = payload.get("multiSigUser")?;
    let outer = payload.get("outerSigner")?;
    let inner = payload.get("action")?;
    let (u, o) = (user.as_str()?, outer.as_str()?);
    // Typed kinds carry their own chain id; the rest are L1 actions.
    let l1_hash = if inner.get("signatureChainId").is_some() {
        None
    } else {
        let wrapped = Json::Arr(vec![lower(user)?, lower(outer)?, inner.clone()]);
        Some(connection_id_of(&wrapped, nonce, vault, expires_after).ok()?)
    };
    Some(
        sigs.iter()
            .map(|s| {
                let sig = sig_of(s)?;
                match &l1_hash {
                    Some(h) => recover_l1(Source::Mainnet, h, &sig),
                    None => recover_typed_in(inner, Some((u, o)), &sig),
                }
            })
            .collect(),
    )
}
