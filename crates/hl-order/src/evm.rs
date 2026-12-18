//! The sender of an Ethereum raw transaction, from the transaction's own signature.
//!
//! `evmRawTx` actions carry a signed transaction (legacy, EIP-2930 or EIP-1559) as
//! hex. Reading only: nothing here signs.

use crate::recover::recover;
use crate::signing::{keccak, Signature};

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

fn scalar(it: &Item<'_>) -> Option<u64> {
    if it.list || it.payload.len() > 8 || it.payload.first() == Some(&0) {
        return None;
    }
    Some(
        it.payload
            .iter()
            .fold(0u64, |a, &x| (a << 8) | u64::from(x)),
    )
}

fn word(it: &Item<'_>) -> Option<[u8; 32]> {
    if it.list || it.payload.len() > 32 {
        return None;
    }
    let mut w = [0u8; 32];
    w[32 - it.payload.len()..].copy_from_slice(it.payload);
    Some(w)
}

/// The address that signed this raw transaction (the first byte is the type for
/// EIP-2930 and EIP-1559, an RLP list for a legacy one). `None` when the bytes
/// are no such transaction or the signature does not recover.
#[must_use]
pub fn recover_evm_tx(raw: &[u8]) -> Option<[u8; 20]> {
    let first = *raw.first()?;
    let (ty, body, n_fields) = match first {
        0x01 => (Some(1u8), &raw[1..], 8usize),
        0x02 => (Some(2), &raw[1..], 9),
        0xc0..=0xff => (None, raw, 6),
        _ => return None,
    };
    let (outer, rest) = item(body)?;
    if !outer.list || !rest.is_empty() {
        return None;
    }
    let f = items(outer.payload)?;
    let (rec_id, signed, sig_at) = if ty.is_some() {
        {
            if f.len() != n_fields + 3 {
                return None;
            }
            let parity = scalar(&f[n_fields])?;
            if parity > 1 {
                return None;
            }
            let body: Vec<u8> = f[..n_fields]
                .iter()
                .flat_map(|i| i.whole.iter().copied())
                .collect();
            (u8::try_from(parity).ok()?, body, n_fields + 1)
        }
    } else {
        {
            if f.len() != 9 {
                return None;
            }
            let v = scalar(&f[6])?;
            let mut body: Vec<u8> = f[..6]
                .iter()
                .flat_map(|i| i.whole.iter().copied())
                .collect();
            let rec_id = match v {
                27 | 28 => u8::try_from(v - 27).ok()?,
                // EIP-155: v = 35 + 2 * chain id + parity, the chain id is signed.
                35.. => {
                    let chain = (v - 35) / 2;
                    let be = chain.to_be_bytes();
                    let skip = be.iter().take_while(|&&x| x == 0).count();
                    let s = &be[skip..];
                    if s.is_empty() {
                        body.push(0x80);
                    } else if s.len() == 1 && s[0] < 0x80 {
                        body.push(s[0]);
                    } else {
                        body.push(0x80 + u8::try_from(s.len()).ok()?);
                        body.extend_from_slice(s);
                    }
                    body.extend_from_slice(&[0x80, 0x80]);
                    u8::try_from((v - 35) % 2).ok()?
                }
                _ => return None,
            };
            (rec_id, body, 7)
        }
    };
    let mut preimage = Vec::with_capacity(signed.len() + 12);
    if let Some(t) = ty {
        preimage.push(t);
    }
    preimage.extend_from_slice(&list_header(signed.len()));
    preimage.extend_from_slice(&signed);
    let sig = Signature {
        r: word(&f[sig_at])?,
        s: word(&f[sig_at + 1])?,
        v: rec_id,
    };
    recover(&keccak(&preimage), &sig)
}
