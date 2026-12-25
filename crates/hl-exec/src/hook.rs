//! Where account state gets a say in an order's fate.
//!
//! The engine calls [`AccountHook::check`] for every leg that passed the
//! checks on the order alone and has taken its oid, once per
//! [`StateCheck`], in the order [`crate::account::AccountRules`] gives. It
//! calls [`AccountHook::maker_filled`] once per fill, in fill order, after
//! the taker's run.
//!
//! [`Rules`] is the engine's own hook. Three rules are built, in
//! [`crate::checks`], and each is off until the driver turns it on: until
//! then every check passes, so an engine answers as it did without accounts.

use crate::account::{Accounts, StateCheck, UserId};
use crate::types::{Fill, OrderReq, OrderStatus, Px};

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
}

/// The rules the engine knows, and how often each had no answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    abstained: Vec<(&'static str, u64)>,
}

impl Rules {
    /// Legs left without an answer so far, by reason. A block that is
    /// undone keeps its counts.
    #[must_use]
    pub fn abstained(&self) -> &[(&'static str, u64)] {
        &self.abstained
    }
}

impl AccountHook for Rules {
    // One arm per rule as they are built, each rule in its own file.
    fn check(
        &mut self,
        check: StateCheck,
        leg: &StateLeg<'_>,
        accounts: &Accounts,
    ) -> Result<(), OrderStatus> {
        let checks = accounts.checks();
        // The three rules were read from the legs of actions only.
        if leg.own_order {
            return Ok(());
        }
        let judged = match check {
            StateCheck::OpenOrders => checks.judge_open_orders(leg),
            StateCheck::OiCap => checks.cap.judge_leg(leg, accounts),
            StateCheck::SpotBalance => checks.spot.judge(leg),
            StateCheck::ReduceOnly | StateCheck::PerpMargin => return Ok(()),
        };
        match judged {
            Ok(v) => v.status(),
            Err(why) => {
                match self.abstained.iter_mut().find(|(k, _)| *k == why) {
                    Some((_, n)) => *n += 1,
                    None => self.abstained.push((why, 1)),
                }
                Err(OrderStatus::Unsupported)
            }
        }
    }

    fn maker_filled(&mut self, fill: &Fill, accounts: &mut Accounts) {
        let taker = accounts.lookup(&fill.taker_user);
        let maker = accounts.lookup(&fill.maker_user);
        accounts.checks_mut().filled(fill, taker, maker);
    }
}
