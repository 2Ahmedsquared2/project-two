//! Where account state gets a say in an order's fate.
//!
//! The engine calls [`AccountHook::check`] for every leg that passed the
//! checks on the order alone and has taken its oid, once per
//! [`StateCheck`], in the order [`crate::account::AccountRules`] gives. It
//! calls [`AccountHook::maker_filled`] once per fill, in fill order, after
//! the taker's run.
//!
//! [`Rules`] is the engine's own hook. No rule is built yet: every check
//! passes, so an engine answers as it did without accounts.

use crate::account::{Accounts, StateCheck, UserId};
use crate::types::{Fill, OrderReq, OrderStatus};

/// An order leg about to reach the book.
#[derive(Clone, Copy, Debug)]
pub struct StateLeg<'a> {
    /// The signer.
    pub uid: UserId,
    /// Index of the asset's book in the engine.
    pub book: u32,
    /// The order.
    pub order: &'a OrderReq,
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

/// The rules the engine knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rules;

impl AccountHook for Rules {
    // One arm per rule as they are built, each rule in its own file.
    fn check(
        &mut self,
        check: StateCheck,
        _leg: &StateLeg<'_>,
        _accounts: &Accounts,
    ) -> Result<(), OrderStatus> {
        match check {
            StateCheck::OpenOrders
            | StateCheck::ReduceOnly
            | StateCheck::OiCap
            | StateCheck::SpotBalance
            | StateCheck::PerpMargin => Ok(()),
        }
    }

    fn maker_filled(&mut self, _fill: &Fill, _accounts: &mut Accounts) {}
}
