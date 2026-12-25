//! Where account state gets a say in an order's fate.
//!
//! The engine calls [`AccountHook::check`] for every leg that passed the
//! checks on the order alone and has taken its oid, once per
//! [`StateCheck`], in the order [`crate::account::AccountRules`] gives. It
//! calls [`AccountHook::maker_filled`] once per fill, in fill order, after
//! the taker's run.
//!
//! [`Rules`] is the engine's own hook. Its one rule is the perp margin
//! refusal ([`crate::margin`]), and only once margin facts are loaded
//! ([`Rules::with_margin`]): without them every check passes, so an engine
//! answers as it did without accounts.

use crate::account::{Accounts, StateCheck, UserId};
use crate::margin::{Margin, MarkInput, Verdict};
use crate::types::{Asset, Fill, Oid, OrderReq, OrderStatus, Px, RejectReason, Side, Sz, Tif};

/// An order leg about to reach the book.
#[derive(Clone, Copy, Debug)]
pub struct StateLeg<'a> {
    /// The signer.
    pub uid: UserId,
    /// Index of the asset's book in the engine.
    pub book: u32,
    /// The order.
    pub order: &'a OrderReq,
    /// The book's best bid now.
    pub best_bid: Option<Px>,
    /// The book's best ask now.
    pub best_ask: Option<Px>,
}

impl StateLeg<'_> {
    /// Whether the leg would match at once.
    #[must_use]
    pub fn crosses(&self) -> bool {
        match self.order.side {
            Side::Bid => self.best_ask.is_some_and(|a| self.order.px >= a),
            Side::Ask => self.best_bid.is_some_and(|b| self.order.px <= b),
        }
    }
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

    /// New prices for an asset's mark, with its book's best bid and ask.
    fn mark(&mut self, _prices: &MarkInput, _bid: Option<Px>, _ask: Option<Px>) {}
}

/// The rules the engine knows.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    margin: Option<Box<Margin>>,
}

impl Rules {
    /// Rules that refuse perp legs for margin from `margin`'s state.
    #[must_use]
    pub fn with_margin(margin: Margin) -> Self {
        Self {
            margin: Some(Box::new(margin)),
        }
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
    fn perp_margin(&self, leg: &StateLeg<'_>) -> Result<(), OrderStatus> {
        let Some(m) = &self.margin else {
            return Ok(());
        };
        let o = leg.order;
        let crosses = leg.crosses();
        if o.tif == Tif::Alo && crosses {
            return Ok(());
        }
        match m.check(leg.uid.0, o.asset, o.side, o.px.0, o.sz.0, crosses) {
            Verdict::Pass => Ok(()),
            Verdict::Refuse => Err(OrderStatus::Rejected(RejectReason::InsufficientMargin)),
            Verdict::Abstain => Err(OrderStatus::Unsupported),
        }
    }
}

impl AccountHook for Rules {
    // One arm per rule as they are built, each rule in its own file.
    fn check(
        &mut self,
        check: StateCheck,
        leg: &StateLeg<'_>,
        _accounts: &Accounts,
    ) -> Result<(), OrderStatus> {
        match check {
            StateCheck::OpenOrders
            | StateCheck::ReduceOnly
            | StateCheck::OiCap
            | StateCheck::SpotBalance => Ok(()),
            StateCheck::PerpMargin => self.perp_margin(leg),
        }
    }

    /// Books both sides of our own fill, without the fee: native's fills
    /// replace this after the block.
    fn maker_filled(&mut self, fill: &Fill, accounts: &mut Accounts) {
        let Some(m) = &mut self.margin else {
            return;
        };
        m.traded(fill.asset, fill.px.0);
        let buys = fill.taker_side == Side::Bid;
        for (user, buy) in [(fill.taker_user, buys), (fill.maker_user, !buys)] {
            if let Some(uid) = accounts.lookup(&user) {
                m.fill(uid.0, fill.asset, buy, fill.px.0, fill.sz.0, 0);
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

    fn mark(&mut self, prices: &MarkInput, bid: Option<Px>, ask: Option<Px>) {
        if let Some(m) = &mut self.margin {
            m.mark_from(prices, bid.map(|p| p.0), ask.map(|p| p.0));
        }
    }
}
