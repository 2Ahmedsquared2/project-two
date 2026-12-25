//! "Cannot increase position when open interest is at cap" and "Cannot flip
//! position when open interest is at cap".
//!
//! On an asset whose open interest is at its cap, an IOC order that would
//! match is refused unless it only reduces the account's position: it is an
//! increase with no position or one on the same side, a flip when it is
//! larger than a position on the other side. The refusal spends one order
//! id. From blocks 1232430001..=1232437000: 366 and 171 refusals, 266 of 267
//! predicted in the 4,000 blocks kept for the test, none wrongly.
//!
//! Native answers "Order could not immediately match" and its price band
//! before this rule, so the rule sits where the order would match. A
//! post-only order is not refused when it is placed: it rests.
//!
//! No answer (abstention):
//!
//! - a GTC order that does not reduce (2 refused and 3 accepted);
//! - a reduce-only order that would not reduce;
//! - an account whose positions are not known;
//! - an order far from the book: native's band around its reference price is
//!   not modelled, and a leg outside it gets that refusal instead.
//!
//! Which assets are at the cap is a set of native's state
//! (`assets_at_open_interest_cap`): how an asset enters or leaves it is not
//! known, and it did not change in the recorded blocks.

use super::{ix, Verdict};
use crate::account::{Accounts, AssetIx};
use crate::hook::StateLeg;
use crate::types::{Px, RejectReason, Side, Tif};

/// The assets at their cap.
#[derive(Clone, Debug, Default)]
pub struct OiCap {
    /// By book.
    at_cap: Vec<bool>,
}

/// Whether `px` is more than a quarter away from the price it would match
/// at. Native's band is wider (its text names a percentage of two digits),
/// so a leg this close is not refused for it.
fn far(px: Px, best: Px) -> bool {
    px.0.abs_diff(best.0) > best.0 / 4
}

impl OiCap {
    /// Says whether `book`'s asset is at its cap.
    pub fn set(&mut self, book: u32, at_cap: bool) {
        let at = ix(book);
        if at >= self.at_cap.len() {
            self.at_cap.resize(at.saturating_add(1), false);
        }
        if let Some(c) = self.at_cap.get_mut(at) {
            *c = at_cap;
        }
    }

    /// Whether `book`'s asset is at its cap.
    #[must_use]
    pub fn is_at_cap(&self, book: u32) -> bool {
        self.at_cap.get(ix(book)).copied().unwrap_or(false)
    }

    /// The rule for one leg; `position` is the account's size on the asset in
    /// lots, long above 0, `None` when it is not known.
    #[must_use]
    pub fn check(&self, leg: &StateLeg<'_>, position: Option<i64>) -> Verdict {
        self.judge(leg, position).unwrap_or(Verdict::Abstain)
    }

    /// [`OiCap::check`], with the reason of an abstention.
    ///
    /// # Errors
    /// Why the rule has no answer.
    pub fn judge(
        &self,
        leg: &StateLeg<'_>,
        position: Option<i64>,
    ) -> Result<Verdict, &'static str> {
        let o = leg.order;
        if !self.is_at_cap(leg.book) {
            return Ok(Verdict::Pass);
        }
        if o.tif == Tif::Alo && !o.reduce_only {
            return Ok(Verdict::Pass);
        }
        let Some(position) = position else {
            return Err("cap: positions not known");
        };
        let other_side = match o.side {
            Side::Bid => position < 0,
            Side::Ask => position > 0,
        };
        if other_side && o.sz.0 <= position.unsigned_abs() {
            return Ok(Verdict::Pass);
        }
        if o.reduce_only {
            return Err("cap: reduce-only that would not reduce");
        }
        match (o.tif, leg.crossing) {
            (Tif::Alo, _) | (Tif::Ioc, None) => Ok(Verdict::Pass),
            (Tif::Ioc, Some(best)) if far(o.px, best) => Err("cap: price far from the book"),
            (Tif::Ioc, Some(_)) if other_side => Ok(Verdict::Refuse(RejectReason::OiCapFlip)),
            (Tif::Ioc, Some(_)) => Ok(Verdict::Refuse(RejectReason::OiCapIncrease)),
            _ => Err("cap: not IOC and does not reduce"),
        }
    }

    /// [`OiCap::judge`] with the position read from `accounts`.
    ///
    /// # Errors
    /// Why the rule has no answer.
    pub fn judge_leg(
        &self,
        leg: &StateLeg<'_>,
        accounts: &Accounts,
    ) -> Result<Verdict, &'static str> {
        if !self.is_at_cap(leg.book) {
            return Ok(Verdict::Pass);
        }
        let asset = u16::try_from(leg.book).ok().map(AssetIx);
        let size = |a| {
            let slot = accounts.position_slot(leg.uid, a);
            slot.and_then(|s| accounts.position(s)).map_or(0, |p| p.szi)
        };
        let position = asset.filter(|_| leg.positions_known).map(size);
        self.judge(leg, position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::UserId;
    use crate::types::{OrderReq, Sz};

    const INCREASE: Verdict = Verdict::Refuse(RejectReason::OiCapIncrease);
    const FLIP: Verdict = Verdict::Refuse(RejectReason::OiCapFlip);

    fn order(side: Side, sz: u64, tif: Tif) -> OrderReq {
        OrderReq {
            asset: 5,
            side,
            px: Px(100),
            sz: Sz(sz),
            reduce_only: false,
            tif,
            cloid: None,
            priority: 0,
            pre_reject: None,
            oid_hint: None,
        }
    }

    /// The verdict on book 2, which is at its cap, with the best price on
    /// the other side at `best`.
    fn verdict(o: &OrderReq, best: Option<u64>, position: Option<i64>) -> Verdict {
        let mut cap = OiCap::default();
        cap.set(2, true);
        let leg = StateLeg {
            uid: UserId(0),
            book: 2,
            order: o,
            crossing: best.map(Px),
            positions_known: position.is_some(),
            own_order: false,
        };
        cap.check(&leg, position)
    }

    #[test]
    fn a_taker_with_no_position_or_one_on_its_side_cannot_increase() {
        let buy = order(Side::Bid, 5, Tif::Ioc);
        assert_eq!(verdict(&buy, Some(100), Some(0)), INCREASE);
        assert_eq!(verdict(&buy, Some(100), Some(7)), INCREASE);
        let sell = order(Side::Ask, 5, Tif::Ioc);
        assert_eq!(verdict(&sell, Some(100), Some(-7)), INCREASE);
    }

    #[test]
    fn a_taker_larger_than_its_position_on_the_other_side_cannot_flip() {
        let buy = order(Side::Bid, 5, Tif::Ioc);
        assert_eq!(verdict(&buy, Some(100), Some(-4)), FLIP);
        let sell = order(Side::Ask, 5, Tif::Ioc);
        assert_eq!(verdict(&sell, Some(100), Some(4)), FLIP);
    }

    #[test]
    fn an_order_that_only_reduces_passes() {
        let buy = order(Side::Bid, 5, Tif::Ioc);
        assert_eq!(verdict(&buy, Some(100), Some(-5)), Verdict::Pass);
        assert_eq!(verdict(&buy, Some(100), Some(-9)), Verdict::Pass);
        let gtc = order(Side::Ask, 5, Tif::Gtc);
        assert_eq!(verdict(&gtc, Some(100), Some(5)), Verdict::Pass);
    }

    #[test]
    fn an_asset_not_at_its_cap_passes() {
        let buy = order(Side::Bid, 5, Tif::Ioc);
        let leg = StateLeg {
            uid: UserId(0),
            book: 3,
            order: &buy,
            crossing: Some(Px(100)),
            positions_known: false,
            own_order: false,
        };
        let mut cap = OiCap::default();
        cap.set(2, true);
        assert_eq!(cap.check(&leg, None), Verdict::Pass);
        assert_eq!(OiCap::default().check(&leg, Some(0)), Verdict::Pass);
    }

    #[test]
    fn a_taker_with_nothing_to_match_is_left_to_that_refusal() {
        let buy = order(Side::Bid, 5, Tif::Ioc);
        assert_eq!(verdict(&buy, None, Some(0)), Verdict::Pass);
    }

    #[test]
    fn a_post_only_order_rests() {
        let alo = order(Side::Bid, 5, Tif::Alo);
        assert_eq!(verdict(&alo, None, Some(0)), Verdict::Pass);
        assert_eq!(verdict(&alo, None, None), Verdict::Pass);
    }

    #[test]
    fn what_the_records_do_not_decide_has_no_answer() {
        let gtc = order(Side::Bid, 5, Tif::Gtc);
        assert_eq!(verdict(&gtc, Some(100), Some(0)), Verdict::Abstain);
        assert_eq!(verdict(&gtc, None, Some(0)), Verdict::Abstain);
        let unknown = order(Side::Bid, 5, Tif::Ioc);
        assert_eq!(verdict(&unknown, Some(100), None), Verdict::Abstain);
        let reduce_only = OrderReq {
            reduce_only: true,
            ..order(Side::Bid, 5, Tif::Ioc)
        };
        assert_eq!(verdict(&reduce_only, Some(100), Some(-4)), Verdict::Abstain);
        assert_eq!(verdict(&reduce_only, Some(100), Some(-5)), Verdict::Pass);
    }

    #[test]
    fn a_price_far_from_the_book_has_no_answer() {
        let buy = OrderReq {
            px: Px(126),
            ..order(Side::Bid, 5, Tif::Ioc)
        };
        assert_eq!(verdict(&buy, Some(100), Some(0)), Verdict::Abstain);
        let near = OrderReq { px: Px(125), ..buy };
        assert_eq!(verdict(&near, Some(100), Some(0)), INCREASE);
        let sell = OrderReq {
            px: Px(74),
            ..order(Side::Ask, 5, Tif::Ioc)
        };
        assert_eq!(verdict(&sell, Some(100), Some(0)), Verdict::Abstain);
    }
}
