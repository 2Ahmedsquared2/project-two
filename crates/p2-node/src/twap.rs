//! TWAP orders: native sends their slices itself, with no action in the block.
//!
//! What a slice does was read from our node's blocks `1232430001..=1232440000`
//! and the state before them (rules chosen on the first half, then checked on
//! the second):
//! - **When.** A TWAP has a slice due every 30 s, the first one 1 s after its
//!   order (42 of 42). Due slices run in the first block of a new whole second
//!   (2,893 of 2,893 filled slices), before the block's actions, by dex, spot
//!   last, then by due time (641 of 641 blocks with more than one).
//! - **How much.** After slice `j` of `n = secs / 30 + 1` a TWAP should have
//!   done `floor(total * j / n)`. It sends what is missing, but at least
//!   12 dollars at its limit price, 3 % past the book's middle. One that has
//!   reached its target sends nothing and takes no oid. Sizes are cut to five
//!   significant figures (23 of 23 slices above 99,999 lots, all of one TWAP).
//! - **Refused.** Native ends a TWAP when it refuses one of its slices; that
//!   slice took an oid (94 TWAPs of one account, each refused at its first
//!   slice). Why it refuses is not modelled: we learn of it when the block is
//!   corrected.
//! - **Not run here:** a randomised TWAP, because its sizes are not known.

use std::collections::BTreeMap;

use hl_exec::{Asset, Side, User};
use serde::Deserialize;

/// Between two slices.
const EVERY_NS: u64 = 30_000_000_000;
/// From a TWAP's order to its first slice.
const FIRST_NS: u64 = 1_000_000_000;

/// A running TWAP, as native's state file has it.
#[derive(Clone, Debug, Deserialize)]
pub struct TwapSeed {
    /// Native's id.
    pub id: u64,
    /// The account.
    pub user: String,
    /// Asset index, as in an order.
    pub asset: Asset,
    /// Buys, else sells.
    pub buy: bool,
    /// Whole size in lots.
    pub lots: u64,
    /// Duration in seconds.
    pub secs: u64,
    /// Only reduces a position.
    pub reduce_only: bool,
    /// Sizes are randomised.
    pub randomize: bool,
    /// Ticks past which it pauses.
    pub stop: Option<u64>,
    /// When the next slice is due (ns).
    pub due_ns: u64,
    /// That slice's number, from 1.
    pub slice: u64,
    /// Lots done.
    pub done: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Twap {
    pub id: u64,
    pub user: User,
    pub asset: Asset,
    pub side: Side,
    pub reduce_only: bool,
    pub randomize: bool,
    pub stop: Option<u64>,
    lots: u64,
    slices: u64,
    due_ns: u64,
    slice: u64,
    done: u64,
}

impl Twap {
    /// `None` when the numbers contradict each other.
    pub(crate) fn from_seed(s: &TwapSeed, user: User) -> Option<Self> {
        let slices = s.secs / 30 + 1;
        (s.slice > 0 && s.done <= s.lots).then_some(Self {
            id: s.id,
            user,
            asset: s.asset,
            side: if s.buy { Side::Bid } else { Side::Ask },
            reduce_only: s.reduce_only,
            randomize: s.randomize,
            stop: s.stop,
            lots: s.lots,
            slices,
            due_ns: s.due_ns,
            slice: s.slice,
            done: s.done,
        })
    }

    /// Native runs the perp dexes in order, then spot.
    fn dex(&self) -> u32 {
        match self.asset {
            0..10_000 => 0,
            10_000..100_000 => u32::MAX,
            a => (a - 100_000) / 10_000,
        }
    }

    /// Twice the middle of the book is past the stop price.
    pub(crate) fn paused(&self, twice_mid: u128) -> bool {
        self.stop.is_some_and(|p| {
            let stop = u128::from(p) * 2;
            match self.side {
                Side::Bid => twice_mid > stop,
                Side::Ask => twice_mid < stop,
            }
        })
    }

    /// The limit price in ticks, 3 % past the middle of the book.
    pub(crate) fn limit(&self, twice_mid: u128) -> Option<u64> {
        let px = match self.side {
            Side::Bid => twice_mid * 103 / 200,
            Side::Ask => (twice_mid * 97).div_ceil(200),
        };
        u64::try_from(px).ok().filter(|&p| p > 0)
    }

    /// The size of the slice that is due, if one is sent. `twelve`: 12 dollars
    /// in the asset's ticks times lots.
    pub(crate) fn size(&self, twice_mid: u128, twelve: u128) -> Option<u64> {
        let target = u128::from(self.lots) * u128::from(self.slice.min(self.slices));
        if target <= u128::from(self.done) * u128::from(self.slices) {
            return None;
        }
        let owed = u64::try_from(target / u128::from(self.slices)).ok()? - self.done;
        // 12 dollars at the limit before it is rounded to a tick.
        let share = match self.side {
            Side::Bid => 103,
            Side::Ask => 97,
        };
        let least = twelve
            .checked_mul(200)?
            .div_ceil((twice_mid * share).max(1));
        let least = u64::try_from(least).ok()?;
        let left = self.lots - self.done;
        let sz = five_figures(owed.max(least).min(left));
        Some(if left - sz < least { left } else { sz })
    }
}

/// `lots` cut to five significant figures.
fn five_figures(lots: u64) -> u64 {
    let unit = 10u64.pow(lots.checked_ilog10().unwrap_or(0).saturating_sub(4));
    lots - lots % unit
}

/// How the slices of one block compare with native's fills.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SliceCheck {
    /// Same TWAP, same size.
    pub equal: u64,
    /// Sent by us and not filled, and native shows no fill.
    pub unfilled: u64,
    /// `(id, native's lots, ours)`.
    pub other_size: Vec<(u64, u64, u64)>,
    /// Filled by native only.
    pub only_native: Vec<u64>,
    /// Filled by us only.
    pub only_ours: Vec<u64>,
}

/// The running TWAPs.
#[derive(Debug, Default)]
pub(crate) struct Twaps {
    list: Vec<Twap>,
    /// The last block's time, in whole seconds.
    second: Option<u64>,
    /// `(id, lots done before)` of the last block's due slices.
    ran: Vec<(u64, u64)>,
    /// `(id, lots filled)` of the slices sent in the last block.
    sent: Vec<(u64, u64)>,
    /// Slices not run because something about them is not known.
    pub(crate) in_doubt: u64,
}

impl Twaps {
    /// `false`, and no change, when the id is there already.
    pub(crate) fn add(&mut self, t: Twap) -> bool {
        let new = self.list.iter().all(|x| x.id != t.id);
        if new {
            self.list.push(t);
        }
        new
    }

    /// An order for a TWAP that native answered with `id`, in a block at `now_ns`.
    pub(crate) fn start(&mut self, seed: TwapSeed, user: User, now_ns: u64) -> bool {
        let due_ns = now_ns.saturating_add(FIRST_NS);
        let seed = TwapSeed {
            due_ns,
            slice: 1,
            done: 0,
            ..seed
        };
        Twap::from_seed(&seed, user).is_some_and(|t| self.add(t))
    }

    pub(crate) fn cancel(&mut self, id: u64) {
        self.list.retain(|t| t.id != id);
    }

    /// The slices that run in a block at `now_ns`, in native's order. Each is
    /// then taken as dealt with: the TWAP waits for its next one.
    pub(crate) fn due(&mut self, now_ns: u64) -> Vec<Twap> {
        self.ran.clear();
        self.sent.clear();
        let second = now_ns / 1_000_000_000;
        let before = self.second.replace(second);
        if before.is_none_or(|b| b == second) {
            return Vec::new();
        }
        self.list.retain(|t| t.slice <= t.slices && t.done < t.lots);
        let mut due = Vec::new();
        for t in self.list.iter_mut().filter(|t| t.due_ns <= now_ns) {
            due.push(t.clone());
            self.ran.push((t.id, t.done));
            t.due_ns = t.due_ns.saturating_add(EVERY_NS);
            t.slice = t.slice.saturating_add(1);
        }
        due.sort_by_key(|t| (t.dex(), t.due_ns, t.id));
        due
    }

    /// A slice of `id` was sent and filled for `lots`.
    pub(crate) fn sent(&mut self, id: u64, lots: u64) {
        self.sent.push((id, lots));
        self.filled(id, lots);
    }

    /// The last block's slices against native's, `(id, lots)`.
    pub(crate) fn compare(&self, native: &[(u64, u64)]) -> SliceCheck {
        let mut theirs: BTreeMap<u64, u64> = BTreeMap::new();
        for &(id, lots) in native {
            *theirs.entry(id).or_default() += lots;
        }
        let mut c = SliceCheck::default();
        for &(id, lots) in &self.sent {
            match theirs.remove(&id) {
                Some(n) if n == lots => c.equal += 1,
                Some(n) => c.other_size.push((id, n, lots)),
                None if lots == 0 => c.unfilled += 1,
                None => c.only_ours.push(id),
            }
        }
        c.only_native = theirs.into_keys().collect();
        c
    }

    /// `lots` more were done for `id`.
    fn filled(&mut self, id: u64, lots: u64) {
        if let Some(t) = self.list.iter_mut().find(|t| t.id == id) {
            t.done = t.done.saturating_add(lots).min(t.lots);
        }
    }

    /// After a block that was corrected: puts native's fills in the place of
    /// ours. `fills`: `(id, lots)`.
    pub(crate) fn correct(&mut self, fills: &[(u64, u64)]) {
        for (id, before) in std::mem::take(&mut self.ran) {
            if let Some(t) = self.list.iter_mut().find(|t| t.id == id) {
                t.done = before;
            }
        }
        for &(id, lots) in fills {
            self.filled(id, lots);
        }
        // Filled here from the same book, and not by native: it was refused.
        for (id, lots) in std::mem::take(&mut self.sent) {
            if lots > 0 && fills.iter().all(|f| f.0 != id) {
                self.cancel(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::five_figures;

    #[test]
    fn sizes_keep_five_figures() {
        for (lots, cut) in [
            (0, 0),
            (9, 9),
            (99_999, 99_999),
            (141_555, 141_550),
            (1_234_567, 1_234_500),
            (u64::MAX, 18_446_000_000_000_000_000),
        ] {
            assert_eq!(five_figures(lots), cut);
        }
    }
}
