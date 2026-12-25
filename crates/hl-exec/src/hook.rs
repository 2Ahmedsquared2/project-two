//! Where account state gets a say in an order's fate.
//!
//! The engine calls [`AccountHook::check`] for every leg that passed the
//! checks on the order alone and has taken its oid, once per
//! [`StateCheck`], in the order [`crate::account::AccountRules`] gives. It
//! calls [`AccountHook::maker_filled`] once per fill, in fill order, after
//! the taker's run.
//!
//! [`Rules`] is the engine's own hook: the three rules of [`crate::checks`]
//! and the perp margin refusal ([`crate::margin`]). Each is off until the
//! driver turns it on or loads its facts: until then every check passes, so
//! an engine answers as it did without accounts.

use crate::account::{Accounts, StateCheck, UserId};
use crate::margin::{Change, Cover, Margin, MarkInput, Verdict};
use crate::types::{Asset, Fill, Oid, OrderReq, OrderStatus, Px, RejectReason, Side, Sz, Tif};
use crate::votes::VoteInput;

/// An order leg about to reach the book.
#[derive(Clone, Copy, Debug)]
pub struct StateLeg<'a> {
    /// The signer.
    pub uid: UserId,
    /// Index of the asset's book in the engine.
    pub book: u32,
    /// The order.
    pub order: &'a OrderReq,
    /// The best price on the other side if the order would match at once.
    pub crossing: Option<Px>,
    /// Every perp position of the signer is in the account tables.
    pub positions_known: bool,
    /// An order native sends itself, a TWAP's slice, not a leg of an action.
    pub own_order: bool,
}

/// An order that came to rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rested {
    /// Its owner.
    pub uid: UserId,
    /// Its asset.
    pub asset: Asset,
    /// Its oid.
    pub oid: Oid,
    /// Its side.
    pub side: Side,
    /// Its price.
    pub px: Px,
    /// The lots it rests with.
    pub sz: Sz,
}

/// Answers the account checks. A type parameter of the engine, so the calls
/// are direct and a test can put its own answers in.
pub trait AccountHook {
    /// One check of one leg.
    ///
    /// # Errors
    /// The leg's status when it goes no further: `Rejected` where native
    /// refuses, `Unsupported` where our state cannot tell.
    fn check(
        &mut self,
        check: StateCheck,
        leg: &StateLeg<'_>,
        accounts: &Accounts,
    ) -> Result<(), OrderStatus>;

    /// The mark of a perp, when it is known.
    fn mark_price(&self, _asset: Asset) -> Option<Px> {
        None
    }

    /// How far the account's margin covers an order that matches at once.
    fn cover(&self, _uid: UserId, _order: &OrderReq) -> Cover {
        Cover::Whole
    }

    /// A resting order was filled.
    fn maker_filled(&mut self, fill: &Fill, accounts: &mut Accounts);

    /// A block starts.
    fn begin(&mut self) {}

    /// The block is undone: everything since [`AccountHook::begin`] that is
    /// an answer of ours goes.
    fn undo(&mut self) {}

    /// An order came to rest, ours or one of native's block in a correction.
    fn rested(&mut self, _order: &Rested) {}

    /// A resting order left the book for good.
    fn gone(&mut self, _oid: Oid) {}

    /// What an action that is no order does to accounts, at its place.
    fn changed(&mut self, _changes: &[Change]) {}

    /// Native sets main-dex prices at this time; [`AccountHook::mark`]
    /// follows for each.
    fn prices_at(&mut self, _now_ms: u64) {}

    /// Whether an asset's mark is made with the validators' votes.
    fn has_votes(&self, _asset: Asset) -> bool {
        false
    }

    /// A validator's price vote, with its book's best bid and ask.
    fn vote(&mut self, _voter: usize, _v: &VoteInput, _bid: Option<Px>, _ask: Option<Px>) {}

    /// After all of one validator's votes.
    fn voted(&mut self, _now_ms: u64) {}

    /// New prices for an asset's mark, with its book's best bid and ask.
    fn mark(&mut self, _prices: &MarkInput, _bid: Option<Px>, _ask: Option<Px>) {}
}

/// The rules the engine knows, and how often each had no answer.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    margin: Option<Box<Margin>>,
    abstained: Vec<(&'static str, u64)>,
}

impl Rules {
    /// Rules that refuse perp legs for margin from `margin`'s state.
    #[must_use]
    pub fn with_margin(margin: Margin) -> Self {
        Self {
            margin: Some(Box::new(margin)),
            abstained: Vec::new(),
        }
    }

    /// Legs left without an answer so far, by reason. A block that is
    /// undone keeps its counts.
    #[must_use]
    pub fn abstained(&self) -> &[(&'static str, u64)] {
        &self.abstained
    }

    /// The order holds collateral that the account's free margin does not
    /// cover, or may not.
    fn short_of_margin(&self, leg: &StateLeg<'_>, accounts: &Accounts) -> bool {
        let Some((token, need)) = accounts.checks().spot.holds_collateral(leg) else {
            return false;
        };
        let Some(margin) = self.margin.as_ref() else {
            return false;
        };
        let c = accounts.checks().spot.cell(leg.uid, token);
        let spot = c.total.saturating_sub(c.hold).saturating_sub(c.owed);
        let free = margin.free_with(leg.uid.0, u32::from(token), spot);
        // Spot wei of a collateral token are hundredths of a micro-dollar.
        free.is_none_or(|f| f.saturating_mul(100) < need)
    }

    /// The margin state, when loaded.
    #[must_use]
    pub fn margin(&self) -> Option<&Margin> {
        self.margin.as_deref()
    }

    /// The margin state for the driver's corrections.
    pub fn margin_mut(&mut self) -> Option<&mut Margin> {
        self.margin.as_deref_mut()
    }

    /// Recorded: a post-only leg that would cross is answered "Post only
    /// ..." also where margin would refuse it (72,209 legs in mainnet blocks
    /// 1232430001..=1232433000), so that check, which the engine makes after
    /// this one, wins. A leg that matches at once is measured as one lot.
    fn perp_margin(&mut self, leg: &StateLeg<'_>) -> Result<(), OrderStatus> {
        let Some(m) = &self.margin else {
            return Ok(());
        };
        let o = leg.order;
        let crosses = leg.crossing.is_some();
        if o.tif == Tif::Alo && crosses {
            return Ok(());
        }
        match m.check(leg.uid.0, o.asset, o.side, o.px.0, o.sz.0, crosses) {
            Verdict::Pass => Ok(()),
            Verdict::Refuse => Err(OrderStatus::Rejected(RejectReason::InsufficientMargin)),
            Verdict::Abstain => {
                let why = m.why(leg.uid.0);
                Err(self.abstain(why))
            }
        }
    }

    fn abstain(&mut self, why: &'static str) -> OrderStatus {
        match self.abstained.iter_mut().find(|(k, _)| *k == why) {
            Some((_, n)) => *n += 1,
            None => self.abstained.push((why, 1)),
        }
        OrderStatus::Unsupported
    }
}

impl AccountHook for Rules {
    fn mark_price(&self, asset: Asset) -> Option<Px> {
        self.margin.as_ref()?.known_mark(asset).map(Px)
    }

    fn cover(&self, uid: UserId, o: &OrderReq) -> Cover {
        self.margin.as_ref().map_or(Cover::Whole, |m| {
            m.cover(uid.0, o.asset, o.side, o.px.0, o.sz.0)
        })
    }

    // One arm per rule as they are built, each rule in its own file.
    fn check(
        &mut self,
        check: StateCheck,
        leg: &StateLeg<'_>,
        accounts: &Accounts,
    ) -> Result<(), OrderStatus> {
        let checks = accounts.checks();
        // The rules were read from the legs of actions only.
        if leg.own_order {
            return Ok(());
        }
        let judged = match check {
            StateCheck::OpenOrders => checks.judge_open_orders(leg),
            StateCheck::OiCap => checks.cap.judge_leg(leg, accounts),
            StateCheck::SpotBalance => match checks.spot.judge(leg) {
                Ok(crate::checks::Verdict::Pass) if self.short_of_margin(leg, accounts) => {
                    Err("spot: collateral that the margin may need")
                }
                judged => judged,
            },
            StateCheck::ReduceOnly => return Ok(()),
            StateCheck::PerpMargin => return self.perp_margin(leg),
        };
        match judged {
            Ok(v) => v.status(),
            Err(why) => Err(self.abstain(why)),
        }
    }

    /// Books both sides of our own fill, without the fee: native's fills
    /// replace this after the block.
    fn maker_filled(&mut self, fill: &Fill, accounts: &mut Accounts) {
        let taker = accounts.lookup(&fill.taker_user);
        let maker = accounts.lookup(&fill.maker_user);
        accounts.checks_mut().filled(fill, taker, maker);
        let Some(m) = &mut self.margin else {
            return;
        };
        m.traded(fill.asset, fill.px.0);
        if fill.maker_asset != fill.asset {
            m.traded(fill.maker_asset, fill.maker_px.0);
        }
        let sides = [
            (taker, fill.asset, fill.taker_side, fill.px),
            (maker, fill.maker_asset, fill.maker_side(), fill.maker_px),
        ];
        for (uid, asset, side, px) in sides {
            if let Some(uid) = uid {
                m.fill(uid.0, asset, side == Side::Bid, px.0, fill.sz.0, 0);
            }
        }
    }

    fn begin(&mut self) {
        if let Some(m) = &mut self.margin {
            m.begin();
        }
    }

    fn undo(&mut self) {
        if let Some(m) = &mut self.margin {
            m.undo();
        }
    }

    fn rested(&mut self, o: &Rested) {
        if let Some(m) = &mut self.margin {
            m.rested(o.uid.0, o.asset, o.oid.0, o.side, o.px.0, o.sz.0);
        }
    }

    fn gone(&mut self, oid: Oid) {
        if let Some(m) = &mut self.margin {
            m.gone(oid.0);
        }
    }

    fn changed(&mut self, changes: &[Change]) {
        if let Some(m) = &mut self.margin {
            for c in changes {
                m.act(c);
            }
        }
    }

    fn prices_at(&mut self, now_ms: u64) {
        if let Some(m) = &mut self.margin {
            m.prices_at(now_ms);
        }
    }

    fn has_votes(&self, asset: Asset) -> bool {
        self.margin.as_ref().is_some_and(|m| m.has_votes(asset))
    }

    fn vote(&mut self, voter: usize, v: &VoteInput, bid: Option<Px>, ask: Option<Px>) {
        if let Some(m) = &mut self.margin {
            m.vote(voter, v, bid.map(|p| p.0), ask.map(|p| p.0));
        }
    }

    fn voted(&mut self, now_ms: u64) {
        if let Some(m) = &mut self.margin {
            m.voted(now_ms);
        }
    }

    fn mark(&mut self, prices: &MarkInput, bid: Option<Px>, ask: Option<Px>) {
        if let Some(m) = &mut self.margin {
            m.mark_from(prices, bid.map(|p| p.0), ask.map(|p| p.0));
        }
    }
}
