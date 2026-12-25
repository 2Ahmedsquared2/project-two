//! What the validators' price votes add to a main-dex mark.
//!
//! Read from native's state at 1232430000 and 1232440000 and the blocks
//! between (a fit: 173 of 179 marks at the end, and 166 of 167 trigger orders
//! fired when this mark reached their price):
//!
//! - A vote gives a spot and an outside perp price. Native makes a third of
//!   them at the vote's place: the middle of the spot price moved by the
//!   book's average distance from it, the book's price, and the perp price.
//! - The median of each kind over all voters is taken anew at the first vote
//!   or price update of every 3 seconds.
//! - The average forgets a 120th part at each price update and gains the
//!   distance of that moment times the seconds since the one before.
use std::collections::HashMap;

use crate::margin::{half_even, MARK_SCALE};
use crate::types::Asset;

/// Parts of one in [`VoteSeed::sum`].
const ONE: i128 = 1_000_000_000_000;
const BUCKET_MS: u64 = 3_000;
const FORGETS: i128 = 120;

/// One validator's prices for an asset, on its grid times [`MARK_SCALE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoteInput {
    /// The asset.
    pub asset: Asset,
    /// The spot price.
    pub spot: Option<u128>,
    /// The perp price on other markets.
    pub perp: Option<u128>,
}

/// Where an asset's votes stand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoteSeed {
    /// Sum of (book / spot - 1) times milliseconds, in parts of 10^12.
    pub sum: i128,
    /// Sum of the milliseconds.
    pub weight: i128,
    /// The medians in use, spot and mark, on the grid; 0: none.
    pub taken: [u64; 2],
    /// By voter: spot and mark on the grid; 0: none.
    pub votes: Vec<[u64; 2]>,
}

/// The votes of every asset that has some.
#[derive(Clone, Debug, Default)]
pub struct Votes {
    assets: HashMap<Asset, VoteSeed>,
    /// When native last set prices, and what had passed then.
    last_ms: u64,
    passed: i128,
    /// When the medians were last taken.
    taken_ms: u64,
}

fn middle(mut v: [u128; 3]) -> u128 {
    v.sort_unstable();
    v[1]
}

impl VoteSeed {
    /// `px` moved by the book's average distance, or back.
    fn moved(&self, px: u128, back: bool) -> Option<u128> {
        let whole = self.weight.checked_mul(ONE).filter(|w| *w > 0)?;
        let with = whole.checked_add(self.sum).filter(|w| *w > 0)?;
        let (num, den) = if back { (whole, with) } else { (with, whole) };
        let v = i128::try_from(px).ok()?.checked_mul(num)? / den;
        u128::try_from(v).ok()
    }

    /// The book's distance `twice / 2` from `spot` joins the average.
    fn learn(&mut self, twice: u128, spot: u128, passed: i128) -> Option<()> {
        let spot = i128::try_from(spot.checked_mul(2)?).ok()?;
        let off = i128::try_from(twice).ok()?.checked_sub(spot)?;
        let part = off.checked_mul(ONE)?.checked_div(spot)?;
        let fades = |v: i128| v - v / FORGETS;
        let sum = fades(self.sum).checked_add(part.checked_mul(passed)?)?;
        self.weight = fades(self.weight).checked_add(passed)?;
        self.sum = sum;
        Some(())
    }

    fn take(&mut self) {
        for kind in 0..2 {
            let mut all: Vec<u64> = self.votes.iter().map(|v| v[kind]).collect();
            all.retain(|&v| v > 0);
            all.sort_unstable();
            if let Some(&m) = all.get(all.len() / 2) {
                self.taken[kind] = m;
            }
        }
    }
}

impl Votes {
    /// None yet; `last_ms`: when native last set prices.
    #[must_use]
    pub fn new(last_ms: u64) -> Self {
        Self {
            last_ms,
            taken_ms: last_ms,
            ..Self::default()
        }
    }

    /// Loads an asset.
    pub fn seed(&mut self, asset: Asset, seed: VoteSeed) {
        self.assets.insert(asset, seed);
    }

    /// Whether the asset has votes to go by.
    #[must_use]
    pub fn has(&self, asset: Asset) -> bool {
        self.assets.get(&asset).is_some_and(|a| a.taken[1] > 0)
    }

    /// A vote of `voter`; `book`: the book's price at its place.
    pub(crate) fn vote(&mut self, voter: usize, v: &VoteInput, book: u128) {
        let Some(a) = self.assets.get_mut(&v.asset) else {
            return;
        };
        let moved = v.spot.and_then(|s| a.moved(s, false));
        let Some(own) = a.votes.get_mut(voter) else {
            return;
        };
        if let Some(spot) = v.spot {
            own[0] = half_even(spot);
        }
        if let Some((moved, perp)) = moved.zip(v.perp) {
            own[1] = half_even(middle([moved, book, perp]));
        }
    }

    /// Takes the medians anew if none were taken in these 3 seconds.
    pub(crate) fn renew(&mut self, now_ms: u64) {
        if now_ms / BUCKET_MS != self.taken_ms / BUCKET_MS {
            self.taken_ms = now_ms;
            self.assets.values_mut().for_each(VoteSeed::take);
        }
    }

    /// Native sets prices now.
    pub(crate) fn prices_at(&mut self, now_ms: u64) {
        self.renew(now_ms);
        self.passed = i128::from(now_ms.saturating_sub(self.last_ms));
        self.last_ms = now_ms;
    }

    /// The mark from the two prices sent (`sent`: spot, then mark), the votes
    /// and the book's price. `twice`: best bid and ask added up, if both are
    /// there. `None`: no votes.
    pub(crate) fn mark(
        &mut self,
        asset: Asset,
        sent: [u128; 2],
        book: u128,
        twice: Option<u128>,
    ) -> Option<u64> {
        let passed = self.passed;
        let a = self.assets.get_mut(&asset).filter(|a| a.taken[1] > 0)?;
        let [spot, mark] = a.taken.map(|t| u128::from(t) * MARK_SCALE);
        let out = half_even(middle([sent[1], mark, book]));
        if let Some(from_book) = a.moved(book, true).filter(|_| sent[0] > 0) {
            let spot = if spot > 0 { spot } else { sent[0] };
            let spot = middle([sent[0], spot, from_book]);
            // Without room for the numbers there is no average to go by.
            if a.learn(twice.unwrap_or(book * 2), spot, passed).is_none() {
                a.taken[1] = 0;
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u128 = MARK_SCALE;
    const A: Asset = 3;

    /// Three voters; the book stands 1% under spot on average.
    fn votes() -> Votes {
        let mut v = Votes::new(9_000);
        let seed = VoteSeed {
            sum: -ONE / 100 * 380_000,
            weight: 380_000,
            taken: [1_000, 990],
            votes: vec![[1_000, 990]; 3],
        };
        v.seed(A, seed);
        v
    }

    fn input(spot: u128, perp: u128) -> VoteInput {
        VoteInput {
            asset: A,
            spot: Some(spot * S),
            perp: Some(perp * S),
        }
    }

    #[test]
    fn the_mark_is_the_middle_of_sent_votes_and_book() {
        let mut v = votes();
        for (sent, book, mark) in [(995, 980, 990), (995, 993, 993), (985, 980, 985)] {
            v.prices_at(9_100);
            let got = v.mark(A, [1_000 * S, sent * S], book * S, None);
            assert_eq!(got, Some(mark), "sent {sent}, book {book}");
        }
        assert_eq!(v.mark(A + 1, [S, S], S, None), None, "no votes for it");
    }

    #[test]
    fn a_vote_is_the_middle_of_moved_spot_book_and_perp() {
        // Moved spot: 1,100 less 1% is 1,089.
        for (book, perp, own) in [
            (980, 1_200, 1_089),
            (1_095, 1_200, 1_095),
            (980, 1_000, 1_000),
        ] {
            let mut v = votes();
            v.vote(1, &input(1_100, perp), book * S);
            assert_eq!(v.assets[&A].votes[1], [1_100, own]);
        }
        let mut v = votes();
        v.vote(9, &input(1_100, 1_100), S);
        assert_eq!(v.assets[&A], votes().assets[&A], "an unknown voter");
    }

    #[test]
    fn medians_are_taken_once_in_three_seconds() {
        let mut v = votes();
        for voter in 0..2 {
            v.vote(voter, &input(1_100, 1_200), 1_095 * S);
        }
        v.renew(11_999);
        assert_eq!(v.assets[&A].taken, [1_000, 990]);
        v.renew(12_000);
        assert_eq!(v.assets[&A].taken, [1_100, 1_095]);
    }

    #[test]
    fn the_average_forgets_and_learns_at_each_update() {
        let mut v = votes();
        v.prices_at(12_000);
        // The spot price is the middle of 1,000 sent, 1,000 voted and 1,000
        // from the book; the book's middle is 995: half a percent under it.
        v.mark(A, [1_000 * S, 990 * S], 990 * S, Some(1_990 * S));
        let a = &v.assets[&A];
        assert_eq!(a.weight, 380_000 - 380_000 / 120 + 3_000);
        let before = -ONE / 100 * 380_000;
        assert_eq!(a.sum, before - before / 120 - ONE / 200 * 3_000);
    }

    #[test]
    fn numbers_too_large_end_the_votes() {
        let mut v = votes();
        v.prices_at(12_000);
        let huge = u128::MAX / 4;
        v.mark(A, [1_000 * S, 990 * S], 990 * S, Some(huge));
        assert!(!v.has(A));
    }
}
