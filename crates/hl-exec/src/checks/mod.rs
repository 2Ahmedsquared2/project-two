//! Three refusals that need account state: too many open orders, open
//! interest at its cap, and spot balance.
//!
//! Every rule here was read from our node's blocks 1232430001..=1232437000
//! and the state files around them, or from Hyperliquid's public docs; none
//! is from the hl-node binary. A rule answers [`Verdict::Abstain`] wherever
//! those records do not decide: the leg is then `Unsupported`, never guessed.
//!
//! The state is block state: it is journaled per block and undone by
//! [`crate::Engine::resync`] with the books. It lives in
//! [`crate::account::Accounts`]. A rule is off until the driver turns it on,
//! and an engine with every rule off answers and allocates as it did
//! without this module.
//!
//! What only the driver knows comes in through setters: the facts of the
//! state file at load, native's fills after a correction, and the actions
//! that move funds in ways the engine does not follow.

pub mod oi_cap;
pub mod open_orders;
pub mod spot;

use std::collections::HashMap;

use crate::account::UserId;
use crate::book::Node;
use crate::engine::{Engine, Fx};
use crate::hook::{AccountHook, StateLeg};
use crate::types::{Asset, Fill, Oid, OrderStatus, RejectReason, Side, Sz, Tif};

pub use oi_cap::OiCap;
pub use open_orders::OpenOrders;
pub use spot::{Cell, Market, Mode, SpotBalances};

/// What a rule says of a leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// The rule does not stop the leg.
    Pass,
    /// Native refuses it for this reason.
    Refuse(RejectReason),
    /// Our state cannot tell.
    Abstain,
}

impl Verdict {
    /// As the hook's answer.
    ///
    /// # Errors
    /// The leg's status when it goes no further.
    pub fn status(self) -> Result<(), OrderStatus> {
        match self {
            Self::Pass => Ok(()),
            Self::Refuse(r) => Err(OrderStatus::Rejected(r)),
            Self::Abstain => Err(OrderStatus::Unsupported),
        }
    }
}

/// Order ids a refused leg spends beyond its own. Native spends two on
/// "Too many open orders" (70 of 70 legs), on "Insufficient spot balance"
/// (4,323 of 4,323) and on "Insufficient margin", and one on the open interest
/// cap (17 of 17).
#[must_use]
pub fn extra_oids(s: &OrderStatus) -> u64 {
    u64::from(matches!(
        s,
        OrderStatus::Rejected(
            RejectReason::TooManyOpenOrders
                | RejectReason::InsufficientSpotBalance
                | RejectReason::InsufficientMargin
        )
    ))
}

fn ix(i: u32) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}

/// Values by dense index with the old value of every change of a block. A
/// cell never written reads as the default.
#[derive(Clone, Debug, Default)]
pub(crate) struct Journaled<T> {
    cells: Vec<T>,
    journal: Vec<(u32, T)>,
    on: bool,
}

impl<T: Copy + Default> Journaled<T> {
    pub(crate) fn get(&self, i: u32) -> T {
        self.cells.get(ix(i)).copied().unwrap_or_default()
    }

    pub(crate) fn set(&mut self, i: u32, v: T) {
        let at = ix(i);
        if at >= self.cells.len() {
            self.cells.resize(at.saturating_add(1), T::default());
        }
        if let Some(c) = self.cells.get_mut(at) {
            if self.on {
                self.journal.push((i, *c));
            }
            *c = v;
        }
    }

    /// The cells changed in this block, each once per change.
    pub(crate) fn changed(&self) -> Vec<u32> {
        self.journal.iter().map(|e| e.0).collect()
    }

    pub(crate) fn len(&self) -> u32 {
        u32::try_from(self.cells.len()).unwrap_or(u32::MAX)
    }

    pub(crate) fn begin(&mut self) {
        self.journal.clear();
        self.on = true;
    }

    pub(crate) fn undo(&mut self) {
        while let Some((i, old)) = self.journal.pop() {
            if let Some(c) = self.cells.get_mut(ix(i)) {
                *c = old;
            }
        }
    }
}

/// The state of the three rules.
#[derive(Clone, Debug, Default)]
pub struct Checks {
    /// Too many open orders.
    pub open: OpenOrders,
    /// Open interest at its cap.
    pub cap: OiCap,
    /// Spot balance.
    pub spot: SpotBalances,
    /// Book index by asset, for fills.
    books: HashMap<Asset, u32, Fx>,
    /// A correction applied native's book and its fills were not given yet.
    fills_owed: bool,
}

impl Checks {
    fn idle(&self) -> bool {
        !(self.open.is_on() || self.spot.is_on())
    }

    /// Start a block. Fills of a corrected block that nobody gave are lost
    /// for good: balances and traded volume are then unknown.
    pub(crate) fn begin(&mut self) {
        if std::mem::take(&mut self.fills_owed) {
            self.open.lose_volume();
            self.spot.lose();
        }
        self.open.begin();
        self.spot.begin();
    }

    /// Back to the start of the block.
    pub(crate) fn undo(&mut self) {
        self.open.undo();
        self.spot.undo();
    }

    /// An order came to rest.
    pub(crate) fn rested(&mut self, book: u32, n: &Node) {
        if self.idle() {
            return;
        }
        self.open.rested(n.uid);
        self.spot.rested(book, n.uid, n.oid, n.side, n.px, n.sz);
    }

    /// An order left the book, filled or not.
    pub(crate) fn unrested(&mut self, n: &Node) {
        if self.idle() {
            return;
        }
        self.open.unrested(n.uid);
        self.spot.unrested(n.oid);
    }

    /// Native's diff set a resting order's size.
    pub(crate) fn resized(&mut self, oid: Oid, new: Sz) {
        if self.spot.is_on() {
            self.spot.resized(oid, new);
        }
    }

    /// The engine matched `f`.
    pub(crate) fn filled(&mut self, f: &Fill, taker: Option<UserId>, maker: Option<UserId>) {
        if self.idle() {
            return;
        }
        let book = self.books.get(&f.asset).copied();
        // On an outcome market the maker may rest on the partner book, at
        // its own price.
        let maker_book = self.books.get(&f.maker_asset).copied();
        let sides = [(taker, book, f.px), (maker, maker_book, f.maker_px)];
        for (uid, book, px) in sides {
            if let Some(uid) = uid {
                self.open
                    .traded(uid, book, u128::from(px.0) * u128::from(f.sz.0));
            }
        }
        self.spot.own_fill((book, maker_book), f, taker, maker);
    }

    /// Native's book replaced ours: its fills are owed.
    pub(crate) fn corrected(&mut self) {
        self.fills_owed = !self.idle();
    }

    /// One side of a fill of the corrected block, as native recorded it.
    /// `fee`: token and wei taken from the account, `None` when it cannot be
    /// read.
    #[allow(clippy::too_many_arguments)]
    pub fn native_fill(
        &mut self,
        uid: UserId,
        asset: Asset,
        side: Side,
        px: u64,
        lots: u64,
        fee: Option<(u16, i128)>,
        liquidation: bool,
    ) {
        if self.idle() {
            return;
        }
        let book = self.books.get(&asset).copied();
        self.open
            .traded(uid, book, u128::from(px) * u128::from(lots));
        self.spot
            .native_fill(uid, book, side, px, lots, fee, liquidation);
    }

    /// Native's fee for one side of a fill the engine made itself, in a block
    /// that came out equal to native's. `fee` as in [`Checks::native_fill`].
    pub fn native_fee(&mut self, uid: UserId, asset: Asset, fee: Option<(u16, i128)>) {
        if self.spot.is_on() {
            let book = self.books.get(&asset).copied();
            self.spot.native_fee(uid, book, fee);
        }
    }

    /// Native's fills of the corrected block were all given.
    pub fn fills_learned(&mut self) {
        self.fills_owed = false;
    }

    /// Too many open orders, for a leg. A post-only order that would cross
    /// is refused for that first (67,120 legs).
    #[must_use]
    pub fn open_orders(&self, leg: &StateLeg<'_>) -> Verdict {
        self.judge_open_orders(leg).unwrap_or(Verdict::Abstain)
    }

    /// [`Checks::open_orders`], with the reason of an abstention.
    ///
    /// # Errors
    /// Why the rule has no answer.
    pub fn judge_open_orders(&self, leg: &StateLeg<'_>) -> Result<Verdict, &'static str> {
        let o = leg.order;
        if o.tif == Tif::Alo && leg.crossing.is_some() {
            return Ok(Verdict::Pass);
        }
        let v = self.open.judge(leg.uid, o.tif, o.reduce_only)?;
        // Which of the two refusals one leg gets was never recorded.
        if matches!(v, Verdict::Refuse(_)) && self.spot.check(leg) != Verdict::Pass {
            return Err("open orders: at the limit and short of spot balance");
        }
        Ok(v)
    }
}

/// Counts every resting order, and its hold on a spot or outcome market.
/// Call it once: after the rules are turned on and the markets set, before
/// the first block.
pub fn load_orders<H: AccountHook>(engine: &mut Engine<H>) {
    let mut books = Vec::new();
    let mut nodes: Vec<(u32, Node)> = Vec::new();
    for (b, book) in engine.books().enumerate() {
        let b = u32::try_from(b).unwrap_or(u32::MAX);
        books.push((book.asset(), b));
        for side in [Side::Bid, Side::Ask] {
            for px in book.levels(side) {
                nodes.extend(book.queue(side, px).map(|n| (b, *n)));
            }
        }
    }
    let checks = engine.accounts_mut().checks_mut();
    checks.books.extend(books);
    for (b, n) in &nodes {
        checks.rested(*b, n);
    }
}
