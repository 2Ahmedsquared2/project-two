//! "Too many open orders".
//!
//! An account may hold `min(1000 + volume / 5,000,000 USDC, 5000)` open
//! orders (Hyperliquid's docs). The volume is native's scaled volume `S.s`,
//! in cents, summed over every clearinghouse and spot: the four accounts at
//! their limit in blocks 1232430001..=1232437000 were refused at exactly
//! that number and accepted one below (11,115 refusals).
//!
//! Only a post-only leg is refused here; the refusal spends two order ids.
//! What the records leave open is an abstention:
//!
//! - an order that is not post-only at the limit (8 legs, none with an
//!   answer of its own);
//! - whether trigger orders that wait count: every refused account had
//!   none, so a leg is answered only when the answer is the same with and
//!   without them. Our number of them is an upper bound;
//! - the limit after the account traded: the volume rises with fills by a
//!   factor the records do not pin down (1 for most accounts, 0.1 for some,
//!   up to 4.2), so the limit is kept as two bounds, the upper one 8 times
//!   the traded notional and 100,000 USDC above the start;
//! - an account seen above its limit (one holds 5,349 orders against a
//!   limit of 2,104; why it may is not known);
//! - a reduce-only leg with 1000 or more open orders (the docs refuse it,
//!   the records neither confirm nor refute).

use super::{ix, Journaled, Verdict};
use crate::account::UserId;
use crate::types::{RejectReason, Tif};

/// Open orders every account may hold.
const BASE: u64 = 1000;
/// Cents of volume that add one order.
const STEP_CENTS: u64 = 500_000_000;
/// The most any account may hold. From the docs only: no account came near.
const MOST: u64 = 5000;
/// The upper bound's factor on traded notional, and its slack in cents.
const VOLUME_FACTOR: u64 = 8;
const VOLUME_SLACK: u64 = 10_000_000;

/// The limit at a volume in cents.
#[must_use]
pub fn limit(volume_cents: u64) -> u64 {
    (BASE + volume_cents / STEP_CENTS).min(MOST)
}

/// Block state of one account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Count {
    /// Orders resting in the books.
    resting: u32,
    /// Notional traded since the load, in cents, one cent up per fill.
    traded_cents: u64,
    /// Seen above its limit.
    over: bool,
}

/// What the state file says of one account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Facts {
    volume_cents: u64,
    /// At most this many trigger orders wait.
    triggers: u32,
    /// The state file was read for this account: no volume means none.
    tracked: bool,
}

/// The rule's state.
#[derive(Clone, Debug, Default)]
pub struct OpenOrders {
    on: bool,
    counts: Journaled<Count>,
    facts: Vec<Facts>,
    /// Per book, ticks times lots in one cent; 0 where it is not known.
    per_cent: Vec<u128>,
    /// Fills were lost: nobody's traded volume is known.
    volume_lost: bool,
}

impl OpenOrders {
    /// Turns the rule on.
    pub fn enable(&mut self) {
        self.on = true;
    }

    /// Whether the rule is on.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.on
    }

    fn facts_mut(&mut self, uid: UserId) -> Option<&mut Facts> {
        let at = ix(uid.0);
        if uid == UserId::NONE {
            return None;
        }
        if at >= self.facts.len() {
            self.facts.resize(at.saturating_add(1), Facts::default());
        }
        self.facts.get_mut(at)
    }

    fn facts(&self, uid: UserId) -> Facts {
        self.facts.get(ix(uid.0)).copied().unwrap_or_default()
    }

    /// The state file holds this account; `volume_cents` is its scaled
    /// volume there (0 without one).
    pub fn track(&mut self, uid: UserId, volume_cents: u64) {
        if let Some(f) = self.facts_mut(uid) {
            f.tracked = true;
            f.volume_cents = volume_cents;
        }
    }

    /// `n` more trigger orders of the account may wait.
    pub fn add_triggers(&mut self, uid: UserId, n: u32) {
        if let Some(f) = self.facts_mut(uid) {
            f.triggers = f.triggers.saturating_add(n);
        }
    }

    /// How many ticks times lots of `book` are one cent.
    pub fn set_per_cent(&mut self, book: u32, per_cent: u128) {
        let at = ix(book);
        if at >= self.per_cent.len() {
            self.per_cent.resize(at.saturating_add(1), 0);
        }
        if let Some(p) = self.per_cent.get_mut(at) {
            *p = per_cent;
        }
    }

    /// After the load: an account above its limit already is marked so.
    /// Returns how many are.
    pub fn mark_over(&mut self) -> u32 {
        let mut n = 0;
        for i in 0..self.counts.len() {
            let c = self.counts.get(i);
            let f = self.facts(UserId(i));
            let held = u64::from(c.resting) + u64::from(f.triggers);
            if !c.over && held > limit(f.volume_cents) {
                self.counts.set(i, Count { over: true, ..c });
                n += 1;
            }
        }
        n
    }

    /// Orders of the account resting in the books.
    #[must_use]
    pub fn resting(&self, uid: UserId) -> u32 {
        self.counts.get(uid.0).resting
    }

    /// The account's limit: at least, and at most where that is known.
    #[must_use]
    pub fn bounds(&self, uid: UserId) -> (u64, Option<u64>) {
        let f = self.facts(uid);
        let low = limit(f.volume_cents);
        if !f.tracked || self.volume_lost {
            return (low, None);
        }
        let traded = self.counts.get(uid.0).traded_cents;
        let most = traded
            .saturating_mul(VOLUME_FACTOR)
            .saturating_add(VOLUME_SLACK)
            .saturating_add(f.volume_cents);
        (low, Some(limit(most)))
    }

    pub(crate) fn begin(&mut self) {
        self.counts.begin();
    }

    pub(crate) fn undo(&mut self) {
        self.counts.undo();
    }

    pub(crate) fn lose_volume(&mut self) {
        self.volume_lost = self.on;
    }

    pub(crate) fn rested(&mut self, uid: UserId) {
        if !self.on || uid == UserId::NONE {
            return;
        }
        let mut c = self.counts.get(uid.0);
        c.resting = c.resting.saturating_add(1);
        let above = |most| u64::from(c.resting) > most;
        c.over |= self.bounds(uid).1.is_some_and(above);
        self.counts.set(uid.0, c);
    }

    pub(crate) fn unrested(&mut self, uid: UserId) {
        if !self.on || uid == UserId::NONE {
            return;
        }
        let mut c = self.counts.get(uid.0);
        c.resting = c.resting.saturating_sub(1);
        self.counts.set(uid.0, c);
    }

    /// The account traded `notional` ticks times lots on `book`.
    pub(crate) fn traded(&mut self, uid: UserId, book: Option<u32>, notional: u128) {
        if !self.on || uid == UserId::NONE {
            return;
        }
        let per_cent = book.and_then(|b| self.per_cent.get(ix(b)).copied());
        let cents = match per_cent {
            Some(p) if p > 0 => u64::try_from(notional / p).unwrap_or(u64::MAX),
            _ => u64::MAX,
        };
        let mut c = self.counts.get(uid.0);
        c.traded_cents = c.traded_cents.saturating_add(cents).saturating_add(1);
        self.counts.set(uid.0, c);
    }

    /// The rule for one leg of `uid`, the old order of a modify already
    /// taken off. A post-only leg that would cross is not for this rule.
    #[must_use]
    pub fn check(&self, uid: UserId, tif: Tif, reduce_only: bool) -> Verdict {
        let judged = self.judge(uid, tif, reduce_only);
        judged.unwrap_or(Verdict::Abstain)
    }

    /// [`OpenOrders::check`], with the reason of an abstention.
    ///
    /// # Errors
    /// Why the rule has no answer.
    pub fn judge(&self, uid: UserId, tif: Tif, reduce_only: bool) -> Result<Verdict, &'static str> {
        if !self.on {
            return Ok(Verdict::Pass);
        }
        let c = self.counts.get(uid.0);
        let resting = u64::from(c.resting);
        let with_triggers = resting + u64::from(self.facts(uid).triggers);
        let (low, most) = self.bounds(uid);
        if c.over || most.is_some_and(|m| resting > m) {
            return Err("open orders: account seen above its limit");
        }
        if reduce_only || tif == Tif::Trigger {
            return if with_triggers < BASE {
                Ok(Verdict::Pass)
            } else {
                Err("open orders: reduce-only with 1000 or more open")
            };
        }
        if with_triggers < low {
            return Ok(Verdict::Pass);
        }
        if tif != Tif::Alo {
            return Err("open orders: not post-only at the limit");
        }
        match most {
            Some(m) if resting >= m => Ok(Verdict::Refuse(RejectReason::TooManyOpenOrders)),
            _ => Err("open orders: limit or count not certain"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const U: UserId = UserId(3);

    fn rule(volume_cents: u64, resting: u32) -> OpenOrders {
        let mut r = OpenOrders::default();
        r.enable();
        r.track(U, volume_cents);
        r.set_per_cent(0, 10_000);
        for _ in 0..resting {
            r.rested(U);
        }
        r
    }

    const REFUSED: Verdict = Verdict::Refuse(RejectReason::TooManyOpenOrders);

    #[test]
    fn the_limit_is_a_thousand_plus_one_per_five_million_dollars_up_to_five_thousand() {
        assert_eq!(limit(0), 1000);
        assert_eq!(limit(499_999_999), 1000);
        assert_eq!(limit(500_000_000), 1001);
        // The four accounts at their limit: 3820, 1414, 1350, 1322.
        assert_eq!(limit(2820 * 500_000_000 + 7), 3820);
        assert_eq!(limit(u64::MAX), 5000);
    }

    #[test]
    fn a_post_only_leg_is_refused_at_the_limit_and_passes_one_below() {
        let volume = 414 * 500_000_000;
        assert_eq!(rule(volume, 1413).check(U, Tif::Alo, false), Verdict::Pass);
        assert_eq!(rule(volume, 1414).check(U, Tif::Alo, false), REFUSED);
    }

    #[test]
    fn off_it_passes_everything() {
        let mut r = OpenOrders::default();
        for _ in 0..2000 {
            r.rested(U);
        }
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Pass);
        assert_eq!(r.resting(U), 0);
    }

    #[test]
    fn an_order_that_is_not_post_only_has_no_answer_at_the_limit() {
        let r = rule(0, 1000);
        assert_eq!(r.check(U, Tif::Gtc, false), Verdict::Abstain);
        assert_eq!(r.check(U, Tif::Ioc, false), Verdict::Abstain);
        assert_eq!(rule(0, 999).check(U, Tif::Gtc, false), Verdict::Pass);
    }

    #[test]
    fn triggers_that_may_count_leave_no_answer_between_the_two_counts() {
        let mut r = rule(0, 990);
        r.add_triggers(U, 10);
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
        let mut r = rule(0, 990);
        r.add_triggers(U, 9);
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Pass);
        // Refused without counting them, so refused with them too.
        let mut r = rule(0, 1000);
        r.add_triggers(U, 5);
        assert_eq!(r.check(U, Tif::Alo, false), REFUSED);
    }

    #[test]
    fn a_reduce_only_leg_has_no_answer_from_a_thousand_orders_on() {
        let volume = 10 * 500_000_000;
        assert_eq!(rule(volume, 999).check(U, Tif::Gtc, true), Verdict::Pass);
        assert_eq!(
            rule(volume, 1000).check(U, Tif::Gtc, true),
            Verdict::Abstain
        );
    }

    #[test]
    fn after_a_fill_the_limit_is_two_bounds() {
        // 1000 at the start, and 4,999,000 USDC short of the next order.
        let mut r = rule(100_000, 1000);
        assert_eq!(r.check(U, Tif::Alo, false), REFUSED);
        // 700,000 USDC traded: eight times that may have crossed the step.
        r.traded(U, Some(0), 700_000 * 100 * 10_000);
        assert_eq!(r.bounds(U), (1000, Some(1001)));
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
        r.rested(U);
        assert_eq!(r.check(U, Tif::Alo, false), REFUSED);
    }

    #[test]
    fn a_fill_on_a_book_without_a_cent_size_leaves_only_the_docs_cap() {
        let mut r = rule(0, 1000);
        r.traded(U, Some(7), 1);
        assert_eq!(r.bounds(U), (1000, Some(5000)));
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
    }

    #[test]
    fn an_account_not_in_the_state_file_is_never_refused() {
        let mut r = OpenOrders::default();
        r.enable();
        for _ in 0..999 {
            r.rested(U);
        }
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Pass);
        for _ in 0..5000 {
            r.rested(U);
        }
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
    }

    #[test]
    fn an_account_above_its_limit_has_no_answer_from_then_on() {
        let mut r = rule(0, 1000);
        r.rested(U);
        for _ in 0..500 {
            r.unrested(U);
        }
        assert_eq!(r.resting(U), 501);
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
    }

    #[test]
    fn at_the_load_triggers_count_toward_being_above_the_limit() {
        let mut r = rule(0, 600);
        r.add_triggers(U, 401);
        assert_eq!(r.mark_over(), 1);
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
        let mut r = rule(0, 600);
        r.add_triggers(U, 400);
        assert_eq!(r.mark_over(), 0);
    }

    #[test]
    fn lost_fills_leave_no_upper_bound() {
        let mut r = rule(0, 1000);
        r.lose_volume();
        assert_eq!(r.bounds(U), (1000, None));
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Abstain);
        assert_eq!(rule(0, 999).check(U, Tif::Alo, false), Verdict::Pass);
    }

    #[test]
    fn undo_puts_the_block_s_counts_back() {
        let mut r = rule(0, 999);
        r.begin();
        r.rested(U);
        r.traded(U, Some(0), 5);
        assert_eq!(r.check(U, Tif::Alo, false), REFUSED);
        r.undo();
        assert_eq!(r.resting(U), 999);
        assert_eq!(r.bounds(U), (1000, Some(1000)));
        assert_eq!(r.check(U, Tif::Alo, false), Verdict::Pass);
    }
}
