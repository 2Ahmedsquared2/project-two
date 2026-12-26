//! Actions whose signer native does not know.
//!
//! Native refuses them with "User or API Wallet 0x.. does not exist." and names
//! the address that signed. In blocks 1232430001..=1232440000 that is 2,092
//! actions and one form: a bare `noop` with `expiresAfter` and no
//! `vaultAddress`. Only that form is answered here.
//!
//! That native resolved no user is not enough: the address must also be in no
//! part of native's state ([`KnownAddresses`]) and named by no action since. In
//! the recorded blocks this holds for all 2,092, and no refused address is in
//! the state after them. The reverse is not proven: of the 296 addresses new in
//! that state, 152 are named by no action we read (one the EVM pays, say). So
//! an address we miss counts as unknown only where native resolved no user.

use std::collections::HashSet;

use hl_order::{connection_id_of, recover_l1, Json, Signature, Source};
use serde_json::Value;

use crate::engine::UserAction;

/// An account address.
pub type Address = [u8; 20];

const DAY_MS: u64 = 86_400_000;

/// Every address in native's state at one height, and those named since.
#[derive(Debug)]
pub struct KnownAddresses {
    pub(crate) height: u64,
    /// Sorted.
    seeded: Vec<Address>,
    named: HashSet<Address>,
}

impl KnownAddresses {
    /// Reads the height, 8 bytes big-endian, and then the addresses, 20 bytes
    /// each, in rising order: every address text of the state file, whatever
    /// it stands for there.
    ///
    /// # Errors
    /// No address, a length that does not fit, or an order that is not rising:
    /// a damaged table would call a known signer unknown.
    pub fn from_bytes(file: &[u8]) -> Result<Self, String> {
        let (height, list) = file.split_first_chunk().ok_or("no height")?;
        let (seeded, rest) = list.as_chunks();
        if seeded.is_empty() || !rest.is_empty() {
            return Err(format!("{} bytes are no list of addresses", list.len()));
        }
        if !seeded.is_sorted_by(|a, b| a < b) {
            return Err("addresses are not in rising order".into());
        }
        Ok(Self {
            height: u64::from_be_bytes(*height),
            seeded: seeded.to_vec(),
            named: HashSet::new(),
        })
    }

    fn contains(&self, a: &Address) -> bool {
        self.seeded.binary_search(a).is_ok() || self.named.contains(a)
    }

    /// Takes every address `a` names as known from now on. The kinds that fill
    /// the blocks are left out: they make no account and no API wallet.
    pub(crate) fn note(&mut self, a: &UserAction<'_>) {
        if !matches!(
            a.action_type,
            "order" | "modify" | "batchModify" | "cancel" | "cancelByCloid" | "scheduleCancel"
        ) {
            self.note_in(a.action);
        }
    }

    fn note_in(&mut self, v: &Value) {
        match v {
            Value::String(s) if s.len() == 42 => self.named.extend(unhex::<20>(s)),
            Value::Array(l) => l.iter().for_each(|v| self.note_in(v)),
            Value::Object(m) => m.values().for_each(|v| self.note_in(v)),
            _ => {}
        }
    }
}

/// Who signed `a`, when it has the recorded form and `known` does not hold the
/// address. The caller has checked `expiresAfter` against `block_ms`.
///
/// A recovery, so only for an action native resolved no user for.
pub(crate) fn unknown_signer(
    a: &UserAction<'_>,
    block_ms: u64,
    known: &KnownAddresses,
) -> Option<Address> {
    let bare = a.action_type == "noop" && a.action.as_object().is_some_and(|m| m.len() == 1);
    // Hyperliquid's docs: within (T - 2 days, T + 1 day).
    let timely =
        a.nonce > block_ms.saturating_sub(2 * DAY_MS) && a.nonce < block_ms.saturating_add(DAY_MS);
    if a.user.is_some() || a.vault_address.is_some() || !bare || !timely {
        return None;
    }
    let expires = Some(a.expires_after?);
    let signature = a.signature?;
    let signature = Signature {
        r: unhex(&signature.r)?,
        s: unhex(&signature.s)?,
        v: signature.v,
    };
    let noop = Json::Obj(vec![("type".into(), Json::Str("noop".into()))]);
    let id = connection_id_of(&noop, a.nonce, None, expires).ok()?;
    recover_l1(Source::Mainnet, &id, &signature).filter(|s| !known.contains(s))
}

/// `0x` and one to `2 * N` digits, big-endian: blocks drop leading zeros.
fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let digits = s.strip_prefix("0x")?.as_bytes();
    if digits.is_empty() || digits.len() > 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    for (i, d) in digits.iter().rev().enumerate() {
        let d = u8::try_from(char::from(*d).to_digit(16)?).ok()?;
        out[N - 1 - i / 2] |= d << (4 * (i % 2));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::unhex;

    /// About 15,400 of 85,748 recorded noops have an `r` or `s` under 64 digits.
    #[test]
    fn dropped_leading_zeros_are_read_as_zeros() {
        assert_eq!(unhex("0x1"), Some([0, 1]));
        assert_eq!(unhex("0xaBc"), Some([0x0a, 0xbc]));
        assert_eq!(unhex("0xabcd"), Some([0xab, 0xcd]));
        for bad in ["", "0x", "abcd", "0xabcde", "0x-1", "0x+1", "0xé"] {
            assert_eq!(unhex::<2>(bad), None, "{bad}");
        }
    }
}
