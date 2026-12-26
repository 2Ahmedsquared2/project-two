//! Actions whose signer native does not know.
//!
//! Native refuses them with "User or API Wallet 0x.. does not exist." and names
//! the address that signed. In blocks 1232430001..=1232440000 that is 2,092
//! actions and one form: a bare `noop` with `expiresAfter` and no
//! `vaultAddress`. Only that form is answered here.
//!
//! Who signed is recovered from the signature, and whether the address is known
//! is decided by our own table alone ([`KnownAddresses`]): native's state at
//! the snapshot and every address an action named since. All 2,092 refused
//! signers are in neither. The table is not complete: of the 296 addresses new
//! in the state after those blocks, 152 are named by no action we read (one the
//! EVM pays, say). A noop such an address signs is refused here and accepted by
//! native, and counts as a wrong answer.

use std::collections::HashSet;

use hl_order::{connection_id_of, recover_l1, Json, Signature, Source};
use serde_json::Value;

use crate::checks::destination;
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

    /// Whether native's state had the address or an action named it since.
    pub(crate) fn contains(&self, a: &Address) -> bool {
        self.seeded(a) || self.named.contains(a)
    }

    /// Whether native's state had the address, as whatever it stands for.
    pub(crate) fn seeded(&self, a: &Address) -> bool {
        self.seeded.binary_search(a).is_ok()
    }

    /// Takes every address `a` names as known from now on. The kinds that fill
    /// the blocks are left out: they make no account and no API wallet.
    pub(crate) fn note(&mut self, a: &UserAction<'_>) {
        if !matches!(
            a.action_type,
            "order" | "modify" | "batchModify" | "cancel" | "cancelByCloid" | "scheduleCancel"
        ) {
            self.note_in(a.action);
            let to = a.action.get("destination").and_then(Value::as_str);
            self.named.extend(to.and_then(destination).map(|u| u.0));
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

/// Who signed an action, as our own table has it.
pub(crate) enum Signer {
    Known,
    /// In a form whose refusal is recorded.
    Unknown(Address),
}

/// Who signed the bare noop `a`; `None` when that cannot be told, or when the
/// signer is not known and no refusal of this form is recorded. The caller has
/// checked `expiresAfter` against `block_ms`.
pub(crate) fn signer_of(
    a: &UserAction<'_>,
    block_ms: u64,
    known: &KnownAddresses,
) -> Option<Signer> {
    if a.action_type != "noop" || a.action.as_object()?.len() != 1 {
        return None;
    }
    let vault = match a.vault_address {
        Some(v) if v.len() == 42 => Some(unhex(v)?),
        Some(_) => return None,
        None => None,
    };
    let signature = a.signature?;
    let signature = Signature {
        r: unhex(&signature.r)?,
        s: unhex(&signature.s)?,
        v: signature.v,
    };
    let noop = Json::Obj(vec![("type".into(), Json::Str("noop".into()))]);
    let id = connection_id_of(&noop, a.nonce, vault.as_ref(), a.expires_after).ok()?;
    let signer = recover_l1(Source::Mainnet, &id, &signature)?;
    if known.contains(&signer) {
        return Some(Signer::Known);
    }
    // Hyperliquid's docs: within (T - 2 days, T + 1 day).
    let timely =
        a.nonce > block_ms.saturating_sub(2 * DAY_MS) && a.nonce < block_ms.saturating_add(DAY_MS);
    (vault.is_none() && a.expires_after.is_some() && timely).then_some(Signer::Unknown(signer))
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
