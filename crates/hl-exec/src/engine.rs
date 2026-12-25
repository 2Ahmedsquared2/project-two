//! The engine: every asset's book, the oid and cloid indexes, the oid
//! counter, and `execute_block`.
//!
//! Rules applied, and where each comes from (nothing here is from the
//! hl-node binary):
//!
//! - `execute_block` runs actions in the order given, legs of an action in
//!   array order. Native does not run a block in file order: inside each
//!   signed-action bundle it runs actions that send no GTC/IOC leg first, then
//!   cancels, then the rest (`execute_block_bundled`; `ACTION_ORDERING` 1 and
//!   2.2). A replay of a real block must use `execute_block_bundled`; file
//!   order is right only for a block whose bundles already sit in that order.
//! - every order leg that reaches the book logic takes the next oid, also
//!   when it is then rejected as an ALO that would cross or an IOC that found
//!   nothing (sample: oid gap of exactly 1 per such reject). A leg rejected by
//!   the driver before that (tick size) takes none (sample: gap 0).
//! - ALO: rejected if it would cross (best bid/ask reported), else rests,
//!   in front of younger lower-priority ALOs when the action carries a
//!   priority fee (`ACTION_ORDERING` 3.3; [`Book::priority_anchor`]).
//! - GTC / IOC: match best price first, FIFO, at the resting price
//!   (`ACTION_ORDERING` 3.5 INFERENCE); GTC rests the remainder, IOC drops it
//!   and is rejected when nothing filled (native "Order could not
//!   immediately match against any resting orders").
//! - self-trade: a resting order of the same user, or of another child vault
//!   of the same parent, is removed instead of filled. An IOC that then
//!   matches nothing takes a second oid.
//! - minimum value (only where the driver set it, [`Engine::set_min_value`]):
//!   a GTC or ALO that would rest and is worth less is refused after it took
//!   its oid. A crossing ALO is refused for crossing first. A GTC or IOC that
//!   fills at once and is worth little is `Undecided`, never refused.
//! - cancel / cancelByCloid: the order must rest on that asset and belong to
//!   the user.
//! - modify: target missing -> rejected, nothing placed, no oid (sample:
//!   "Cannot modify canceled or filled order", gap 0). A new order that fails
//!   the static checks -> rejected, the old order keeps its place, no oid.
//!   Else the old order is removed and the new one placed with a new oid; when
//!   the placing fails the old order stays removed. Native draws the same line
//!   (532,496 refused modify legs in mainnet blocks
//!   1256340000..=1256359999): see `Engine::modify`.
//! - perp margin, only once margin facts are loaded ([`crate::margin`], a fit
//!   to recorded blocks): a leg over the account's margin is refused after
//!   it took its oid and spends one more; the post-only crossing, an IOC
//!   with nothing to match, a reduce-only order with nothing to reduce and
//!   the minimum value are answered first. Where the rule cannot tell, the
//!   leg is `Unsupported`.
//! - outcome markets, only where the driver paired the two books
//!   ([`Engine::set_pair`]): the two coins of an outcome match each other.
//!   See `Engine::place_paired` for the rules and what they rest on.
//! - spot balances, reduce-only orders, open-order limits and trigger orders
//!   that wait, only once the driver loaded what they rest on
//!   ([`crate::checks`]); else `Unsupported`.
//! - trigger orders that fire at new prices, only those the driver described
//!   ([`Engine::set_fire`]); see [`crate::Fire`].
//! - NOT modelled (the block cannot count): non-trading actions, which the
//!   driver answers, and what native does at block boundaries (expiry,
//!   liquidation, trailing stops, funding).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::account::{AccountCapacity, AccountRules, Accounts, AssetIx, StateCheck, UserId};
use crate::book::{crosses, Book, BookError, NewOrder, OwnerTag, Restored, Taker};
use crate::hook::{AccountHook, Rested, Rules, StateLeg};
use crate::margin::{Change, Cover, MarkInput, MARK_SCALE};
use crate::reduce_only::ReduceOnly;
use crate::types::{
    ActionResponse, Asset, BlockOutcome, BookDiff, CancelReq, Capacity, Cloid, DiffKind, Fill,
    Fire, MinValue, ModifyReq, Oid, OrderRef, OrderReq, OrderStatus, PairRule, Px, RejectReason,
    RestingOrder, Side, Sz, Tif, Undecided, User, UserAction,
};
use crate::votes::VoteInput;
use crate::waiting::{Waiting, WaitingOrders};

/// A small multiplicative hasher (`FxHash` constant): deterministic and fast
/// for integer keys. Not DoS-resistant; keys come from consensus data.
#[derive(Clone, Copy, Default)]
pub struct FxHasher(u64);

const K: u64 = 0x517c_c1b7_2722_0a95;

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        // Fixed-size reads: a copy of a length known only at run time is a
        // call to memcpy, three of them for one 20-byte address.
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        if let Ok(four) = rest.try_into() {
            self.write_u64(u64::from(u32::from_le_bytes(four)));
        } else if !rest.is_empty() {
            let mut b = [0u8; 8];
            b[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(b));
        }
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(K);
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }
    fn write_u128(&mut self, i: u128) {
        // Truncations are intended: the two halves.
        self.write_u64((i & u128::from(u64::MAX)).try_into().unwrap_or(0));
        self.write_u64((i >> 64).try_into().unwrap_or(0));
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(u64::try_from(i).unwrap_or(u64::MAX));
    }
}

pub(crate) type Fx = BuildHasherDefault<FxHasher>;

/// Engine settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    /// Self-trade prevention (default on).
    pub stp: bool,
    /// ALO priority tail window in ms (docs: 400). 0 disables priority placement.
    pub alo_priority_window_ms: u64,
    /// Room reserved for the account tables.
    pub accounts: AccountCapacity,
    /// The account rules we could only guess. Nothing reads them yet.
    pub rules: AccountRules,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            stp: true,
            alo_priority_window_ms: 400,
            accounts: AccountCapacity::default(),
            rules: AccountRules::default(),
        }
    }
}

/// Why a snapshot could not be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// An order on an asset not in the table.
    UnknownAsset(Asset),
    /// An oid listed twice.
    DuplicateOid(Oid),
    /// A book operation failed (zero size, crossed, overflow).
    Book(Oid, BookError),
    /// The oid to assign next is at or below a resting oid (`resting` is the
    /// largest): the engine would reach it and refuse valid orders.
    NextOidTooLow {
        /// The oid counter the snapshot asks for.
        next: Oid,
        /// The largest resting oid.
        resting: Oid,
    },
}

/// Why [`Engine::resync`] could not apply a native diff (the `usize` is its
/// index). The engine is then back at the start of the block; see there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResyncError {
    /// The diff's asset is not in the table.
    UnknownAsset(usize, Asset),
    /// A `New` for an oid that already rests.
    DuplicateOid(usize, Oid),
    /// A `New` with the largest possible oid: none is left to assign next.
    NoOidLeft(usize, Oid),
    /// An `Update` / `Remove` for an oid that does not rest.
    UnknownOid(usize, Oid),
    /// An `Update` to size 0 (a full fill) whose `Remove` does not follow in
    /// the same block.
    FilledNotRemoved(usize, Oid),
    /// A book operation failed, or the diff's `orig`, price, side or user is
    /// not the resting order's: our book had already drifted from native's.
    Book(usize, Oid, BookError),
}

/// The execution engine. `H` answers the account checks; every caller but a
/// test wants the default.
#[derive(Clone, Debug)]
pub struct Engine<H = Rules> {
    books: Vec<Book>,
    by_asset: HashMap<Asset, u32, Fx>,
    oids: HashMap<Oid, (u32, u32), Fx>,
    /// Per book, as native's `books[].cloid_tracker`: (book, user, cloid)
    /// to the newest live order placed with that cloid. Native accepts a
    /// new order reusing a live cloid; the older order stays on the book,
    /// unreachable by cloid.
    cloids: HashMap<CloidKey, Oid, Fx>,
    /// Every change to `cloids` this block, with the value it replaced, so
    /// `resync` restores the index exactly (an overwritten entry included).
    cloid_journal: Vec<(CloidKey, Option<Oid>)>,
    next_oid: u64,
    /// Orders loaded or resynced in with no known priority (ranked as 0).
    priority_unknown: u64,
    block_start_oid: u64,
    config: EngineConfig,
    /// Per book. Not block state: `resync` leaves it alone.
    min_value: Vec<Option<MinValue>>,
    /// Per book, from [`UserAction::ReferencePrices`]. Not block state either.
    clear_sz: Vec<Option<Sz>>,
    /// Block state: journaled, undone by `resync` with the books.
    accounts: Accounts,
    ro: ReduceOnly,
    waiting: WaitingOrders,
    /// Scratch: the waiting orders that new prices fire.
    firing: Vec<(Asset, Oid)>,
    /// Waiting orders that fired in this block and were refused.
    refused: Vec<Oid>,
    /// The leg being placed is an order native sends itself (a TWAP slice).
    own_order: bool,
    families: Vec<Vec<User>>,
    hook: H,
    /// The leg being placed is refused for another reason further on, which
    /// native gives before the margin refusal.
    refused_later: bool,
    out: BlockOutcome,
    touched: Vec<u32>,
    touched_mark: Vec<bool>,
    /// Per book: the book it matches with, for the two coins of an outcome.
    /// Not block state.
    pairs: Vec<Option<(u32, PairRule)>>,
    /// The resting orders the leg being placed could match on a pair of
    /// books, in priority order. Reused: no allocation per leg.
    cands: Vec<Cand>,
}

type CloidKey = (u32, User, Cloid);

/// A resting order a leg on a pair of books could match.
#[derive(Clone, Copy, Debug)]
struct Cand {
    /// It rests on the partner book.
    partner: bool,
    slot: u32,
    /// Its price in the taker's book.
    px: Px,
    sz: u64,
    /// It is the taker's own.
    own: bool,
    /// How much of it the taker takes.
    take: u64,
}

/// The signer of an action, with its account id looked up once per action.
/// No id only when the user table is full.
#[derive(Clone, Copy, Debug)]
struct Signer {
    user: User,
    uid: Option<UserId>,
}

/// Why an order leg does not reach a book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotAdmitted {
    /// A static check failed: native spends no oid and changes nothing.
    Refused(RejectReason),
    /// Not modelled; native may well accept it.
    Unsupported,
}

fn ix(b: u32) -> usize {
    usize::try_from(b).unwrap_or(usize::MAX)
}

/// Native in-block class of an action: 0 sends no GTC/IOC leg, 1 cancel,
/// 2 sends a GTC, IOC or other (trigger) leg, money, or a builder dex's prices.
fn exec_class(a: &UserAction<'_>) -> u8 {
    let taker = |t: Tif| !matches!(t, Tif::Alo);
    match *a {
        UserAction::Cancel { .. } => 1,
        UserAction::Slice { .. } => 2,
        UserAction::Order { orders, .. } | UserAction::Group { orders, .. } => {
            u8::from(orders.iter().any(|o| taker(o.tif))) * 2
        }
        UserAction::Modify { modifies, .. } => {
            u8::from(modifies.iter().any(|m| taker(m.order.tif))) * 2
        }
        UserAction::SpendOids { taker, .. } => u8::from(taker) * 2,
        // Recorded: 11 of 11 accounts that close a position and send in one
        // bundle what it freed could, with the closing order in this class.
        UserAction::Accounts { changes, .. } => {
            let sends = |c: &Change| matches!(c, Change::Send(..) | Change::Create(..));
            u8::from(changes.iter().any(sends)) * 2
        }
        // A builder dex's prices, recorded: 149 of 149 orders they fired
        // stand in native's diffs where this class puts them, 114 of them
        // where no other class would.
        UserAction::ReferencePrices(_, marks) => u8::from(marks.iter().any(|m| !m.main)) * 2,
        UserAction::PriceVotes { .. } | UserAction::Noop | UserAction::Unsupported(_) => 0,
    }
}

/// Limit price times size, in ticks times lots. Two `u64` factors fit.
fn value(o: &OrderReq) -> u128 {
    u128::from(o.px.0) * u128::from(o.sz.0)
}

fn status_idx(v: &[OrderStatus]) -> u32 {
    u32::try_from(v.len()).unwrap_or(u32::MAX)
}

/// The family `user` is in, or nobody.
fn family_of(families: &[Vec<User>], user: User) -> &[User] {
    let f = families.iter().find(|f| f.contains(&user));
    f.map_or(&[], Vec::as_slice)
}

impl Engine {
    /// An empty engine for `assets` (Hyperliquid asset indexes).
    #[must_use]
    pub fn new(assets: &[Asset], cap: Capacity, config: EngineConfig) -> Self {
        Self::with_hook(assets, cap, config, Rules::default())
    }

    /// Load the resting orders of an `l4Snapshots` (each side in the
    /// snapshot's queue order: front of queue first). `next_oid` is the oid
    /// native will assign next, if known (else one past the largest oid); it
    /// must be above every resting oid.
    pub fn from_l4_snapshot(
        assets: &[Asset],
        orders: impl IntoIterator<Item = RestingOrder>,
        next_oid: Option<Oid>,
        cap: Capacity,
        config: EngineConfig,
    ) -> Result<Self, LoadError> {
        let mut e = Self::new(assets, cap, config);
        let mut max = 0u64;
        for o in orders {
            let b = *e
                .by_asset
                .get(&o.asset)
                .ok_or(LoadError::UnknownAsset(o.asset))?;
            if e.oids.contains_key(&o.oid) {
                return Err(LoadError::DuplicateOid(o.oid));
            }
            let uid = e.accounts.user_id(o.user);
            let uid = uid.map_err(|_| LoadError::Book(o.oid, BookError::CapacityExhausted))?;
            let tag = OwnerTag {
                uid,
                reduce_only: o.reduce_only,
            };
            let slot = e.books[ix(b)]
                .rest_tagged(
                    NewOrder {
                        oid: o.oid,
                        user: o.user,
                        cloid: o.cloid,
                        side: o.side,
                        px: o.px,
                        sz: o.sz,
                        t_ms: o.t_ms,
                        prio: o.prio.unwrap_or(0),
                    },
                    tag,
                    None,
                )
                .map_err(|err| LoadError::Book(o.oid, err))?;
            e.oids.insert(o.oid, (b, slot));
            if o.reduce_only {
                e.ro.add(uid, b, o.side, o.oid);
            }
            e.priority_unknown += u64::from(o.prio.is_none());
            if let Some(c) = o.cloid {
                // Several live orders may share a cloid; native's index
                // names the newest.
                let ent = e.cloids.entry((b, o.user, c)).or_insert(o.oid);
                *ent = (*ent).max(o.oid);
            }
            max = max.max(o.oid.0);
        }
        for b in &mut e.books {
            b.begin();
        }
        e.next_oid = next_oid.map_or(max.saturating_add(1), |o| o.0);
        if !e.oids.is_empty() && e.next_oid <= max {
            return Err(LoadError::NextOidTooLow {
                next: Oid(e.next_oid),
                resting: Oid(max),
            });
        }
        e.block_start_oid = e.next_oid;
        Ok(e)
    }
}

impl<H: AccountHook> Engine<H> {
    /// [`Engine::new`] with another answer to the account checks.
    #[must_use]
    pub fn with_hook(assets: &[Asset], cap: Capacity, config: EngineConfig, hook: H) -> Self {
        let n = assets.len().max(1);
        let per_book = (cap.orders / n).max(64);
        let mut by_asset = HashMap::with_capacity_and_hasher(n, Fx::default());
        let mut books = Vec::with_capacity(n);
        for &a in assets {
            if by_asset.contains_key(&a) {
                continue;
            }
            by_asset.insert(a, u32::try_from(books.len()).unwrap_or(u32::MAX));
            books.push(Book::with_capacity(a, per_book, cap.levels_per_side));
        }
        let mut out = BlockOutcome::default();
        out.responses.reserve(cap.actions_per_block);
        out.statuses.reserve(cap.events_per_block);
        out.diffs.reserve(cap.events_per_block);
        out.fills.reserve(cap.events_per_block);
        Self {
            touched: Vec::with_capacity(books.len()),
            touched_mark: vec![false; books.len()],
            min_value: vec![None; books.len()],
            pairs: vec![None; books.len()],
            cands: Vec::new(),
            ro: ReduceOnly::default(),
            waiting: WaitingOrders::default(),
            firing: Vec::new(),
            refused: Vec::new(),
            own_order: false,
            families: Vec::new(),
            clear_sz: vec![None; books.len()],
            // Sized on their own: users are not spread evenly over assets.
            accounts: Accounts::with_capacity(config.accounts, books.len(), cap.events_per_block),
            books,
            by_asset,
            oids: HashMap::with_capacity_and_hasher(cap.orders, Fx::default()),
            cloids: HashMap::with_capacity_and_hasher(cap.orders, Fx::default()),
            cloid_journal: Vec::with_capacity(cap.events_per_block),
            next_oid: 0,
            priority_unknown: 0,
            block_start_oid: 0,
            config,
            hook,
            refused_later: false,
            out,
        }
    }

    /// Set native's minimum order value for an asset (unknown asset: no-op).
    pub fn set_min_value(&mut self, asset: Asset, rule: Option<MinValue>) {
        if let Some(&b) = self.by_asset.get(&asset) {
            self.min_value[ix(b)] = rule;
        }
    }

    /// Says that the books of `a` and `b` match each other: the two coins of
    /// an outcome. `false`, and no change, when an asset is not in the table,
    /// the two are one, or `rule.one` is 0. A book without a pair behaves as
    /// it always did.
    pub fn set_pair(&mut self, a: Asset, b: Asset, rule: PairRule) -> bool {
        let both = self.by_asset.get(&a).zip(self.by_asset.get(&b));
        let Some((&x, &y)) = both.filter(|(x, y)| x != y && rule.one.0 > 0) else {
            return false;
        };
        self.pairs[ix(x)] = Some((y, rule));
        self.pairs[ix(y)] = Some((x, rule));
        true
    }

    /// The minimum value's answer for an order that would rest; `None`: rest it.
    ///
    /// A spot sell is refused when some of the coin is left after it. Mainnet
    /// blocks 1232430001..=1232440000: 96 of 96 sells whose seller had more.
    /// The seven that went through may each have sold all there was.
    fn too_small_to_rest(&self, b: u32, o: &OrderReq, uid: UserId) -> Option<OrderStatus> {
        let rule = self.min_value[ix(b)]?;
        if value(o) >= rule.limit {
            return None;
        }
        let undecided = match o.side {
            Side::Bid => rule.undecided_buy,
            Side::Ask => rule.undecided_sell,
        };
        let spot = &self.accounts.checks().spot;
        let undecided =
            undecided.filter(|u| *u != Undecided::SpotSell || !spot.keeps_some(uid, b, o.sz));
        let refused = OrderStatus::Rejected(RejectReason::MinValue);
        Some(undecided.map_or(refused, OrderStatus::Undecided))
    }

    /// The minimum value's answer for an order that fills at once; `None`:
    /// run it. `whole` as in [`Self::place_taker`].
    ///
    /// A perp order counts at the mark, and one of exactly the size that
    /// closes the position has no minimum. Mainnet blocks
    /// 1232430001..=1232440000: 805 refused below, 2,473 not refused at or
    /// above, 30 not refused below that close the position; none otherwise but
    /// two that found nothing to match at native. Without a mark there is no
    /// refusal, see [`Undecided::TakerAtRef`].
    fn too_small_to_take(
        &self,
        b: u32,
        o: &OrderReq,
        uid: UserId,
        whole: bool,
    ) -> Option<OrderStatus> {
        let rule = self.min_value[ix(b)]?;
        if self.own_order {
            return None;
        }
        if let Some(mark) = self.hook.mark_price(o.asset) {
            if whole || u128::from(mark.0) * u128::from(o.sz.0) >= rule.limit {
                return None;
            }
            return match self.room(uid, b, o.side) {
                Some(room) if room == o.sz.0 => None,
                Some(_) => Some(OrderStatus::Rejected(RejectReason::MinValue)),
                None => Some(OrderStatus::Undecided(Undecided::TakerAtRef)),
            };
        }
        let undecided = match self.clear_sz[ix(b)] {
            None => (value(o) < rule.limit_no_ref).then_some(Undecided::TakerNoRef),
            Some(clear) if o.sz < clear => Some(Undecided::TakerAtRef),
            Some(_) => {
                (o.tif == Tif::Gtc && value(o) < rule.limit).then_some(Undecided::TakerLimit)
            }
        };
        undecided.map(OrderStatus::Undecided)
    }

    /// The book of an asset.
    #[must_use]
    pub fn book(&self, asset: Asset) -> Option<&Book> {
        self.by_asset.get(&asset).map(|&b| &self.books[ix(b)])
    }

    /// Every book.
    pub fn books(&self) -> impl Iterator<Item = &Book> {
        self.books.iter()
    }

    /// The oid the engine will assign next.
    #[must_use]
    pub fn next_oid(&self) -> Oid {
        Oid(self.next_oid)
    }

    /// Orders put on the book by a snapshot load or a resync with no known
    /// priority fee; they rank as 0, which can misorder a later ALO that
    /// carries a priority within the 400 ms window.
    #[must_use]
    pub fn priority_unknown(&self) -> u64 {
        self.priority_unknown
    }

    /// Resting orders across all books.
    #[must_use]
    pub fn order_count(&self) -> usize {
        self.oids.len()
    }

    /// The last block's outcome.
    #[must_use]
    pub fn outcome(&self) -> &BlockOutcome {
        &self.out
    }

    fn touch(&mut self, b: u32) {
        let i = ix(b);
        if !self.touched_mark[i] {
            self.touched_mark[i] = true;
            self.touched.push(b);
            self.books[i].begin();
            self.books[i].set_time(self.out.block_time_ms, self.config.alo_priority_window_ms);
        }
    }

    /// Execute one block's actions in order. Zero heap allocation once the
    /// buffers and indexes have reached their working size. No expiry check:
    /// see [`Engine::execute_block_with_expiry`].
    pub fn execute_block(
        &mut self,
        block_time_ms: u64,
        actions: &[UserAction<'_>],
    ) -> &BlockOutcome {
        self.execute_block_with_expiry(block_time_ms, actions, &[])
    }

    /// [`Engine::execute_block`] with each action's `expiresAfter` (ms;
    /// `expires_after[i]` for `actions[i]`, missing or `None` = no expiry).
    /// An action with `expiresAfter < block_time_ms` is answered `expired`
    /// (native "Action already expired"), takes no oid and changes nothing.
    /// Checked on our node's blocks 1232430001..=1232432000: 338/338 expired
    /// actions have `expiresAfter` < block time, 0/742,965 others do; an
    /// expired order takes no oid (gap 0 in all 141 measurable cases).
    pub fn execute_block_with_expiry(
        &mut self,
        block_time_ms: u64,
        actions: &[UserAction<'_>],
        expires_after: &[Option<u64>],
    ) -> &BlockOutcome {
        self.begin_block(block_time_ms);
        for (i, a) in actions.iter().enumerate() {
            let r = self.exec_one(a, expires_after.get(i).copied().flatten(), block_time_ms);
            self.out.responses.push(r);
        }
        &self.out
    }

    /// Execute one block in native's in-block order. `bundle_lens[j]` is the
    /// number of actions in the block's `j`-th signed-action bundle (actions
    /// past the sum form one last bundle; empty = the whole block is one
    /// bundle). Within each bundle, actions run in three passes, input order
    /// inside each: (1) actions that send no GTC/IOC leg (ALO orders and
    /// modifies, noop, unsupported), (2) cancels, (3) actions that send at
    /// least one GTC, IOC or other (trigger) leg. Responses stay indexed by
    /// input position. Hyperliquid's docs describe this three-class order;
    /// the per-bundle scope and trigger legs counting as class 3 are from our
    /// node's blocks 1232430001..=1232432000, where it agrees with native's
    /// diff order on 2,000/2,000 blocks. Zero allocation after warm-up.
    pub fn execute_block_bundled(
        &mut self,
        block_time_ms: u64,
        actions: &[UserAction<'_>],
        expires_after: &[Option<u64>],
        bundle_lens: &[u32],
    ) -> &BlockOutcome {
        self.begin_block(block_time_ms);
        let n = actions.len();
        self.out.responses.resize(n, ActionResponse::default());
        let mut base = 0usize;
        let mut lens = bundle_lens.iter();
        while base < n {
            let len = lens
                .next()
                .map_or(n - base, |&l| usize::try_from(l).unwrap_or(usize::MAX));
            let end = base.saturating_add(len).min(n);
            for class in 0..3u8 {
                for (i, a) in actions.iter().enumerate().take(end).skip(base) {
                    if exec_class(a) != class {
                        continue;
                    }
                    let r =
                        self.exec_one(a, expires_after.get(i).copied().flatten(), block_time_ms);
                    self.out.responses[i] = r;
                }
            }
            if end == base {
                // A zero-length bundle: move to the next one.
                continue;
            }
            base = end;
        }
        &self.out
    }

    fn begin_block(&mut self, block_time_ms: u64) {
        for &b in &self.touched {
            self.touched_mark[ix(b)] = false;
        }
        self.touched.clear();
        self.cloid_journal.clear();
        self.accounts.begin();
        self.hook.begin();
        self.ro.begin();
        self.waiting.begin();
        self.refused.clear();
        self.block_start_oid = self.next_oid;
        self.out.clear(block_time_ms);
    }

    fn exec_one(
        &mut self,
        a: &UserAction<'_>,
        expires_after: Option<u64>,
        block_time_ms: u64,
    ) -> ActionResponse {
        let start = status_idx(&self.out.statuses);
        let mut unsupported = false;
        if expires_after.is_some_and(|ea| ea < block_time_ms) {
            // No leg takes an oid, so every hint is a mismatch.
            match *a {
                UserAction::Order { orders, .. } | UserAction::Group { orders, .. } => {
                    for o in orders {
                        self.no_oid(o.oid_hint);
                    }
                }
                UserAction::Modify { modifies, .. } => {
                    for m in modifies {
                        self.no_oid(m.order.oid_hint);
                    }
                }
                UserAction::Slice { .. }
                | UserAction::Cancel { .. }
                | UserAction::SpendOids { .. }
                | UserAction::ReferencePrices(..)
                | UserAction::PriceVotes { .. }
                | UserAction::Accounts { .. }
                | UserAction::Noop
                | UserAction::Unsupported(_) => {}
            }
            return ActionResponse {
                start,
                end: start,
                unsupported: false,
                expired: true,
            };
        }
        {
            match *a {
                UserAction::Order { user, orders } => {
                    let who = self.signer(user);
                    for o in orders {
                        let s = self.place(who, o, block_time_ms);
                        self.push_status(s);
                    }
                }
                UserAction::Group { user, orders } => {
                    let who = self.signer(user);
                    for o in orders {
                        let s = self.place(who, o, block_time_ms);
                        self.push_status(s);
                        if matches!(s, OrderStatus::Rejected(_)) {
                            break;
                        }
                    }
                }
                UserAction::Slice { user, order } => self.slice(user, order, block_time_ms),
                UserAction::Cancel { user, cancels } => {
                    for c in cancels {
                        let s = self.cancel(user, c);
                        self.push_status(s);
                    }
                }
                UserAction::Modify { user, modifies } => {
                    let who = self.signer(user);
                    for m in modifies {
                        let s = self.modify(who, m, block_time_ms);
                        self.push_status(s);
                    }
                }
                UserAction::Noop => {}
                UserAction::ReferencePrices(list, marks) => {
                    unsupported = !self.reference_prices(list, marks, block_time_ms);
                }
                UserAction::PriceVotes { voter, votes } => {
                    self.price_votes(voter, votes, block_time_ms);
                }
                UserAction::Accounts { changes, answered } => {
                    self.hook.changed(changes);
                    unsupported = !answered;
                    self.out.has_unsupported |= !answered;
                }
                UserAction::SpendOids { legs, .. } => {
                    self.next_oid = self.next_oid.saturating_add(u64::from(legs));
                    unsupported = true;
                    self.out.has_unsupported = true;
                }
                UserAction::Unsupported(_) => {
                    unsupported = true;
                    self.out.has_unsupported = true;
                }
            }
        }
        let end = status_idx(&self.out.statuses);
        ActionResponse {
            start,
            end,
            unsupported,
            expired: false,
        }
    }

    fn push_status(&mut self, s: OrderStatus) {
        if matches!(s, OrderStatus::Unsupported | OrderStatus::Undecided(_)) {
            self.out.has_unsupported = true;
        }
        self.out.statuses.push(s);
    }

    /// The engine's own next oid. `hint` (native's oid for this leg, when
    /// the driver has it) is never used as the oid: a differing hint only
    /// counts in [`BlockOutcome::oid_mismatches`], so a block that needed
    /// native's answer cannot count as reproduced.
    fn take_oid(&mut self, hint: Option<Oid>) -> Oid {
        let oid = Oid(self.next_oid);
        if hint.is_some_and(|h| h != oid) {
            self.out.oid_mismatches = self.out.oid_mismatches.saturating_add(1);
        }
        self.next_oid = self.next_oid.saturating_add(1);
        oid
    }

    /// A leg that takes no oid. A `Some` hint means native spent an oid
    /// here that the engine did not, so it counts as a mismatch too.
    fn no_oid(&mut self, hint: Option<Oid>) {
        if hint.is_some() {
            self.out.oid_mismatches = self.out.oid_mismatches.saturating_add(1);
        }
    }

    /// The checks that need only the order itself: its book's index, or why
    /// it never gets there. Changes nothing.
    fn admit(&self, o: &OrderReq) -> Result<u32, NotAdmitted> {
        if let Some(r) = o.pre_reject {
            return Err(NotAdmitted::Refused(r));
        }
        if o.tif == Tif::Trigger {
            let b = self.by_asset.get(&o.asset).copied();
            return b.ok_or(NotAdmitted::Unsupported);
        }
        // Reduce-only of size 0 was not recorded.
        if o.tif == Tif::Other || o.reduce_only && o.sz.0 == 0 {
            return Err(NotAdmitted::Unsupported);
        }
        let Some(&b) = self.by_asset.get(&o.asset) else {
            return Err(NotAdmitted::Unsupported);
        };
        if o.sz.0 == 0 {
            return Err(NotAdmitted::Refused(RejectReason::ZeroSize));
        }
        if o.px.0 == 0 {
            return Err(NotAdmitted::Refused(RejectReason::ZeroPrice));
        }
        Ok(b)
    }

    /// An order native sends itself: no minimum value applies.
    fn slice(&mut self, user: User, order: &OrderReq, now: u64) {
        let who = self.signer(user);
        let b = self.by_asset.get(&order.asset).map(|&b| ix(b));
        let clear = b.and_then(|b| self.clear_sz[b].replace(Sz(0)));
        self.own_order = true;
        let s = self.place(who, order, now);
        self.own_order = false;
        if let Some(b) = b {
            self.clear_sz[b] = clear;
        }
        self.push_status(s);
    }

    /// A validator's price votes, each with its book's prices of this moment.
    fn price_votes(&mut self, voter: usize, prices: &[VoteInput], now: u64) {
        for v in prices {
            if let Some(&b) = self.by_asset.get(&v.asset) {
                let book = &self.books[ix(b)];
                let (bid, ask) = (book.best(Side::Bid), book.best(Side::Ask));
                self.hook.vote(voter, v, bid, ask);
            }
        }
        self.hook.voted(now);
    }

    /// New prices, then the trigger orders they fire. `false`: which ones
    /// fire, or what one does, is not known.
    fn reference_prices(
        &mut self,
        clear: &[(Asset, Option<Sz>)],
        marks: &[MarkInput],
        now: u64,
    ) -> bool {
        for &(asset, clear) in clear {
            if let Some(&b) = self.by_asset.get(&asset) {
                self.clear_sz[ix(b)] = clear;
            }
        }
        if marks.iter().any(|m| m.main) {
            self.hook.prices_at(now);
        }
        for m in marks {
            if let Some(&b) = self.by_asset.get(&m.asset) {
                let book = &self.books[ix(b)];
                let (bid, ask) = (book.best(Side::Bid), book.best(Side::Ask));
                self.hook.mark(m, bid, ask);
            }
        }
        let mut firing = std::mem::take(&mut self.firing);
        firing.clear();
        let known = self.find_firing(marks, &mut firing);
        // Two in one market: which goes first is not known (24 pairs).
        let single = firing.windows(2).all(|w| w[0].0 != w[1].0);
        let mut answered = known && single;
        if answered {
            for &(_, oid) in &firing {
                answered &= self.fire(oid, now);
            }
        }
        self.firing = firing;
        self.out.has_unsupported |= !answered;
        answered
    }

    /// The waiting orders `marks` fire, by asset. `false`: for one of them it
    /// is not known.
    fn find_firing(&self, marks: &[MarkInput], firing: &mut Vec<(Asset, Oid)>) -> bool {
        let mut known = true;
        for m in marks {
            let Some(&b) = self.by_asset.get(&m.asset) else {
                continue;
            };
            // Made with the validators' votes the mark is native's: 166 of
            // 167 orders fired when it reached their price. Without them it is
            // the middle of this price, the book's and the outside one. Of 71
            // orders 66 fired when this price reached theirs; where the two
            // disagree there is no answer.
            let sent = u64::try_from(m.cands[0] / MARK_SCALE).map(Px);
            let sent = sent.ok().filter(|_| m.n > 0);
            let Some(mark) = self.hook.mark_price(m.asset) else {
                known &= sent.is_none_or(|p| self.waiting.reached(b, p).next().is_none());
                continue;
            };
            let sent = sent.filter(|_| m.main && !self.hook.has_votes(m.asset));
            let sent = sent.unwrap_or(mark);
            let (low, high) = (mark.min(sent), mark.max(sent));
            for oid in self.waiting.reached(b, high) {
                known &= self.fires(oid, low, high, m.asset, firing);
            }
            for oid in self.waiting.reached(b, low) {
                known &= self.fires(oid, low, high, m.asset, firing);
            }
        }
        firing.sort_unstable();
        firing.dedup();
        known
    }

    /// Adds `oid` to `firing` if it fires at a mark that is `low` or `high`.
    /// One that is not reduce-only fires whatever the position is (151 of 152
    /// that we could place, native placed in the same block).
    /// `false`: not known.
    fn fires(
        &self,
        oid: Oid,
        low: Px,
        high: Px,
        asset: Asset,
        firing: &mut Vec<(Asset, Oid)>,
    ) -> bool {
        let Some((w, f)) = self.waiting.get(oid).and_then(|w| Some((w, w.fire?))) else {
            return true;
        };
        let reached = |mark: Px| if f.up { mark >= f.px } else { mark <= f.px };
        if !reached(low) && !reached(high) || f.parent.is_some_and(|p| self.oids.contains_key(&p)) {
            return true;
        }
        let uid = self.accounts.lookup(&w.user);
        let room = uid.and_then(|uid| self.room(uid, w.book, f.side));
        match room {
            // Which position it stands for is not recorded.
            _ if !f.reduce_only && f.sz.is_none() => false,
            // Nothing to close: it waits on (799 of 799).
            Some(0) if f.reduce_only => true,
            _ if (room.is_some() || !f.reduce_only)
                && f.parent.is_none()
                && reached(low)
                && reached(high) =>
            {
                firing.push((asset, oid));
                true
            }
            _ => false,
        }
    }

    /// Fires a waiting order: it and its pair stop waiting, and it is placed
    /// with the oid it has. `false`: no answer for it.
    fn fire(&mut self, oid: Oid, now: u64) -> bool {
        let Some((w, f)) = self.waiting.get(oid).and_then(|w| Some((w, w.fire?))) else {
            return true;
        };
        self.waiting.remove(oid);
        if let Some(pair) = f.pair {
            self.waiting.remove(pair);
        }
        let who = self.signer(w.user);
        let room = who.uid.and_then(|uid| self.room(uid, w.book, f.side));
        let sz = match f.sz {
            Some(sz) if !f.reduce_only => Some(sz),
            sz => room.map(|r| Sz(sz.map_or(r, |s| s.0.min(r)))),
        };
        let (Some(sz), None) = (sz, self.pairs[ix(w.book)]) else {
            return false;
        };
        let o = OrderReq {
            asset: self.books[ix(w.book)].asset(),
            side: f.side,
            px: f.limit,
            sz,
            reduce_only: f.reduce_only,
            tif: if f.rests { Tif::Gtc } else { Tif::Ioc },
            cloid: w.cloid,
            priority: 0,
            pre_reject: None,
            oid_hint: None,
        };
        self.touch(w.book);
        match self.place_as(who, &o, now, w.book, oid) {
            OrderStatus::Placed { .. } => true,
            // The margin refusal was recorded once: that order was gone too.
            OrderStatus::Rejected(RejectReason::IocNoMatch | RejectReason::InsufficientMargin) => {
                self.refused.push(oid);
                true
            }
            // Other refusals were not recorded.
            _ => false,
        }
    }

    fn signer(&mut self, user: User) -> Signer {
        Signer {
            user,
            uid: self.accounts.user_id(user).ok(),
        }
    }

    fn place(&mut self, who: Signer, o: &OrderReq, now: u64) -> OrderStatus {
        let admitted = self.admit(o);
        self.place_admitted(who, o, now, admitted)
    }

    /// The checks that need account state, in the order the rules config
    /// gives; the first refusal is the leg's answer. The leg has its oid, and
    /// a modify has already cancelled its old order.
    fn admit_state(
        &mut self,
        who: Signer,
        book: u32,
        o: &OrderReq,
        crossing: Option<Px>,
    ) -> Result<OwnerTag, OrderStatus> {
        let uid = who.uid.ok_or(OrderStatus::Unsupported)?;
        let leg = StateLeg {
            uid,
            book,
            order: o,
            crossing,
            positions_known: self.ro.knows(uid),
            own_order: self.own_order,
        };
        for c in self.config.rules.check_order {
            if self.refused_later && c == StateCheck::PerpMargin {
                continue;
            }
            self.hook.check(c, &leg, &self.accounts)?;
        }
        Ok(OwnerTag {
            uid,
            reduce_only: o.reduce_only,
        })
    }

    /// Place a leg given what [`Engine::admit`] said about it.
    fn place_admitted(
        &mut self,
        who: Signer,
        o: &OrderReq,
        now: u64,
        admitted: Result<u32, NotAdmitted>,
    ) -> OrderStatus {
        let b = match admitted {
            Ok(b) => b,
            Err(NotAdmitted::Refused(r)) => {
                self.no_oid(o.oid_hint);
                return OrderStatus::Rejected(r);
            }
            // Native spends an oid on every leg past the static checks,
            // whatever its outcome (our node's statuses: margin, spot balance,
            // OI cap, min notional and too-many-orders rejects all carry fresh
            // oids). A leg we do not model still takes its oid, so later oids
            // in the block stay aligned; the block cannot count
            // (`has_unsupported`).
            Err(NotAdmitted::Unsupported) => {
                self.take_oid(o.oid_hint);
                return OrderStatus::Unsupported;
            }
        };
        self.touch(b);
        if let Some((partner, _)) = self.pairs[ix(b)] {
            // Its orders may fill or leave: an undo must find it.
            self.touch(partner);
        }
        let oid = self.take_oid(o.oid_hint);
        self.place_as(who, o, now, b, oid)
    }

    /// Place a leg that is past [`Engine::admit`] on book `b` as `oid`.
    fn place_as(&mut self, who: Signer, o: &OrderReq, now: u64, b: u32, oid: Oid) -> OrderStatus {
        if self.oids.contains_key(&oid) {
            return OrderStatus::Rejected(RejectReason::DuplicateOid);
        }
        let user = who.user;
        if o.tif == Tif::Trigger {
            let w = Waiting {
                user,
                book: b,
                cloid: o.cloid,
                reduce_only: o.reduce_only,
                fire: None,
            };
            self.waiting.add(oid, w);
            return OrderStatus::Waiting { oid };
        }
        if let Some((partner, rule)) = self.pairs[ix(b)] {
            return self.place_paired(who, (b, partner), rule, o, oid, now);
        }
        let room = match who.uid.and_then(|uid| self.room(uid, b, o.side)) {
            _ if !o.reduce_only => None,
            None => return OrderStatus::Unsupported,
            room => room,
        };
        let whole = room.is_some_and(|r| o.sz.0 >= r);
        let cut = OrderReq {
            sz: Sz(room.map_or(o.sz.0, |r| r.min(o.sz.0))),
            ..*o
        };
        self.refused_later =
            self.refused_before_margin(b, &cut, who.uid.unwrap_or(UserId::NONE), whole);
        let crossing = self.books[ix(b)].crossing(o.side, o.px);
        let tag = match self.admit_checked(who, b, o, crossing) {
            Ok(t) => t,
            Err(s) => return s,
        };
        let o = &cut;
        let new = NewOrder {
            oid,
            user,
            cloid: o.cloid,
            side: o.side,
            px: o.px,
            sz: o.sz,
            t_ms: now,
            prio: o.priority,
        };
        if o.tif == Tif::Alo {
            let s = self.place_alo(b, new, tag, o, whole);
            if o.reduce_only {
                self.trim(tag.uid, b);
            }
            return s;
        }
        self.place_taker(b, new, tag, o, whole)
    }

    /// [`Engine::admit_state`], spending the oids a refusal spends beyond the
    /// leg's own.
    fn admit_checked(
        &mut self,
        who: Signer,
        book: u32,
        o: &OrderReq,
        crossing: Option<Px>,
    ) -> Result<OwnerTag, OrderStatus> {
        let checked = self.admit_state(who, book, o, crossing);
        if let Err(s) = &checked {
            let more = crate::checks::extra_oids(s);
            self.next_oid = self.next_oid.saturating_add(more);
        }
        checked
    }

    /// A leg on one of the two books of an outcome, `b` its own book and
    /// `p` the partner's. A resting order of the partner at `q` acts here at
    /// `one - q` on the opposite side, so a buy matches a partner buy when
    /// the two prices add to `one` or more, a sell a partner sell when they
    /// add to `one` or less.
    ///
    /// From our node's blocks 1232430001..=1232440000 (the rule chosen on
    /// the first 5,000 and run once on the rest: 25,814 of 25,831 legs right
    /// in answer, fills and diffs) and Hyperliquid's docs (HIP-4):
    ///
    /// - priority: the better price in the taker's book first; at one price
    ///   resting sells before resting buys, whichever book they are on; then
    ///   each level's queue. The taker's price is `one - q` on the partner
    ///   book, the maker keeps its own.
    /// - fills and diffs name the partner book first, then the own book,
    ///   each in priority order.
    /// - oids: what the partner book leaves of an order that filled there is
    ///   placed on the own book with a second oid, which the answer and every
    ///   fill then name, unless it is an IOC order that fills nothing there
    ///   (blocks 1232430001..=1232440000, where a neighbour's oid shows it: 87
    ///   of 87 orders with fills on both books, 11 of 11 IOC and 2 of 2 GTC
    ///   orders the partner book filled in part, none of 434 others).
    /// - a post-only order that another user's order would fill is refused
    ///   and nothing changes. The text has no prices when the order's size,
    ///   walked in priority order, reaches the partner book; else it names the
    ///   own book's best prices. One that meets only its own user's orders
    ///   takes them off, in priority order, and rests (212 of 212 legs).
    /// - IOC and GTC as on one book.
    ///
    /// No answer where the records do not decide: a taker that would meet an
    /// order of its own user (6 legs, native's answers not of one kind), a
    /// post-only order that meets both its own user's and another's (2 legs,
    /// one each way), a refusal that would print an empty side of the own
    /// book (2 legs), reduce-only, a price of `one` or more, a value under
    /// the pair's minimum.
    fn place_paired(
        &mut self,
        who: Signer,
        (b, p): (u32, u32),
        rule: PairRule,
        o: &OrderReq,
        oid: Oid,
        now: u64,
    ) -> OrderStatus {
        if o.reduce_only || o.px >= rule.one || value(o) < rule.min_value {
            return OrderStatus::Unsupported;
        }
        if !self.find_cands((b, p), rule.one, who.user, o) {
            return OrderStatus::Unsupported;
        }
        // Another user's order to match: what the account rules ask about.
        let crossing = self.cands.iter().find(|c| !c.own).map(|c| c.px);
        self.refused_later = o.tif == Tif::Ioc && crossing.is_none();
        let tag = match self.admit_checked(who, b, o, crossing) {
            Ok(t) => t,
            Err(s) => return s,
        };
        let new = NewOrder {
            oid,
            user: who.user,
            cloid: o.cloid,
            side: o.side,
            px: o.px,
            sz: o.sz,
            t_ms: now,
            prio: o.priority,
        };
        let own = self.cands.iter().any(|c| c.own);
        if o.tif != Tif::Alo {
            if own {
                return OrderStatus::Unsupported;
            }
            return self.take_paired((b, p), new, tag, o);
        }
        if crossing.is_some() {
            if own {
                return OrderStatus::Unsupported;
            }
            if self.cands.iter().any(|c| c.partner && c.take > 0) {
                return OrderStatus::Rejected(RejectReason::AloWouldCrossPartner);
            }
            let book = &self.books[ix(b)];
            return match (book.best(Side::Bid), book.best(Side::Ask)) {
                (bid @ Some(_), ask @ Some(_)) => {
                    OrderStatus::Rejected(RejectReason::AloWouldCross { bid, ask })
                }
                _ => OrderStatus::Unsupported,
            };
        }
        for i in 0..self.cands.len() {
            let c = self.cands[i];
            self.remove_resting(if c.partner { p } else { b }, c.slot);
        }
        self.place_alo(b, new, tag, o, false)
    }

    /// Fills `cands` with the resting orders a leg could match on its own
    /// book `b` and the partner book `p`, in priority order, and how much of
    /// each the leg would take from other users. A post-only order gets all
    /// of them, a taker those up to where it is filled. `false`: a partner
    /// order rests at `one` or above, which no rule covers.
    fn find_cands(&mut self, books: (u32, u32), one: Px, user: User, o: &OrderReq) -> bool {
        let mut cands = std::mem::take(&mut self.cands);
        cands.clear();
        let mut own_book = self.books[ix(books.0)]
            .resting(o.side.opposite())
            .peekable();
        let mut partner_book = self.books[ix(books.1)].resting(o.side).peekable();
        let family = family_of(&self.families, user);
        let mut left = o.sz.0;
        let mut known = true;
        while o.tif == Tif::Alo || left > 0 {
            let here = own_book.peek().map(|&(_, n)| n.px);
            let here = here.filter(|&px| crosses(o.side, o.px, px));
            let there = partner_book.peek().map(|&(_, n)| n.px);
            let there = there.map(|rests| one.0.checked_sub(rests.0).filter(|&px| px > 0));
            if there == Some(None) {
                known = false;
                break;
            }
            let there = there.flatten().map(Px);
            let there = there.filter(|&px| crosses(o.side, o.px, px));
            // At one price resting sells go first: the own book's asks for a
            // buyer, the partner book's for a seller.
            let partner = match (here, there) {
                (None, None) => break,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (Some(own), Some(other)) if own == other => o.side == Side::Ask,
                (Some(own), Some(other)) => (other < own) == (o.side == Side::Bid),
            };
            let next = if partner {
                partner_book.next().zip(there)
            } else {
                own_book.next().zip(here)
            };
            let Some(((slot, n), px)) = next else { break };
            let own = n.user == user || family.contains(&n.user);
            let take = if own { 0 } else { left.min(n.sz.0) };
            left -= take;
            cands.push(Cand {
                partner,
                slot,
                px,
                sz: n.sz.0,
                own,
                take,
            });
        }
        drop((own_book, partner_book));
        self.cands = cands;
        known
    }

    /// A GTC or IOC order on a pair of books, no order of its own user among
    /// `cands`: fills what `cands` gives it, the partner book's first.
    fn take_paired(
        &mut self,
        (b, p): (u32, u32),
        mut new: NewOrder,
        tag: OwnerTag,
        o: &OrderReq,
    ) -> OrderStatus {
        if o.tif == Tif::Gtc && !self.books[ix(b)].has_room(o.side, o.px, o.sz.0) {
            return OrderStatus::Rejected(RejectReason::LevelOverflow);
        }
        let d0 = self.out.diffs.len();
        let f0 = self.out.fills.len();
        let asset = self.books[ix(b)].asset();
        let taken = |partner: bool| {
            let of = self.cands.iter().filter(|c| c.partner == partner);
            of.fold(0u64, |sum, c| sum.saturating_add(c.take))
        };
        let (there, here) = (taken(true), taken(false));
        if there > 0 && there < o.sz.0 {
            let second = self.take_oid(None);
            if here > 0 || o.tif == Tif::Gtc {
                new.oid = second;
            }
        }
        let mut filled = 0u64;
        let mut notional = 0u128;
        for partner in [true, false] {
            let book = &mut self.books[ix(if partner { p } else { b })];
            let first = self.out.diffs.len();
            for c in self.cands.iter().filter(|c| c.partner == partner) {
                if c.take == 0 {
                    continue;
                }
                let maker = *book.raw_node(c.slot);
                self.out.fills.push(Fill {
                    asset,
                    taker: new.oid,
                    taker_user: new.user,
                    taker_side: o.side,
                    maker: maker.oid,
                    maker_user: maker.user,
                    px: c.px,
                    sz: Sz(c.take),
                    maker_asset: book.asset(),
                    maker_px: maker.px,
                });
                filled = filled.saturating_add(c.take);
                notional = notional.saturating_add(u128::from(c.px.0) * u128::from(c.take));
                let left = Sz(c.sz - c.take);
                let kind = DiffKind::Update {
                    orig: Sz(c.sz),
                    new: left,
                };
                self.out.diffs.push(book.diff_of(c.slot, kind));
                // The slots come from this leg's own walk: both are live.
                let _ = if left.0 == 0 {
                    book.remove(c.slot).map(|n| n.sz)
                } else {
                    book.resize(c.slot, left)
                };
            }
            // Then this book's removes of what filled whole, in fill order.
            for i in first..self.out.diffs.len() {
                let d = self.out.diffs[i];
                if matches!(d.kind, DiffKind::Update { new: Sz(0), .. }) {
                    self.out.diffs.push(BookDiff {
                        kind: DiffKind::Remove,
                        ..d
                    });
                }
            }
        }
        let remaining = o.sz.0 - filled;
        self.finish_taker(b, new, tag, o, (d0, f0), (filled, notional, remaining))
    }

    /// Whether the leg (cut to what a reduce-only order may take) gets one
    /// of the refusals native gives where the margin rule would refuse too:
    /// an IOC with nothing to match, a reduce-only order with nothing to
    /// reduce, an order that would rest below the minimum value (142, 7 and
    /// 13 such legs in mainnet blocks 1232430001..=1232432000, and no leg
    /// the other way round). The post-only crossing is the hook's.
    fn refused_before_margin(&self, b: u32, o: &OrderReq, uid: UserId, whole: bool) -> bool {
        let crosses = self.books[ix(b)].crossing(o.side, o.px).is_some();
        let nothing = o.reduce_only && o.sz.0 == 0;
        let small = !crosses && !whole && self.too_small_to_rest(b, o, uid).is_some();
        match o.tif {
            Tif::Ioc => !crosses || nothing,
            Tif::Alo => !crosses && (nothing || small),
            Tif::Gtc => nothing || small,
            Tif::Trigger | Tif::Other => false,
        }
    }

    /// An order that matches at once as far as the book fills it, at the worst
    /// price it meets.
    fn met(&self, b: u32, user: User, o: &OrderReq) -> OrderReq {
        let family = family_of(&self.families, user);
        let book = &self.books[ix(b)];
        let opp = o.side.opposite();
        let (mut filled, mut worst) = (0u64, o.px);
        for px in book.levels(opp) {
            let reach = match o.side {
                Side::Bid => px <= o.px,
                Side::Ask => px >= o.px,
            };
            if !reach || filled >= o.sz.0 {
                break;
            }
            for maker in book.queue(opp, px) {
                if !(self.config.stp && (maker.user == user || family.contains(&maker.user))) {
                    filled = filled.saturating_add(maker.sz.0);
                    worst = px;
                }
                if filled >= o.sz.0 {
                    break;
                }
            }
        }
        OrderReq {
            px: worst,
            sz: Sz(filled.min(o.sz.0)),
            ..*o
        }
    }

    /// The lots of an order that its account's margin covers, when that is
    /// less than what the book would fill. `Err`: cannot tell.
    fn covered(&self, b: u32, uid: UserId, user: User, o: &OrderReq) -> Result<Option<u64>, ()> {
        let mut cover = self.hook.cover(uid, o);
        if cover == Cover::Unknown && !self.own_order && o.tif == Tif::Ioc {
            // It pays what it meets, not its limit.
            cover = self.hook.cover(uid, &self.met(b, user, o));
        }
        let mut budget = match cover {
            Cover::Whole => return Ok(None),
            Cover::UpTo(b) => b,
            // The slices of TWAPs were all counted without a limit here.
            Cover::Unknown if self.own_order => return Ok(None),
            Cover::Unknown => return Err(()),
        };
        let family = family_of(&self.families, user);
        let book = &self.books[ix(b)];
        let opp = o.side.opposite();
        let mut filled = 0;
        for px in book.levels(opp) {
            let reach = match o.side {
                Side::Bid => px <= o.px,
                Side::Ask => px >= o.px,
            };
            if !reach {
                break;
            }
            for maker in book.queue(opp, px) {
                // An own order is cancelled, not filled.
                if self.config.stp && (maker.user == user || family.contains(&maker.user)) {
                    continue;
                }
                let want = maker.sz.0.min(o.sz.0 - filled);
                let got = budget.take(px.0, want);
                filled += got;
                if got < want {
                    return Ok(Some(filled));
                }
                if filled == o.sz.0 {
                    return Ok(None);
                }
            }
        }
        Ok(None)
    }

    /// A GTC or IOC order. `whole`: it is reduce-only and takes all there is
    /// to reduce, so it has no minimum value when it rests.
    fn place_taker(
        &mut self,
        b: u32,
        new: NewOrder,
        tag: OwnerTag,
        o: &OrderReq,
        whole: bool,
    ) -> OrderStatus {
        let NewOrder { oid, user, .. } = new;
        let book = &self.books[ix(b)];
        let crosses = book.crossing(o.side, o.px).is_some();
        if o.reduce_only && o.sz.0 == 0 && (crosses || o.tif == Tif::Gtc) {
            return OrderStatus::Rejected(RejectReason::ReduceOnlyIncrease);
        }
        if crosses {
            if let Some(s) = self.too_small_to_take(b, o, tag.uid, whole) {
                return s;
            }
        } else if o.tif == Tif::Gtc && !whole {
            if let Some(s) = self.too_small_to_rest(b, o, tag.uid) {
                return s;
            }
        }
        let covered = if crosses {
            self.covered(b, tag.uid, user, o)
        } else {
            Ok(None)
        };
        let covered = match covered {
            // Native ended all 94 TWAPs of an account without margin at their
            // first slice, for one oid each.
            Ok(Some(0)) if self.own_order => {
                return OrderStatus::Rejected(RejectReason::InsufficientMargin);
            }
            Ok(None) => None,
            Ok(cut) if self.own_order => cut,
            // Where an action's order is cut, the size was native's in 48 of
            // 65 recorded ones: too few for an answer.
            _ => return OrderStatus::Unsupported,
        };
        let book = &mut self.books[ix(b)];
        if o.tif == Tif::Gtc && !book.has_room(o.side, o.px, o.sz.0) {
            return OrderStatus::Rejected(RejectReason::LevelOverflow);
        }
        let d0 = self.out.diffs.len();
        let f0 = self.out.fills.len();
        let m = book.match_taker(
            Taker {
                oid,
                user,
                side: o.side,
                px: o.px,
                sz: covered.map_or(o.sz, Sz),
                stp: self.config.stp,
                family: family_of(&self.families, user),
            },
            &mut self.out.diffs,
            &mut self.out.fills,
        );
        if o.tif == Tif::Ioc && m.filled == 0 && m.stp_cancels > 0 {
            // 30 of 31 such orders took two oids. A GTC one was not recorded.
            let _ = self.take_oid(None);
        }
        let filled = (m.filled, m.notional, m.remaining);
        self.finish_taker(b, new, tag, o, (d0, f0), filled)
    }

    /// After a taker's matching (its diffs from `d0`, its fills from `f0`):
    /// the accounts, the remainder of a GTC order, the answer.
    fn finish_taker(
        &mut self,
        b: u32,
        new: NewOrder,
        tag: OwnerTag,
        o: &OrderReq,
        (d0, f0): (usize, usize),
        (filled, notional, remaining): (u64, u128, u64),
    ) -> OrderStatus {
        let NewOrder { oid, user, .. } = new;
        let moved = self.move_positions(b, f0);
        self.settle_makers(d0, f0);
        let book = &mut self.books[ix(b)];
        let mut rested = Sz(0);
        if o.tif == Tif::Gtc && remaining > 0 {
            let rest = NewOrder {
                sz: Sz(remaining),
                ..new
            };
            match book.rest_tagged(rest, tag, None) {
                Ok(slot) => {
                    self.out.diffs.push(book.diff_of(
                        slot,
                        DiffKind::New {
                            sz: Sz(remaining),
                            insert_before: None,
                        },
                    ));
                    self.index_rest(b, slot, user, o.cloid, oid);
                    rested = Sz(remaining);
                }
                // Room was checked and the book is never crossed after matching.
                Err(e) => return OrderStatus::Rejected(book_reject(e)),
            }
        }
        if o.tif == Tif::Ioc && filled == 0 {
            return OrderStatus::Rejected(RejectReason::IocNoMatch);
        }
        self.trim_after(b, f0, tag.uid);
        if !moved {
            return OrderStatus::Unsupported;
        }
        OrderStatus::Placed {
            oid,
            filled: Sz(filled),
            notional,
            rested,
        }
    }

    /// How much a reduce-only order on `side` can take off the position;
    /// `None` when the account's positions are not known.
    fn room(&self, uid: UserId, b: u32, side: Side) -> Option<u64> {
        if !self.ro.knows(uid) {
            return None;
        }
        let asset = AssetIx(u16::try_from(b).ok()?);
        let slot = self.accounts.position_slot(uid, asset);
        let szi = slot.and_then(|s| self.accounts.position(s));
        let szi = szi.map_or(0, |p| p.szi);
        Some(match side {
            Side::Bid if szi < 0 => szi.unsigned_abs(),
            Side::Ask if szi > 0 => szi.unsigned_abs(),
            _ => 0,
        })
    }

    /// Moves the known positions by the fills from `f0` on. `false` when a
    /// resting reduce-only order filled for more than its owner's position
    /// (native does something else then, not understood), or a number does
    /// not fit.
    fn move_positions(&mut self, b: u32, f0: usize) -> bool {
        if self.ro.idle() {
            return true;
        }
        let mut ok = true;
        for i in f0..self.out.fills.len() {
            let f = self.out.fills[i];
            let maker_book = self.maker_book(b, &f);
            for (user, side, oid, b) in [
                (f.taker_user, f.taker_side, f.taker, b),
                (f.maker_user, f.maker_side(), f.maker, maker_book),
            ] {
                let Some(uid) = self.accounts.lookup(&user) else {
                    continue;
                };
                let Some(room) = self.room(uid, b, side) else {
                    continue;
                };
                ok &= room >= f.sz.0 || !self.ro.contains(uid, b, side, oid);
                let before = self.szi(uid, b);
                ok &= self.add_position(uid, b, side, f.sz.0).is_some();
                self.drop_closing(user, b, before, self.szi(uid, b));
            }
        }
        ok
    }

    /// The account's position on book `b`, long above 0.
    fn szi(&self, uid: UserId, b: u32) -> i64 {
        let slot = u16::try_from(b).ok().map(AssetIx);
        let slot = slot.and_then(|asset| self.accounts.position_slot(uid, asset));
        let held = slot.and_then(|s| self.accounts.position(s));
        held.map_or(0, |p| p.szi)
    }

    /// Native drops the reduce-only trigger orders that would have closed a
    /// position once it is closed or turned (395 of 395 in blocks
    /// 1232430001..=1232440000), not those attached to an order that rests (2
    /// of 2). It says so nowhere.
    fn drop_closing(&mut self, user: User, b: u32, before: i64, after: i64) {
        if before == 0 || before.signum() == after.signum() {
            return;
        }
        let side = if before > 0 { Side::Ask } else { Side::Bid };
        let of = self.waiting.closing(b, user, side);
        let lone = of.filter(|&oid| {
            let fire = self.waiting.get(oid).and_then(|w| w.fire);
            let parent = fire.and_then(|f| f.parent);
            !parent.is_some_and(|p| self.oids.contains_key(&p))
        });
        let lone: Vec<Oid> = lone.collect();
        for oid in lone {
            self.waiting.remove(oid);
        }
    }

    /// The book the maker of `f` rested on, `b` being the taker's.
    fn maker_book(&self, b: u32, f: &Fill) -> u32 {
        self.by_asset.get(&f.maker_asset).copied().unwrap_or(b)
    }

    fn add_position(&mut self, uid: UserId, b: u32, side: Side, lots: u64) -> Option<()> {
        let lots = i64::try_from(lots).ok()?;
        let asset = AssetIx(u16::try_from(b).ok()?);
        let slot = self.accounts.open_position(uid, asset).ok()?;
        let delta = if side == Side::Bid { lots } else { -lots };
        self.accounts.add_szi(slot, delta).ok()?;
        self.accounts.release_position(slot);
        Some(())
    }

    /// Trims the accounts whose positions the fills from `f0` on moved: the
    /// makers in the order they were hit, then the taker.
    fn trim_after(&mut self, b: u32, f0: usize, taker: UserId) {
        if self.ro.idle() {
            return;
        }
        for i in f0..self.out.fills.len() {
            let f = self.out.fills[i];
            if let Some(uid) = self.accounts.lookup(&f.maker_user) {
                self.trim(uid, self.maker_book(b, &f));
            }
        }
        self.trim(taker, b);
    }

    /// Takes the account's oldest reduce-only orders off the book until the
    /// rest fits its position.
    fn trim(&mut self, uid: UserId, b: u32) {
        for side in [Side::Bid, Side::Ask] {
            if self.ro.of(uid, b, side).next().is_none() {
                continue;
            }
            let Some(mut room) = self.room(uid, b, side) else {
                return;
            };
            let mut partly = None;
            let mut gone = Vec::new();
            for oid in self.ro.of(uid, b, side).rev() {
                let Some(&(_, slot)) = self.oids.get(&oid) else {
                    continue;
                };
                let sz = self.books[ix(b)].raw_node(slot).sz.0;
                if room == 0 {
                    gone.push(slot);
                } else if sz > room {
                    partly = Some((slot, Sz(sz), Sz(room)));
                }
                room = room.saturating_sub(sz);
            }
            if let Some((slot, orig, new)) = partly {
                self.touch(b);
                let book = &mut self.books[ix(b)];
                let d = book.diff_of(slot, DiffKind::Update { orig, new });
                if book.resize(slot, new).is_ok() {
                    self.out.diffs.push(d);
                }
            }
            for slot in gone.into_iter().rev() {
                self.remove_resting(b, slot);
            }
        }
    }

    /// Sets an account's position on `asset`, in lots; long above 0. Between
    /// blocks, after a `resync` if there was one. `false` when the asset is
    /// not in the table or a table is full.
    pub fn set_position(&mut self, user: User, asset: Asset, lots: i64) -> bool {
        self.try_set_position(user, asset, lots).is_some()
    }

    fn try_set_position(&mut self, user: User, asset: Asset, lots: i64) -> Option<()> {
        let b = *self.by_asset.get(&asset)?;
        let book = AssetIx(u16::try_from(b).ok()?);
        let uid = self.accounts.user_id(user).ok()?;
        let before = self.szi(uid, b);
        let slot = self.accounts.open_position(uid, book).ok()?;
        self.accounts.position_mut(slot)?.szi = lots;
        self.accounts.release_position(slot);
        self.drop_closing(user, b, before, lots);
        Some(())
    }

    /// The account's position on `asset` in lots, long above 0; `None` when
    /// its positions are not known or the asset is not in the table.
    #[must_use]
    pub fn position(&self, user: User, asset: Asset) -> Option<i64> {
        let book = AssetIx(u16::try_from(*self.by_asset.get(&asset)?).ok()?);
        let uid = self.accounts.lookup(&user)?;
        if !self.ro.knows(uid) {
            return None;
        }
        let slot = self.accounts.position_slot(uid, book);
        let held = slot.and_then(|s| self.accounts.position(s));
        Some(held.map_or(0, |p| p.szi))
    }

    /// Says that `users` are the child vaults of one parent: a taker of one
    /// cancels the resting orders of the others as it does its own.
    pub fn add_family(&mut self, users: &[User]) {
        self.families.push(users.to_vec());
    }

    /// The family `user` is in; empty for almost everyone.
    #[must_use]
    pub fn family(&self, user: User) -> &[User] {
        family_of(&self.families, user)
    }

    /// Says that every position of `user` is as set, all others being 0, so
    /// its reduce-only orders have an answer; or that this is not so any more.
    pub fn set_positions_known(&mut self, user: User, known: bool) {
        if let Ok(uid) = self.accounts.user_id(user) {
            if known {
                self.ro.know(uid);
            } else {
                self.ro.forget(uid);
            }
        }
    }

    /// How much a reduce-only order of `user` on `side` could take off its
    /// position now; `None` when its positions are not known.
    #[must_use]
    pub fn reducible(&self, user: User, asset: Asset, side: Side) -> Option<u64> {
        let uid = self.accounts.lookup(&user)?;
        self.room(uid, *self.by_asset.get(&asset)?, side)
    }

    /// No account's positions are known any more.
    pub fn forget_positions(&mut self) {
        self.ro.forget_all();
    }

    /// After a taker's run: its diffs start at `d0`, its fills at `f0`.
    fn settle_makers(&mut self, d0: usize, f0: usize) {
        // Drop index entries of makers that left the book.
        for i in d0..self.out.diffs.len() {
            let d = self.out.diffs[i];
            if d.kind == DiffKind::Remove {
                self.unindex(d.oid, d.user);
            }
        }
        for f in self.out.fills.iter().skip(f0) {
            self.hook.maker_filled(f, &mut self.accounts);
        }
    }

    fn place_alo(
        &mut self,
        b: u32,
        new: NewOrder,
        tag: OwnerTag,
        o: &OrderReq,
        whole: bool,
    ) -> OrderStatus {
        let oid = new.oid;
        let book = &self.books[ix(b)];
        if book.crossing(o.side, o.px).is_some() {
            return OrderStatus::Rejected(RejectReason::AloWouldCross {
                bid: book.best(Side::Bid),
                ask: book.best(Side::Ask),
            });
        }
        if o.reduce_only && o.sz.0 == 0 {
            return OrderStatus::Rejected(RejectReason::ReduceOnlyIncrease);
        }
        if let Some(s) = self.too_small_to_rest(b, o, tag.uid).filter(|_| !whole) {
            return s;
        }
        let book = &mut self.books[ix(b)];
        let anchor = book.priority_anchor(
            o.side,
            o.px,
            o.priority,
            new.t_ms,
            self.config.alo_priority_window_ms,
        );
        match book.rest_tagged(new, tag, anchor) {
            Ok(slot) => {
                let before = anchor.map(|a| book.raw_node(a).oid);
                self.out.diffs.push(book.diff_of(
                    slot,
                    DiffKind::New {
                        sz: o.sz,
                        insert_before: before,
                    },
                ));
                self.index_rest(b, slot, new.user, o.cloid, oid);
                OrderStatus::Placed {
                    oid,
                    filled: Sz(0),
                    notional: 0,
                    rested: o.sz,
                }
            }
            Err(e) => OrderStatus::Rejected(book_reject(e)),
        }
    }

    fn index_rest(&mut self, b: u32, slot: u32, user: User, cloid: Option<Cloid>, oid: Oid) {
        self.oids.insert(oid, (b, slot));
        let book = &self.books[ix(b)];
        let n = book.raw_node(slot);
        self.accounts.checks_mut().rested(b, n);
        if n.reduce_only {
            self.ro.add(n.uid, b, n.side, oid);
        }
        self.hook.rested(&Rested {
            uid: n.uid,
            asset: book.asset(),
            oid,
            side: n.side,
            px: n.px,
            sz: n.sz,
        });
        if let Some(c) = cloid {
            let k = (b, user, c);
            let old = self.cloids.insert(k, oid);
            self.cloid_journal.push((k, old));
        }
    }

    fn unindex(&mut self, oid: Oid, user: User) {
        if let Some((b, slot)) = self.oids.remove(&oid) {
            self.hook.gone(oid);
            let n = self.books[ix(b)].raw_node(slot);
            self.accounts.checks_mut().unrested(n);
            if n.reduce_only {
                self.ro.remove(n.uid, b, n.side, oid);
            }
            if let Some(c) = n.cloid {
                let k = (b, user, c);
                if self.cloids.get(&k) == Some(&oid) {
                    self.cloids.remove(&k);
                    self.cloid_journal.push((k, Some(oid)));
                }
            }
        }
    }

    /// `asset` restricts the target to that asset's book; a cloid is
    /// looked up in that book's index (no asset: no cloid lookup).
    fn resolve(&self, user: User, asset: Option<Asset>, r: OrderRef) -> Option<(u32, u32)> {
        let oid = match r {
            OrderRef::Oid(o) => o,
            OrderRef::Cloid(c) => {
                let b = *self.by_asset.get(&asset?)?;
                *self.cloids.get(&(b, user, c))?
            }
        };
        let (b, slot) = *self.oids.get(&oid)?;
        let book = &self.books[ix(b)];
        if asset.is_some_and(|a| a != book.asset()) {
            return None;
        }
        (book.node(slot)?.user == user).then_some((b, slot))
    }

    fn remove_resting(&mut self, b: u32, slot: u32) {
        self.touch(b);
        let book = &mut self.books[ix(b)];
        let d = book.diff_of(slot, DiffKind::Remove);
        if book.remove(slot).is_ok() {
            self.out.diffs.push(d);
            self.unindex(d.oid, d.user);
        }
    }

    /// Adds a trigger order that waits, as a snapshot or native's block has
    /// it. `false`: no such asset.
    pub fn add_waiting(
        &mut self,
        oid: Oid,
        user: User,
        asset: Asset,
        cloid: Option<Cloid>,
        reduce_only: bool,
    ) -> bool {
        let Some(&book) = self.by_asset.get(&asset) else {
            return false;
        };
        let w = Waiting {
            user,
            book,
            cloid,
            reduce_only,
            fire: None,
        };
        self.waiting.add(oid, w);
        true
    }

    /// Says when the waiting order `oid` fires and what it does then; without
    /// this it never fires. `false`: no such order.
    pub fn set_fire(&mut self, oid: Oid, fire: Fire) -> bool {
        self.waiting.set_fire(oid, fire)
    }

    /// Native fired the waiting order `oid` of `user`: it and its pair wait no
    /// more. `false`: there is none.
    pub fn remove_fired(&mut self, user: User, oid: Oid) -> bool {
        let found = self.waiting.find(user, None, OrderRef::Oid(oid));
        if let Some((_, w)) = found {
            self.waiting.remove(oid);
            if let Some(pair) = w.fire.and_then(|f| f.pair) {
                self.waiting.remove(pair);
            }
        }
        found.is_some()
    }

    /// Drops the waiting trigger order `target` names: native cancelled,
    /// replaced or fired it. `false`: there is none.
    pub fn remove_waiting(&mut self, user: User, asset: Option<Asset>, target: OrderRef) -> bool {
        let book = asset.and_then(|a| self.by_asset.get(&a).copied());
        let found = self.waiting.find(user, book, target);
        if let Some((oid, _)) = found {
            self.waiting.remove(oid);
        }
        found.is_some()
    }

    /// Trigger orders that wait.
    #[must_use]
    pub fn waiting_count(&self) -> usize {
        self.waiting.len()
    }

    fn cancel(&mut self, user: User, c: &CancelReq) -> OrderStatus {
        let Some(&book) = self.by_asset.get(&c.asset) else {
            return OrderStatus::Unsupported;
        };
        match self.resolve(user, Some(c.asset), c.target) {
            Some((b, slot)) => {
                self.remove_resting(b, slot);
                OrderStatus::Cancelled
            }
            None => match self.waiting.find(user, Some(book), c.target) {
                // In no book, so there is no diff.
                Some((oid, _)) => {
                    self.waiting.remove(oid);
                    OrderStatus::Cancelled
                }
                None => OrderStatus::Rejected(RejectReason::UnknownOrder),
            },
        }
    }

    /// Check the new order on its own, cancel the old one, place the new one:
    /// native's order of steps, so where the new order fails decides what
    /// happens to the old one. From mainnet blocks 1256340000..=1256359999,
    /// as old orders later seen alive / gone:
    ///
    /// - stays: zero size (proven, 2 / 0). Tick, lot and price 0 (likely: no
    ///   case in the blocks, but the same kind of check).
    /// - cancelled: post-only that would cross (proven, 0 / 258), $10 minimum
    ///   (likely, 0 / 5,202). Reasons the engine does not model, so it places
    ///   where native refuses: spot balance (proven, 0 / 421), margin (likely,
    ///   0 / 4).
    /// - `Unsupported` (reduce-only, trigger): cancelled, because native
    ///   accepts nearly all of these. That it also cancels when a reduce-only
    ///   order would increase the position is a guess.
    /// - stays, and native refuses: a modify that changes the side or the
    ///   reduce-only flag. Blocks 1232430001..=1232440000: 83 of 83 legs of a
    ///   known old order (71 side, 12 flag), and none of 167,977 that keep both.
    ///   With another fault besides, as a trigger order or on another asset it
    ///   was not recorded: `Unsupported`, and the old order stays.
    fn modify(&mut self, who: Signer, m: &ModifyReq, now: u64) -> OrderStatus {
        if !self.by_asset.contains_key(&m.order.asset) {
            self.no_oid(m.order.oid_hint);
            return OrderStatus::Unsupported;
        }
        // A modify by cloid looks in the replacement's book.
        let asset = matches!(m.target, OrderRef::Cloid(_)).then_some(m.order.asset);
        let Some((b, slot)) = self.resolve(who.user, asset, m.target) else {
            let book = asset.and_then(|a| self.by_asset.get(&a).copied());
            if let Some((oid, w)) = self.waiting.find(who.user, book, m.target) {
                return self.modify_waiting(who, m, now, oid, w);
            }
            self.no_oid(m.order.oid_hint);
            return OrderStatus::Rejected(RejectReason::ModifyUnknownOrder);
        };
        let old = self.books[ix(b)].raw_node(slot);
        if old.side != m.order.side || old.reduce_only != m.order.reduce_only {
            self.no_oid(m.order.oid_hint);
            let good = !matches!(self.admit(&m.order), Err(NotAdmitted::Refused(_)));
            let plain = matches!(m.order.tif, Tif::Alo | Tif::Gtc | Tif::Ioc);
            return if good && plain && self.by_asset.get(&m.order.asset) == Some(&b) {
                OrderStatus::Rejected(RejectReason::ModifyChangesOrder)
            } else {
                OrderStatus::Unsupported
            };
        }
        let admitted = self.admit(&m.order);
        if !matches!(admitted, Err(NotAdmitted::Refused(_))) {
            self.remove_resting(b, slot);
        }
        self.place_admitted(who, &m.order, now, admitted)
    }

    /// A trigger order replaced by another: all 458 recorded ones of a known old order were
    /// accepted, with a new oid. Into another kind of order: not recorded.
    fn modify_waiting(
        &mut self,
        who: Signer,
        m: &ModifyReq,
        now: u64,
        oid: Oid,
        w: Waiting,
    ) -> OrderStatus {
        if m.order.tif != Tif::Trigger || m.order.reduce_only != w.reduce_only {
            self.no_oid(m.order.oid_hint);
            return OrderStatus::Unsupported;
        }
        let admitted = self.admit(&m.order);
        if admitted.is_ok() {
            self.waiting.remove(oid);
        }
        self.place_admitted(who, &m.order, now, admitted)
    }

    /// Undo the last block's book changes and apply `native` (the block's
    /// native raw book diffs, in order) instead, so a replay can continue
    /// from native's book after a mismatch. The oid counter is set past the
    /// largest new oid in `native` (or restored to the block start).
    ///
    /// Every `Update` and `Remove` is compared with the order it changes
    /// (user, side, price, and `orig` against the current size), and an
    /// `Update` to 0 needs its `Remove` later in `native`. A difference means
    /// that our book was not native's before this block.
    ///
    /// All or nothing: after an error none of `native` is applied and the
    /// engine (books, cloid index, oid counter) is exactly where the block
    /// started. That book is consistent but known to differ from native's, or
    /// `native` is malformed: reload a snapshot, or call `resync` again with
    /// corrected diffs. Do not count later blocks as compared with native.
    ///
    /// # Errors
    /// The first diff that does not fit the book; see [`ResyncError`].
    pub fn resync(&mut self, native: &[BookDiff]) -> Result<(), ResyncError> {
        self.undo_block();
        self.accounts.checks_mut().corrected();
        let r = self.apply_native(native);
        if r.is_err() {
            self.undo_block();
            return r;
        }
        // Native never filled or rested one of these in a later block (22 of 22).
        for oid in std::mem::take(&mut self.refused) {
            if let Some(w) = self.waiting.get(oid) {
                self.waiting.remove(oid);
                if let Some(pair) = w.fire.and_then(|f| f.pair) {
                    self.waiting.remove(pair);
                }
            }
        }
        r
    }

    /// Undo every book, cloid index and oid counter change since the block
    /// started.
    fn undo_block(&mut self) {
        let Self {
            books,
            touched,
            oids,
            cloids,
            cloid_journal,
            ..
        } = self;
        let mut back: Vec<(Oid, u32, u32)> = Vec::new();
        for &b in touched.iter() {
            books[ix(b)].rollback(|r| match r {
                Restored::Unrested(n) => {
                    oids.remove(&n.oid);
                }
                Restored::Back(n, slot) => back.push((n.oid, b, slot)),
            });
        }
        // Native's diffs can move an oid between books and back, so which
        // orders rest is known only once every book is rolled back.
        for (oid, b, slot) in back {
            if books[ix(b)].node(slot).is_some_and(|n| n.oid == oid) {
                oids.insert(oid, (b, slot));
            }
        }
        // Undo the block's cloid index changes newest first, so an entry a
        // new order overwrote comes back too.
        while let Some((k, old)) = cloid_journal.pop() {
            match old {
                Some(o) => cloids.insert(k, o),
                None => cloids.remove(&k),
            };
        }
        self.accounts.undo();
        self.hook.undo();
        self.ro.undo();
        self.waiting.undo();
        self.next_oid = self.block_start_oid;
    }

    /// What answers the account checks, for loading it and for the driver's
    /// corrections.
    pub fn hook_mut(&mut self) -> &mut H {
        &mut self.hook
    }

    /// After a block whose answers were native's: gives the hook the block
    /// again as a correction would, undone and then order by order from the
    /// block's own diffs, so that it ends the same way after every block.
    pub fn replay_hook(&mut self) {
        self.hook.undo();
        for d in &self.out.diffs {
            match d.kind {
                DiffKind::New { sz, .. } => {
                    if let Some(uid) = self.accounts.lookup(&d.user) {
                        self.hook.rested(&Rested {
                            uid,
                            asset: d.asset,
                            oid: d.oid,
                            side: d.side,
                            px: d.px,
                            sz,
                        });
                    }
                }
                DiffKind::Remove => self.hook.gone(d.oid),
                DiffKind::Update { .. } => {}
            }
        }
    }

    /// What answers the account checks.
    #[must_use]
    pub fn hook(&self) -> &H {
        &self.hook
    }

    /// The account tables.
    #[must_use]
    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    /// The account tables, for loading them and for the driver's own
    /// changes; a change made after a block started is undone by `resync`.
    pub fn accounts_mut(&mut self) -> &mut Accounts {
        &mut self.accounts
    }

    /// After [`Engine::resync`]: our account state for the block is undone,
    /// native's is not known. Marks each of `users` (everyone the block
    /// touched) as unknown, so no account check answers for them until they
    /// are loaded again. Ids never given are skipped.
    pub fn resync_accounts(&mut self, users: &[UserId]) {
        for &u in users {
            self.accounts.mark_unknown(u);
        }
    }

    /// The resting order an `Update` or `Remove` names, if user, side and
    /// price are the order's own.
    fn named_by(&self, i: usize, b: u32, d: &BookDiff) -> Result<(u32, Sz), ResyncError> {
        let &(_, slot) = self
            .oids
            .get(&d.oid)
            .filter(|&&(ob, _)| ob == b)
            .ok_or(ResyncError::UnknownOid(i, d.oid))?;
        let n = self.books[ix(b)].raw_node(slot);
        let wrong = if n.user != d.user {
            BookError::UserMismatch
        } else if n.side != d.side {
            BookError::SideMismatch
        } else if n.px != d.px {
            BookError::PxMismatch
        } else {
            return Ok((slot, n.sz));
        };
        Err(ResyncError::Book(i, d.oid, wrong))
    }

    fn apply_native(&mut self, native: &[BookDiff]) -> Result<(), ResyncError> {
        // Orders updated to 0 whose `Remove` has not come yet, with the index
        // of that update. Allocates only when a block has a full fill.
        let mut filled: HashMap<Oid, usize, Fx> = HashMap::default();
        for (i, d) in native.iter().enumerate() {
            let b = *self
                .by_asset
                .get(&d.asset)
                .ok_or(ResyncError::UnknownAsset(i, d.asset))?;
            self.touch(b);
            match d.kind {
                DiffKind::New { sz, insert_before } => {
                    if self.oids.contains_key(&d.oid) {
                        return Err(ResyncError::DuplicateOid(i, d.oid));
                    }
                    let after = d.oid.0.checked_add(1);
                    let after = after.ok_or(ResyncError::NoOidLeft(i, d.oid))?;
                    let anchor = match insert_before {
                        Some(a) => Some(
                            self.oids
                                .get(&a)
                                .filter(|&&(ab, _)| ab == b)
                                .map(|&(_, s)| s)
                                .ok_or(ResyncError::UnknownOid(i, a))?,
                        ),
                        None => None,
                    };
                    let uid = self
                        .accounts
                        .user_id(d.user)
                        .map_err(|_| ResyncError::Book(i, d.oid, BookError::CapacityExhausted))?;
                    let tag = OwnerTag {
                        uid,
                        reduce_only: false,
                    };
                    let slot = self.books[ix(b)]
                        .rest_tagged(
                            NewOrder {
                                oid: d.oid,
                                user: d.user,
                                cloid: d.cloid,
                                side: d.side,
                                px: d.px,
                                sz,
                                t_ms: self.out.block_time_ms,
                                prio: d.prio.unwrap_or(0),
                            },
                            tag,
                            anchor,
                        )
                        .map_err(|e| ResyncError::Book(i, d.oid, e))?;
                    self.index_rest(b, slot, d.user, d.cloid, d.oid);
                    self.priority_unknown += u64::from(d.prio.is_none());
                    self.next_oid = self.next_oid.max(after);
                }
                DiffKind::Update { orig, new } => {
                    let (slot, sz) = self.named_by(i, b, d)?;
                    if let Some(&at) = filled.get(&d.oid) {
                        return Err(ResyncError::FilledNotRemoved(at, d.oid));
                    }
                    if orig != sz {
                        return Err(ResyncError::Book(i, d.oid, BookError::OrigMismatch));
                    }
                    if new == Sz(0) {
                        // Native writes a full fill as `update` to 0, then
                        // `remove` after the taker's whole run: that remove
                        // takes the order out.
                        filled.insert(d.oid, i);
                        continue;
                    }
                    self.books[ix(b)]
                        .resize(slot, new)
                        .map_err(|e| ResyncError::Book(i, d.oid, e))?;
                    self.accounts.checks_mut().resized(d.oid, new);
                }
                DiffKind::Remove => {
                    let (slot, _) = self.named_by(i, b, d)?;
                    filled.remove(&d.oid);
                    self.unindex(d.oid, d.user);
                    self.books[ix(b)]
                        .remove(slot)
                        .map_err(|e| ResyncError::Book(i, d.oid, e))?;
                }
            }
        }
        // The earliest one, so the answer does not depend on map order.
        match filled.into_iter().min_by_key(|&(_, i)| i) {
            Some((oid, i)) => Err(ResyncError::FilledNotRemoved(i, oid)),
            None => Ok(()),
        }
    }

    /// Whether the order is on a book.
    #[must_use]
    pub fn is_resting(&self, oid: Oid) -> bool {
        self.oids.contains_key(&oid)
    }

    /// Marks a resting order as reduce-only (native's raw book diffs, which
    /// [`Engine::resync`] applies, do not carry the flag). Between blocks only.
    pub fn set_reduce_only(&mut self, oid: Oid) {
        if let Some(&(b, slot)) = self.oids.get(&oid) {
            self.books[ix(b)].set_reduce_only(slot, true);
            let n = self.books[ix(b)].raw_node(slot);
            self.ro.add(n.uid, b, n.side, oid);
        }
    }

    /// Set the oid counter (e.g. from native's next response after a resync
    /// where native assigned oids to orders that did not rest).
    pub fn set_next_oid(&mut self, oid: Oid) {
        self.next_oid = oid.0;
    }

    /// Check every book's invariants and that the indexes match the books.
    #[must_use]
    pub fn check_invariants(&self) -> bool {
        if !self.books.iter().all(Book::check_invariants) || !self.accounts.check_invariants() {
            return false;
        }
        let live: usize = self.books.iter().map(Book::order_count).sum();
        if live != self.oids.len() {
            return false;
        }
        let flagged = self.oids.values().filter(|&&(b, slot)| {
            let n = self.books[ix(b)].raw_node(slot);
            n.reduce_only && self.ro.contains(n.uid, b, n.side, n.oid)
        });
        if flagged.count() != self.ro.len() {
            return false;
        }
        self.oids.iter().all(|(oid, &(b, slot))| {
            self.books
                .get(ix(b))
                .and_then(|bk| bk.node(slot))
                .is_some_and(|n| n.oid == *oid && self.accounts.lookup(&n.user) == Some(n.uid))
        })
    }
}

fn book_reject(e: BookError) -> RejectReason {
    match e {
        BookError::ZeroSize => RejectReason::ZeroSize,
        BookError::LevelOverflow => RejectReason::LevelOverflow,
        BookError::CapacityExhausted => RejectReason::CapacityExhausted,
        // Unreachable from `place`: no anchor mismatch (anchor found on the
        // same level), no crossing (checked / matched away), slot is live.
        BookError::Crossed
        | BookError::AnchorMismatch
        | BookError::UnknownSlot
        | BookError::OrigMismatch
        | BookError::PxMismatch
        | BookError::SideMismatch
        | BookError::UserMismatch => RejectReason::DuplicateOid,
    }
}
