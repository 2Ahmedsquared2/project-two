//! An Ethereum raw transaction: its sender, from its own signature, and the
//! fields a transaction pool looks at.
//!
//! `evmRawTx` actions carry a signed transaction (legacy, EIP-2930 or EIP-1559) as
//! hex. Reading only: nothing here signs.

use std::sync::OnceLock;

use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, Secp256k1, VerifyOnly};
use sha3::{Digest, Keccak256};

/// What a transaction pool needs of a signed transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvmTx {
    /// Who signed it.
    pub sender: [u8; 20],
    /// Keccak-256 of the raw bytes.
    pub hash: [u8; 32],
    /// `None` for a legacy transaction without EIP-155 protection.
    pub chain_id: Option<u64>,
    /// The account's transaction number.
    pub nonce: u64,
    /// Gas limit.
    pub gas: u64,
    /// `maxFeePerGas`, or the gas price of the older types, in wei.
    pub max_fee: u128,
    /// `maxPriorityFeePerGas`, or the gas price of the older types, in wei.
    pub max_tip: u128,
}

fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

/// The address whose key signed `digest`; `odd` is the parity of the nonce point.
fn recover(digest: &[u8; 32], odd: bool, r: &[u8; 32], s: &[u8; 32]) -> Option<[u8; 20]> {
    static CONTEXT: OnceLock<Secp256k1<VerifyOnly>> = OnceLock::new();
    let mut rs = [0u8; 64];
    rs[..32].copy_from_slice(r);
    rs[32..].copy_from_slice(s);
    let id = RecoveryId::from_i32(i32::from(odd)).ok()?;
    let sig = RecoverableSignature::from_compact(&rs, id).ok()?;
    let key = CONTEXT
        .get_or_init(Secp256k1::verification_only)
        .recover_ecdsa(&Message::from_digest(*digest), &sig)
        .ok()?;
    keccak(&key.serialize_uncompressed()[1..])[12..]
        .try_into()
        .ok()
}

/// One RLP item: its payload and whether it was a list, plus the whole encoding.
struct Item<'a> {
    list: bool,
    payload: &'a [u8],
    whole: &'a [u8],
}

/// Split the first item off `b`; return it and the rest.
fn item(b: &[u8]) -> Option<(Item<'_>, &[u8])> {
    let first = *b.first()?;
    let (list, head, len) = match first {
        0x00..=0x7f => (false, 0, 1),
        0x80..=0xb7 => (false, 1, usize::from(first - 0x80)),
        0xb8..=0xbf | 0xf8..=0xff => {
            let n = usize::from(first - if first >= 0xf8 { 0xf7 } else { 0xb7 });
            let bytes = b.get(1..=n)?;
            // Canonical RLP has no leading zero in a length and no short form for >55.
            if n > 8 || bytes[0] == 0 {
                return None;
            }
            let len = bytes.iter().try_fold(0usize, |a, &x| {
                a.checked_mul(256)?.checked_add(usize::from(x))
            })?;
            if len < 56 {
                return None;
            }
            (first >= 0xf8, 1 + n, len)
        }
        0xc0..=0xf7 => (true, 1, usize::from(first - 0xc0)),
    };
    let end = head.checked_add(len)?;
    let whole = b.get(..end)?;
    // A single byte below 0x80 is its own encoding, never 0x81 xx.
    if first == 0x81 && *b.get(1)? < 0x80 {
        return None;
    }
    let payload = if first <= 0x7f { whole } else { &whole[head..] };
    Some((
        Item {
            list,
            payload,
            whole,
        },
        &b[end..],
    ))
}

fn items(mut b: &[u8]) -> Option<Vec<Item<'_>>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let (it, rest) = item(b)?;
        out.push(it);
        b = rest;
    }
    Some(out)
}

fn list_header(len: usize) -> Vec<u8> {
    if len < 56 {
        vec![0xc0 + u8::try_from(len).unwrap_or(0)]
    } else {
        let be = len.to_be_bytes();
        let skip = be.iter().take_while(|&&x| x == 0).count();
        let mut h = vec![0xf7 + u8::try_from(be.len() - skip).unwrap_or(0)];
        h.extend_from_slice(&be[skip..]);
        h
    }
}

/// An RLP integer: no leading zero, at most 16 bytes.
fn wide(it: &Item<'_>) -> Option<u128> {
    if it.list || it.payload.len() > 16 || it.payload.first() == Some(&0) {
        return None;
    }
    let digits = it.payload.iter();
    Some(digits.fold(0u128, |a, &x| (a << 8) | u128::from(x)))
}

fn scalar(it: &Item<'_>) -> Option<u64> {
    wide(it).and_then(|v| u64::try_from(v).ok())
}

fn word(it: &Item<'_>) -> Option<[u8; 32]> {
    if it.list || it.payload.len() > 32 {
        return None;
    }
    let mut w = [0u8; 32];
    w[32 - it.payload.len()..].copy_from_slice(it.payload);
    Some(w)
}

/// The signed fields as RLP, for a legacy transaction of chain `id`:
/// `[six fields, id, 0, 0]` (EIP-155).
fn protected(mut fields: Vec<u8>, id: u64) -> Vec<u8> {
    let be = id.to_be_bytes();
    let digits = &be[be.iter().take_while(|&&x| x == 0).count()..];
    match digits {
        [x] if *x < 0x80 => fields.push(*x),
        _ => {
            fields.push(0x80 + u8::try_from(digits.len()).unwrap_or(0));
            fields.extend_from_slice(digits);
        }
    }
    fields.extend_from_slice(&[0x80, 0x80]);
    fields
}

/// Reads a raw transaction (the first byte is the type for EIP-2930 and
/// EIP-1559, an RLP list for a legacy one). `None` when the bytes are no such
/// transaction or the signature does not recover.
#[must_use]
pub fn decode_evm_tx(raw: &[u8]) -> Option<EvmTx> {
    // How many signed fields, and where nonce, tip, cap and gas are.
    let (ty, body, signed, at) = match *raw.first()? {
        0x01 => (Some(1u8), &raw[1..], 8usize, [1, 2, 2, 3]),
        0x02 => (Some(2), &raw[1..], 9, [1, 2, 3, 4]),
        0xc0..=0xff => (None, raw, 6, [0, 1, 1, 2]),
        _ => return None,
    };
    let (outer, rest) = item(body)?;
    if !outer.list || !rest.is_empty() {
        return None;
    }
    let f = items(outer.payload)?;
    // The signature is the last three fields: parity (or `v`), r, s.
    if f.len() != signed + 3 {
        return None;
    }
    let v = scalar(&f[signed])?;
    let mut fields: Vec<u8> = f[..signed]
        .iter()
        .flat_map(|i| i.whole.iter().copied())
        .collect();
    let (odd, chain_id) = match (ty, v) {
        (Some(_), 0 | 1) => (v == 1, Some(scalar(&f[0])?)),
        (None, 27 | 28) => (v == 28, None),
        // EIP-155: v = 35 + 2 * chain id + parity, the chain id is signed.
        (None, 35..) => {
            let id = (v - 35) / 2;
            fields = protected(fields, id);
            ((v - 35) % 2 == 1, Some(id))
        }
        _ => return None,
    };
    let mut preimage = Vec::with_capacity(fields.len() + 12);
    preimage.extend(ty);
    preimage.extend_from_slice(&list_header(fields.len()));
    preimage.extend_from_slice(&fields);
    let (r, s) = (word(&f[signed + 1])?, word(&f[signed + 2])?);
    Some(EvmTx {
        sender: recover(&keccak(&preimage), odd, &r, &s)?,
        hash: keccak(raw),
        chain_id,
        nonce: scalar(&f[at[0]])?,
        max_tip: wide(&f[at[1]])?,
        max_fee: wide(&f[at[2]])?,
        gas: scalar(&f[at[3]])?,
    })
}
