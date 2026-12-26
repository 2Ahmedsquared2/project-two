//! Account state: per-user balances, perp positions, spot cells and per-asset
//! numbers, with a per-block journal so [`crate::Engine::resync`] can undo
//! them with the books.
//!
//! Storage only. No rule reads these tables yet, so an engine answers
//! exactly as it did without them.
//!
//! - Users and assets are dense vectors indexed by [`UserId`] and
//!   [`AssetIx`]. An id is given at first sight of an address and never taken
//!   back, also when the block that created it is undone: a user nobody
//!   wrote to is [`AcctMode::Unknown`], the same as no user.
//! - Positions and spot cells live in slabs with a free list and one hash map
//!   from key to slot. The free lists are stacks, as in [`crate::book`], so
//!   undoing a block hands back the exact slots.
//! - The journal holds the old value of a cell at its first change in a
//!   block; a cell changed a thousand times costs one entry. Changes made
//!   before the first [`Accounts::begin`] are the load and are not journaled.
//!
//! Units are integers: USDC in micro-USDC (`i64`), sizes in lots, notional
//! in ticks times lots, spot amounts in the token's wei. Every add is
//! checked; an overflow is [`AcctError::Overflow`], never a wrap.

use std::collections::HashMap;
use std::fmt::Debug;
use std::hash::{BuildHasherDefault, Hash};

use crate::engine::FxHasher;
use crate::types::User;

type Fx = BuildHasherDefault<FxHasher>;

/// "No slot", and the stamp of a free slab cell.
const NIL: u32 = u32::MAX;

/// A user's dense id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(pub u32);

impl UserId {
    /// Nobody: never given to an address.
    pub const NONE: Self = Self(NIL);
}

/// A perp asset's dense index (the engine's book index).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct AssetIx(pub u16);

/// A spot token's index in `spotMeta.tokens`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TokenIx(pub u16);

/// Room to reserve before anything allocates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AccountCapacity {
    /// Users.
    pub users: usize,
    /// (user, perp asset) positions.
    pub positions: usize,
    /// (user, token) spot cells.
    pub spot_cells: usize,
}

impl Default for AccountCapacity {
    fn default() -> Self {
        Self {
            users: 1 << 16,
            positions: 1 << 17,
            spot_cells: 1 << 16,
        }
    }
}

/// A reduce-only order larger than the position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RoOversize {
    /// Cut to the position's size.
    #[default]
    Clip,
    /// Refused.
    Refuse,
}

/// The price the 95 % band is measured from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BandRef {
    /// The oracle price.
    #[default]
    Oracle,
    /// The mark price.
    Mark,
}

/// What counts as one abstraction operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AbsCount {
    /// One per action.
    #[default]
    PerAction,
    /// One per order leg.
    PerLeg,
    /// One per leg that moves collateral between spot and perp.
    PerCollateralMove,
}

/// A per-leg check that needs account state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateCheck {
    /// Too many open orders.
    OpenOrders,
    /// Reduce-only would increase the position.
    ReduceOnly,
    /// Open interest at its cap.
    OiCap,
    /// Spot balance.
    SpotBalance,
    /// Perp margin.
    PerpMargin,
}

/// The rules we could only guess, one value each, so a replay can run a
/// window under every candidate and count wrong answers. Nothing reads them
/// yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AccountRules {
    /// The order the state checks run in for one leg.
    pub check_order: [StateCheck; 5],
    /// See [`RoOversize`].
    pub ro_oversize: RoOversize,
    /// See [`BandRef`].
    pub band_ref: BandRef,
    /// See [`AbsCount`].
    pub abs_count: AbsCount,
}

impl Default for AccountRules {
    fn default() -> Self {
        Self {
            check_order: [
                StateCheck::OpenOrders,
                StateCheck::ReduceOnly,
                StateCheck::OiCap,
                StateCheck::SpotBalance,
                StateCheck::PerpMargin,
            ],
            ro_oversize: RoOversize::default(),
            band_ref: BandRef::default(),
            abs_count: AbsCount::default(),
        }
    }
}

/// Why an account operation was refused. The tables are unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AcctError {
    /// The result does not fit its type.
    Overflow,
    /// No such user id.
    UnknownUser,
    /// The slot is not a live cell.
    UnknownSlot,
    /// A table is at `u32::MAX - 1` entries.
    Full,
}

/// How a user's collateral is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AcctMode {
    /// Not loaded, or lost in a resync: no check can answer for this user.
    #[default]
    Unknown,
    /// Separate spot and perp balances.
    Standard,
    /// Unified account.
    Unified,
    /// Portfolio margin.
    PortfolioMargin,
    /// Dex abstraction.
    DexAbstraction,
}

/// One user: the fields every order leg reads, in one cache line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserAcct {
    /// Cross balance, micro-USDC.
    pub perp_usdc: i64,
    /// Volume traded since the address began, micro-USDC.
    pub cum_vlm: u64,
    /// Resting orders, all assets.
    pub open_orders: u32,
    /// Resting trigger orders.
    pub open_triggers: u32,
    /// Abstraction operations on day `abs_day`.
    pub abs_ops: u32,
    /// Days since 1970 that `abs_ops` belongs to.
    pub abs_day: u32,
    /// Taker fee, parts per million of notional.
    pub fee_taker_ppm: i32,
    /// Maker fee, parts per million; can be negative.
    pub fee_maker_ppm: i32,
    /// See [`AcctMode`].
    pub mode: AcctMode,
    positions_head: u32,
    stamp: u32,
}

impl Default for UserAcct {
    fn default() -> Self {
        Self {
            perp_usdc: 0,
            cum_vlm: 0,
            open_orders: 0,
            open_triggers: 0,
            abs_ops: 0,
            abs_day: 0,
            fee_taker_ppm: 0,
            fee_maker_ppm: 0,
            mode: AcctMode::Unknown,
            positions_head: NIL,
            stamp: 0,
        }
    }
}

/// One user's position and resting-order totals on one perp asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// Signed notional of the open lots, ticks times lots.
    pub entry_ntl: i128,
    /// Notional of the resting bids that are not reduce-only.
    pub open_bid_ntl: u128,
    /// Notional of the resting asks that are not reduce-only.
    pub open_ask_ntl: u128,
    /// Size in lots; long above 0.
    pub szi: i64,
    /// Isolated margin, micro-USDC.
    pub iso_usdc: i64,
    /// Lots of resting reduce-only bids.
    pub ro_bid: u64,
    /// Lots of resting reduce-only asks.
    pub ro_ask: u64,
    /// Lots of resting bids that are not reduce-only.
    pub open_bid: u64,
    /// Lots of resting asks that are not reduce-only.
    pub open_ask: u64,
    /// The user's leverage here; 0 = the asset's default, never set.
    pub leverage: u8,
    /// Cross (the default) or isolated.
    pub is_cross: bool,
    asset: AssetIx,
    user: UserId,
    next_of_user: u32,
    stamp: u32,
}

impl Position {
    fn fresh(user: UserId, asset: AssetIx, next_of_user: u32) -> Self {
        Self {
            entry_ntl: 0,
            open_bid_ntl: 0,
            open_ask_ntl: 0,
            szi: 0,
            iso_usdc: 0,
            ro_bid: 0,
            ro_ask: 0,
            open_bid: 0,
            open_ask: 0,
            leverage: 0,
            is_cross: true,
            asset,
            user,
            next_of_user,
            stamp: 0,
        }
    }

    /// The owner.
    #[must_use]
    pub fn user(&self) -> UserId {
        self.user
    }

    /// The asset.
    #[must_use]
    pub fn asset(&self) -> AssetIx {
        self.asset
    }

    /// Flat, nothing resting, no margin held and no setting of its own:
    /// nothing would be lost by freeing the slot.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.szi == 0
            && self.ro_bid == 0
            && self.ro_ask == 0
            && self.open_bid == 0
            && self.open_ask == 0
            && self.iso_usdc == 0
            && self.leverage == 0
            && self.is_cross
    }
}

/// One user's balance of one spot token. Free balance is `total - hold`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpotCell {
    /// Balance in the token's wei.
    pub total: u64,
    /// Held by resting orders; at most `total`.
    pub hold: u64,
    user: UserId,
    stamp: u32,
    token: TokenIx,
}

impl SpotCell {
    /// The owner.
    #[must_use]
    pub fn user(&self) -> UserId {
        self.user
    }

    /// The token.
    #[must_use]
    pub fn token(&self) -> TokenIx {
        self.token
    }
}

/// One perp asset's numbers that move with blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssetState {
    /// Mark price, ticks.
    pub mark_px: u64,
    /// Oracle price, ticks.
    pub oracle_px: u64,
    /// Sum of all long sizes, lots.
    pub open_interest: u64,
    /// Open-interest cap in micro-USDC; 0 = none.
    pub oi_cap_ntl: u64,
    /// Open interest is at its cap.
    pub at_cap: bool,
    stamp: u32,
}

/// One margin tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MarginTier {
    /// Notional the tier starts at, micro-USDC.
    pub lower_bound: u64,
    /// Deduction that keeps maintenance margin continuous, micro-USDC.
    pub maint_deduction: u64,
    /// Largest leverage in the tier.
    pub max_lev: u8,
}

/// One perp asset's settings: written at load, not journaled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AssetInfo {
    /// Margin tiers; the first `n_tiers` are used.
    pub tiers: [MarginTier; 8],
    /// Tiers in use.
    pub n_tiers: u8,
    /// Largest leverage.
    pub max_leverage: u8,
    /// Only isolated margin.
    pub only_isolated: bool,
    /// Strict isolated margin.
    pub strict_isolated: bool,
    /// Collateral token.
    pub collateral: TokenIx,
}

trait Stamped: Copy {
    fn stamp(&self) -> u32;
    fn set_stamp(&mut self, s: u32);
}

trait Keyed: Stamped {
    type Key: Copy + Eq + Hash + Debug;
    fn key(&self) -> Self::Key;
}

macro_rules! stamped {
    ($($t:ty),*) => {$(
        impl Stamped for $t {
            fn stamp(&self) -> u32 {
                self.stamp
            }
            fn set_stamp(&mut self, s: u32) {
                self.stamp = s;
            }
        }
    )*};
}
stamped!(UserAcct, Position, SpotCell, AssetState);

impl Keyed for Position {
    type Key = (UserId, AssetIx);
    fn key(&self) -> Self::Key {
        (self.user, self.asset)
    }
}

impl Keyed for SpotCell {
    type Key = (UserId, TokenIx);
    fn key(&self) -> Self::Key {
        (self.user, self.token)
    }
}

fn ix(i: u32) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}

/// The next block's stamp. Stamps of live cells are below the current one,
/// so a cell is journaled once per block; when the counter runs out every
/// stamp starts again from 0.
fn next_epoch<T: Stamped>(epoch: u32, cells: &mut [T]) -> u32 {
    if epoch < NIL - 1 {
        return epoch + 1;
    }
    for c in cells.iter_mut().filter(|c| c.stamp() != NIL) {
        c.set_stamp(0);
    }
    1
}

/// A dense table whose cells are never freed.
#[derive(Clone, Debug)]
struct Dense<T> {
    cells: Vec<T>,
    journal: Vec<(u32, T)>,
    epoch: u32,
    on: bool,
}

impl<T: Stamped> Dense<T> {
    fn with_capacity(cells: usize, journal: usize) -> Self {
        Self {
            cells: Vec::with_capacity(cells),
            journal: Vec::with_capacity(journal),
            epoch: 1,
            on: false,
        }
    }

    fn get(&self, i: u32) -> Option<&T> {
        self.cells.get(ix(i))
    }

    /// The cell for writing; its old value is journaled first.
    fn get_mut(&mut self, i: u32) -> Option<&mut T> {
        let c = self.cells.get_mut(ix(i))?;
        if self.on && c.stamp() != self.epoch {
            self.journal.push((i, *c));
            c.set_stamp(self.epoch);
        }
        Some(c)
    }

    fn begin(&mut self) {
        self.journal.clear();
        self.on = true;
        self.epoch = next_epoch(self.epoch, &mut self.cells);
    }

    fn undo(&mut self) {
        while let Some((i, old)) = self.journal.pop() {
            if let Some(c) = self.cells.get_mut(ix(i)) {
                *c = old;
            }
        }
        self.epoch = next_epoch(self.epoch, &mut self.cells);
    }
}

#[derive(Clone, Copy, Debug)]
enum SlabUndo<T> {
    /// The cell's value before its first change in the block.
    Cell(u32, T),
    /// The slot was taken; `grew` when the slab got longer for it.
    Taken { slot: u32, grew: bool },
    /// The slot was freed and held this.
    Freed(u32, T),
}

/// Cells found by key, in slots that are reused after a free.
#[derive(Clone, Debug)]
struct Slab<T: Keyed> {
    cells: Vec<T>,
    free: Vec<u32>,
    index: HashMap<T::Key, u32, Fx>,
    journal: Vec<SlabUndo<T>>,
    epoch: u32,
    on: bool,
}

impl<T: Keyed> Slab<T> {
    fn with_capacity(cells: usize, journal: usize) -> Self {
        Self {
            cells: Vec::with_capacity(cells),
            free: Vec::with_capacity(cells),
            index: HashMap::with_capacity_and_hasher(cells, Fx::default()),
            journal: Vec::with_capacity(journal),
            epoch: 1,
            on: false,
        }
    }

    fn find(&self, key: &T::Key) -> Option<u32> {
        self.index.get(key).copied()
    }

    fn get(&self, slot: u32) -> Option<&T> {
        self.cells.get(ix(slot)).filter(|c| c.stamp() != NIL)
    }

    /// The live cell for writing; its old value is journaled first.
    fn get_mut(&mut self, slot: u32) -> Option<&mut T> {
        let c = self.cells.get_mut(ix(slot)).filter(|c| c.stamp() != NIL)?;
        if self.on && c.stamp() != self.epoch {
            self.journal.push(SlabUndo::Cell(slot, *c));
            c.set_stamp(self.epoch);
        }
        Some(c)
    }

    /// Put `v` in a slot; the caller has checked that its key is new.
    fn insert(&mut self, mut v: T) -> Result<u32, AcctError> {
        // Born in this block: undoing the block drops the cell, so its
        // changes need no entry of their own.
        v.set_stamp(if self.on { self.epoch } else { 0 });
        let reused = self.free.pop();
        let slot = match reused {
            Some(s) => s,
            None => u32::try_from(self.cells.len())
                .ok()
                .filter(|&s| s != NIL)
                .ok_or(AcctError::Full)?,
        };
        match self.cells.get_mut(ix(slot)) {
            Some(c) => *c = v,
            None => self.cells.push(v),
        }
        self.index.insert(v.key(), slot);
        if self.on {
            self.journal.push(SlabUndo::Taken {
                slot,
                grew: reused.is_none(),
            });
        }
        Ok(slot)
    }

    fn remove(&mut self, slot: u32) -> Option<T> {
        let c = self.cells.get_mut(ix(slot)).filter(|c| c.stamp() != NIL)?;
        let old = *c;
        c.set_stamp(NIL);
        self.index.remove(&old.key());
        self.free.push(slot);
        if self.on {
            self.journal.push(SlabUndo::Freed(slot, old));
        }
        Some(old)
    }

    fn begin(&mut self) {
        self.journal.clear();
        self.on = true;
        self.epoch = next_epoch(self.epoch, &mut self.cells);
    }

    /// Newest first, so every push and pop of the free list is reversed and
    /// each cell is back in the slot it had.
    fn undo(&mut self) {
        while let Some(u) = self.journal.pop() {
            match u {
                SlabUndo::Cell(slot, old) => {
                    if let Some(c) = self.cells.get_mut(ix(slot)) {
                        *c = old;
                    }
                }
                SlabUndo::Taken { slot, grew } => {
                    if let Some(c) = self.cells.get_mut(ix(slot)) {
                        self.index.remove(&c.key());
                        c.set_stamp(NIL);
                    }
                    if grew {
                        // The newest slot: everything after it is undone.
                        self.cells.pop();
                    } else {
                        self.free.push(slot);
                    }
                }
                SlabUndo::Freed(slot, old) => {
                    let back = self.free.pop();
                    debug_assert_eq!(back, Some(slot));
                    if let Some(c) = self.cells.get_mut(ix(slot)) {
                        *c = old;
                    }
                    self.index.insert(old.key(), slot);
                }
            }
        }
        self.epoch = next_epoch(self.epoch, &mut self.cells);
    }

    /// The index names exactly the live cells, and every other slot is on
    /// the free list.
    fn consistent(&self) -> bool {
        let live = self.cells.iter().filter(|c| c.stamp() != NIL).count();
        live == self.index.len()
            && live + self.free.len() == self.cells.len()
            && self
                .index
                .iter()
                .all(|(k, &s)| self.get(s).is_some_and(|c| c.key() == *k))
            && self
                .free
                .iter()
                .all(|&s| self.cells.get(ix(s)).is_some_and(|c| c.stamp() == NIL))
    }
}

/// Every account table of one engine.
#[derive(Clone, Debug)]
pub struct Accounts {
    ids: HashMap<User, u32, Fx>,
    users: Dense<UserAcct>,
    positions: Slab<Position>,
    spot: Slab<SpotCell>,
    assets: Dense<AssetState>,
    info: Vec<AssetInfo>,
    checks: crate::checks::Checks,
}

impl Accounts {
    /// Empty tables with room for `cap`, `assets` perp assets and `journal`
    /// changed cells per table per block before anything allocates.
    #[must_use]
    pub fn with_capacity(cap: AccountCapacity, assets: usize, journal: usize) -> Self {
        let n = assets.min(usize::from(u16::MAX));
        let mut st = Dense::with_capacity(n, journal.min(n));
        st.cells.resize(n, AssetState::default());
        Self {
            ids: HashMap::with_capacity_and_hasher(cap.users, Fx::default()),
            users: Dense::with_capacity(cap.users, journal),
            positions: Slab::with_capacity(cap.positions, journal),
            spot: Slab::with_capacity(cap.spot_cells, journal),
            assets: st,
            info: vec![AssetInfo::default(); n],
            checks: crate::checks::Checks::default(),
        }
    }

    /// The state of the rules in [`crate::checks`].
    #[must_use]
    pub fn checks(&self) -> &crate::checks::Checks {
        &self.checks
    }

    /// The state of the rules in [`crate::checks`], for writing.
    pub fn checks_mut(&mut self) -> &mut crate::checks::Checks {
        &mut self.checks
    }

    /// Start a block: forget the journal. Every change from here on can be
    /// undone until the next `begin`.
    pub fn begin(&mut self) {
        self.users.begin();
        self.positions.begin();
        self.spot.begin();
        self.assets.begin();
        self.checks.begin();
    }

    /// Put every cell, slot and free list back where the block started.
    pub fn undo(&mut self) {
        self.users.undo();
        self.positions.undo();
        self.spot.undo();
        self.assets.undo();
        self.checks.undo();
    }

    /// Journal entries of the current block, all tables.
    #[must_use]
    pub fn journal_len(&self) -> usize {
        self.users.journal.len()
            + self.positions.journal.len()
            + self.spot.journal.len()
            + self.assets.journal.len()
    }

    /// The id of an address, given now if it is new.
    ///
    /// # Errors
    /// [`AcctError::Full`] at `u32::MAX - 1` users.
    pub fn user_id(&mut self, addr: User) -> Result<UserId, AcctError> {
        if let Some(&id) = self.ids.get(&addr) {
            return Ok(UserId(id));
        }
        let id = u32::try_from(self.users.cells.len())
            .ok()
            .filter(|&i| i != NIL)
            .ok_or(AcctError::Full)?;
        self.users.cells.push(UserAcct::default());
        self.ids.insert(addr, id);
        Ok(UserId(id))
    }

    /// The id of an address already seen.
    #[must_use]
    pub fn lookup(&self, addr: &User) -> Option<UserId> {
        self.ids.get(addr).copied().map(UserId)
    }

    /// Users seen.
    #[must_use]
    pub fn user_count(&self) -> usize {
        self.users.cells.len()
    }

    /// A user.
    #[must_use]
    pub fn user(&self, id: UserId) -> Option<&UserAcct> {
        self.users.get(id.0)
    }

    /// A user, for writing.
    pub fn user_mut(&mut self, id: UserId) -> Option<&mut UserAcct> {
        self.users.get_mut(id.0)
    }

    /// Add to a user's cross balance (micro-USDC). Returns the new balance.
    ///
    /// # Errors
    /// Unknown user, or the sum does not fit `i64`.
    pub fn add_usdc(&mut self, id: UserId, delta: i64) -> Result<i64, AcctError> {
        let cur = self.user(id).ok_or(AcctError::UnknownUser)?.perp_usdc;
        let new = cur.checked_add(delta).ok_or(AcctError::Overflow)?;
        if let Some(u) = self.user_mut(id) {
            u.perp_usdc = new;
        }
        Ok(new)
    }

    /// Mark a user's state as not native's any more (unknown id: no-op).
    pub fn mark_unknown(&mut self, id: UserId) {
        if let Some(u) = self.user_mut(id) {
            u.mode = AcctMode::Unknown;
        }
    }

    /// The slot of a user's position on an asset.
    #[must_use]
    pub fn position_slot(&self, user: UserId, asset: AssetIx) -> Option<u32> {
        self.positions.find(&(user, asset))
    }

    /// A live position.
    #[must_use]
    pub fn position(&self, slot: u32) -> Option<&Position> {
        self.positions.get(slot)
    }

    /// A live position, for writing.
    pub fn position_mut(&mut self, slot: u32) -> Option<&mut Position> {
        self.positions.get_mut(slot)
    }

    /// Live positions.
    #[must_use]
    pub fn position_count(&self) -> usize {
        self.positions.index.len()
    }

    /// A user's positions, newest first.
    pub fn positions_of(&self, user: UserId) -> impl Iterator<Item = (u32, &Position)> + '_ {
        let mut cur = self.user(user).map_or(NIL, |u| u.positions_head);
        std::iter::from_fn(move || {
            let p = self.positions.get(cur)?;
            let slot = cur;
            cur = p.next_of_user;
            Some((slot, p))
        })
    }

    /// The slot of a user's position on an asset, taken now if there is none.
    ///
    /// # Errors
    /// Unknown user, or the slab is full.
    pub fn open_position(&mut self, user: UserId, asset: AssetIx) -> Result<u32, AcctError> {
        if let Some(s) = self.positions.find(&(user, asset)) {
            return Ok(s);
        }
        let head = self
            .user(user)
            .ok_or(AcctError::UnknownUser)?
            .positions_head;
        let slot = self.positions.insert(Position::fresh(user, asset, head))?;
        if let Some(u) = self.user_mut(user) {
            u.positions_head = slot;
        }
        Ok(slot)
    }

    /// Add lots to a position's size. Returns the new size.
    ///
    /// # Errors
    /// The slot is not live, or the sum does not fit `i64`.
    pub fn add_szi(&mut self, slot: u32, delta: i64) -> Result<i64, AcctError> {
        let cur = self.position(slot).ok_or(AcctError::UnknownSlot)?.szi;
        let new = cur.checked_add(delta).ok_or(AcctError::Overflow)?;
        if let Some(p) = self.position_mut(slot) {
            p.szi = new;
        }
        Ok(new)
    }

    /// Free a position's slot if it is idle ([`Position::is_idle`]), so the
    /// slab does not grow with users who once traded. Returns whether it was
    /// freed.
    pub fn release_position(&mut self, slot: u32) -> bool {
        let Some(&p) = self.positions.get(slot).filter(|p| p.is_idle()) else {
            return false;
        };
        // Take it out of its owner's list. Users hold few positions, so the
        // walk to the one before it is short.
        let mut cur = self.user(p.user).map_or(NIL, |u| u.positions_head);
        if cur == slot {
            if let Some(u) = self.user_mut(p.user) {
                u.positions_head = p.next_of_user;
            }
        } else {
            while let Some(next) = self.positions.get(cur).map(|c| c.next_of_user) {
                if next == slot {
                    if let Some(c) = self.positions.get_mut(cur) {
                        c.next_of_user = p.next_of_user;
                    }
                    break;
                }
                cur = next;
            }
        }
        self.positions.remove(slot).is_some()
    }

    /// The slot of a user's cell for a token.
    #[must_use]
    pub fn spot_slot(&self, user: UserId, token: TokenIx) -> Option<u32> {
        self.spot.find(&(user, token))
    }

    /// A live spot cell.
    #[must_use]
    pub fn spot(&self, slot: u32) -> Option<&SpotCell> {
        self.spot.get(slot)
    }

    /// A live spot cell, for writing.
    pub fn spot_mut(&mut self, slot: u32) -> Option<&mut SpotCell> {
        self.spot.get_mut(slot)
    }

    /// Live spot cells.
    #[must_use]
    pub fn spot_count(&self) -> usize {
        self.spot.index.len()
    }

    /// The slot of a user's cell for a token, taken now if there is none.
    ///
    /// # Errors
    /// Unknown user, or the slab is full.
    pub fn open_spot(&mut self, user: UserId, token: TokenIx) -> Result<u32, AcctError> {
        if let Some(s) = self.spot.find(&(user, token)) {
            return Ok(s);
        }
        self.user(user).ok_or(AcctError::UnknownUser)?;
        self.spot.insert(SpotCell {
            total: 0,
            hold: 0,
            user,
            stamp: 0,
            token,
        })
    }

    /// Add wei to a cell's balance. Returns the new balance.
    ///
    /// # Errors
    /// The slot is not live, or the sum does not fit `u64`.
    pub fn credit_spot(&mut self, slot: u32, amount: u64) -> Result<u64, AcctError> {
        let cur = self.spot(slot).ok_or(AcctError::UnknownSlot)?.total;
        let new = cur.checked_add(amount).ok_or(AcctError::Overflow)?;
        if let Some(c) = self.spot_mut(slot) {
            c.total = new;
        }
        Ok(new)
    }

    /// Take wei from a cell's balance. Returns the new balance.
    ///
    /// # Errors
    /// The slot is not live, or the balance would fall below its hold.
    pub fn debit_spot(&mut self, slot: u32, amount: u64) -> Result<u64, AcctError> {
        let c = self.spot(slot).ok_or(AcctError::UnknownSlot)?;
        let new = c.total.checked_sub(amount).filter(|&n| n >= c.hold);
        let new = new.ok_or(AcctError::Overflow)?;
        if let Some(c) = self.spot_mut(slot) {
            c.total = new;
        }
        Ok(new)
    }

    /// Free a spot cell's slot if it holds nothing. Returns whether it was
    /// freed.
    pub fn release_spot(&mut self, slot: u32) -> bool {
        let empty = |c: &SpotCell| c.total == 0 && c.hold == 0;
        self.spot.get(slot).is_some_and(empty) && self.spot.remove(slot).is_some()
    }

    /// An asset's moving numbers.
    #[must_use]
    pub fn asset(&self, a: AssetIx) -> Option<&AssetState> {
        self.assets.get(u32::from(a.0))
    }

    /// An asset's moving numbers, for writing.
    pub fn asset_mut(&mut self, a: AssetIx) -> Option<&mut AssetState> {
        self.assets.get_mut(u32::from(a.0))
    }

    /// An asset's settings.
    #[must_use]
    pub fn asset_info(&self, a: AssetIx) -> Option<&AssetInfo> {
        self.info.get(usize::from(a.0))
    }

    /// Set an asset's settings at load (unknown asset: no-op). Not journaled.
    pub fn set_asset_info(&mut self, a: AssetIx, info: AssetInfo) {
        if let Some(i) = self.info.get_mut(usize::from(a.0)) {
            *i = info;
        }
    }

    /// The slabs are consistent, every position is on its owner's list
    /// exactly once, and no spot hold exceeds its balance.
    #[must_use]
    pub fn check_invariants(&self) -> bool {
        if !self.positions.consistent() || !self.spot.consistent() {
            return false;
        }
        let mut listed = 0usize;
        for id in 0..self.users.cells.len() {
            let Ok(id) = u32::try_from(id) else {
                return false;
            };
            let mut walked = 0usize;
            for (slot, p) in self.positions_of(UserId(id)) {
                walked += 1;
                let named = self.positions.find(&p.key()) == Some(slot);
                if p.user != UserId(id) || !named || walked > self.positions.index.len() {
                    return false;
                }
            }
            listed += walked;
        }
        listed == self.positions.index.len()
            && self
                .spot
                .cells
                .iter()
                .all(|c| c.stamp == NIL || c.hold <= c.total)
            && self.ids.len() == self.users.cells.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_is_journaled_again_after_the_block_counter_starts_over() {
        let mut a = Accounts::with_capacity(AccountCapacity::default(), 1, 8);
        let Ok(u) = a.user_id(User([1; 20])) else {
            panic!("no user id");
        };
        let Ok(p) = a.open_position(u, AssetIx(0)) else {
            panic!("no slot");
        };
        let Ok(gone) = a.open_position(u, AssetIx(1)) else {
            panic!("no slot");
        };
        assert!(a.release_position(gone));
        a.begin();
        assert_eq!(a.add_szi(p, 1), Ok(1));
        // The last block before the counter runs out, then the first after.
        a.users.epoch = NIL - 2;
        a.positions.epoch = NIL - 2;
        a.begin();
        assert_eq!(a.positions.epoch, NIL - 1);
        assert_eq!(a.add_szi(p, 1), Ok(2));
        a.begin();
        assert_eq!(a.positions.epoch, 1);
        assert_eq!(a.add_szi(p, 1), Ok(3));
        assert_eq!(a.journal_len(), 1);
        a.undo();
        assert_eq!(a.position(p).map(|p| p.szi), Some(2));
        assert!(a.position(gone).is_none(), "a free slot stays free");
        assert!(a.check_invariants());
    }
}
