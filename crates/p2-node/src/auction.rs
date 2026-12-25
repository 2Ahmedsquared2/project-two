//! The auctions for a place in native's gossip, `gossipPriorityBid`: one per
//! slot, in rounds of three minutes.
//!
//! The price starts at ten times what the last round was won for and falls in
//! a straight line to 0.1 HYPE at the end of the round; the first bid that
//! allows it wins the round. The parameters are in native's state. Checked on
//! blocks `1232430001..=1232440000`: all 199 answers (84 too low, 107 after
//! the round was won, 8 won), and from the state at the first the start
//! prices in the state at the last, equal to the last digit after four
//! rounds. That needs the block's time rounded to the nearest millisecond;
//! cut to one it is off.
//!
//! No answer when a bid would win: whether the account can pay is not checked
//! here. Nor in a round after one that nobody won, which was not recorded.

use serde::Deserialize;

/// The auction of one slot, as native's state has it.
#[derive(Clone, Debug, Deserialize)]
pub struct AuctionSeed {
    /// Number of the round: time over its length.
    pub round: u64,
    /// Length of a round, ms.
    pub round_ms: u64,
    /// Price at the start of the round, in 10^-8 HYPE.
    pub start: u64,
    /// What it was won for, if it was.
    pub end: Option<u64>,
    /// Price at the end of a round.
    pub min: u64,
    /// The next start price over what the round was won for.
    pub ratio: u64,
}

/// What native says of a bid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bid {
    /// The price is above it.
    Low,
    /// The round was won.
    Late,
}

#[derive(Debug)]
pub(crate) struct Auction {
    round: u64,
    round_ms: u64,
    /// `None`: not known.
    start: Option<u64>,
    won: bool,
    /// What it was won for; `None`: not known.
    end: Option<u64>,
    min: u64,
    ratio: u64,
    /// A bid of this block may have won.
    doubt: bool,
}

impl Auction {
    /// `None` when the numbers contradict each other.
    pub(crate) fn seed(s: &AuctionSeed) -> Option<Self> {
        (s.round_ms > 0 && s.start >= s.min).then_some(Self {
            round: s.round,
            round_ms: s.round_ms,
            start: Some(s.start),
            won: s.end.is_some(),
            end: s.end,
            min: s.min,
            ratio: s.ratio,
            doubt: false,
        })
    }

    pub(crate) fn begin(&mut self) {
        self.doubt = false;
    }

    /// The price in a block at `now_ns`; `None`: not known.
    fn price(&mut self, now_ns: u64) -> Option<u64> {
        let ms = now_ns.saturating_add(500_000) / 1_000_000;
        let round = ms / self.round_ms;
        if round != self.round {
            let next = self.round.checked_add(1) == Some(round);
            let start = self.end.and_then(|e| e.checked_mul(self.ratio));
            self.start = start.filter(|s| next && *s >= self.min);
            (self.round, self.won, self.end) = (round, false, None);
        }
        let left = u128::from(self.round_ms - ms % self.round_ms);
        let above = u128::from(self.start? - self.min) * left / u128::from(self.round_ms);
        self.min.checked_add(u64::try_from(above).ok()?)
    }

    pub(crate) fn answer(&mut self, max: u64, now_ns: u64) -> Option<Bid> {
        let price = self.price(now_ns);
        if self.doubt {
            return None;
        }
        if self.won {
            return Some(Bid::Late);
        }
        if price? > max {
            return Some(Bid::Low);
        }
        self.doubt = true;
        None
    }

    /// Native let a bid win (`won`), or said that the round was.
    pub(crate) fn learn(&mut self, won: bool, now_ns: u64) {
        let price = self.price(now_ns);
        if !self.won {
            self.won = true;
            self.end = price.filter(|_| won);
        }
    }
}
