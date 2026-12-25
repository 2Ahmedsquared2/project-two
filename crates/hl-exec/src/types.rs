//! Plain hot-path types: no serde, no heap. The replay driver (lane 3)
//! decodes `replica_cmds` into these and maps [`BlockOutcome`] back to native
//! response JSON for comparison.

/// A price in integer ticks of the asset's price grid (`price = ticks / 10^max_price_decimals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Px(pub u64);

/// A size in integer lots of the asset's size grid (`size = lots / 10^sz_decimals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Sz(pub u64);

/// An order id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Oid(pub u64);

/// A client order id (16 bytes, `0x` + 32 hex digits on the wire).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Cloid(pub u128);

/// An account address (20 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct User(pub [u8; 20]);

/// Hyperliquid asset index: perp = position in `meta.universe`, spot = 10000 + spot index.
pub type Asset = u32;

/// Side of the book.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// Buy.
    Bid,
    /// Sell.
    Ask,
}

impl Side {
    /// The other side.
    #[must_use]
    pub fn opposite(self) -> Side {
        match self {
            Side::Bid => Side::Ask,
            Side::Ask => Side::Bid,
        }
    }
}

/// Time in force of a limit order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tif {
    /// Good till cancelled: match, rest the remainder.
    Gtc,
    /// Add liquidity only: rejected if it would cross, else rests without matching.
    Alo,
    /// Immediate or cancel: match, drop the remainder.
    Ioc,
    /// A trigger order: it takes an oid and waits in no book.
    Trigger,
    /// Any other order type (`FrontendMarket`, unknown): the leg is
    /// answered [`OrderStatus::Unsupported`] and the book is untouched.
    Other,
}

/// One order leg of an `order` / `modify` / `batchModify` action, already
/// converted to ticks and lots by the driver (a string that does not convert
/// is the driver's to report; see the crate docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OrderReq {
    /// Asset index.
    pub asset: Asset,
    /// Buy (`b: true`) or sell.
    pub side: Side,
    /// Limit price in ticks.
    pub px: Px,
    /// Size in lots.
    pub sz: Sz,
    /// Reduce-only flag. Without known positions such a leg is answered
    /// [`OrderStatus::Unsupported`] and not placed.
    pub reduce_only: bool,
    /// Time in force.
    pub tif: Tif,
    /// Client order id, if any.
    pub cloid: Option<Cloid>,
    /// Order-priority fee rate of the action (`grouping: {"p": N}`), 0 for
    /// `"na"`. Used only for ALO queue placement (`ACTION_ORDERING` 3.3).
    pub priority: u64,
    /// A rejection the driver found from the action and static asset
    /// metadata only (never from native's response), e.g. `TickSize`. The
    /// leg gets this status, consumes no oid and does not touch the book; a
    /// modify with it keeps the old order.
    pub pre_reject: Option<RejectReason>,
    /// The oid native assigned to this leg, when the driver knows it from
    /// native's response. Used ONLY for comparison: the engine always uses
    /// its own counter and counts a differing hint in
    /// [`BlockOutcome::oid_mismatches`]. On a leg that takes no oid (a
    /// pre-reject, size or price 0, a modify of an unknown order or asset)
    /// any `Some` hint counts, since native spent an oid the engine did not.
    pub oid_hint: Option<Oid>,
}

/// Which order a cancel / modify names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrderRef {
    /// By order id.
    Oid(Oid),
    /// By client order id (looked up per user).
    Cloid(Cloid),
}

/// One cancel leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CancelReq {
    /// Asset index the order rests on.
    pub asset: Asset,
    /// The order.
    pub target: OrderRef,
}

/// One modify leg: cancel `target`, place `order`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModifyReq {
    /// The order to replace.
    pub target: OrderRef,
    /// The replacement.
    pub order: OrderReq,
}

/// One signed user action of a block, borrowed from the driver's decode
/// buffers. Only order-book actions are modelled; everything else is
/// [`UserAction::Unsupported`] and makes its block not reproduced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAction<'a> {
    /// `order`: legs in array order (trigger orders and TP/SL groupings are
    /// `Unsupported` at decode).
    Order {
        /// Signer.
        user: User,
        /// Legs.
        orders: &'a [OrderReq],
    },
    /// An `order` and the triggers attached to it. When the first leg is
    /// refused, native answers with that alone and the others never exist.
    Group {
        /// Signer.
        user: User,
        /// The order, then its triggers.
        orders: &'a [OrderReq],
    },
    /// One order native sends itself, a TWAP's slice. It takes an oid like
    /// any other; the minimum value of orders does not apply.
    Slice {
        /// Whose TWAP.
        user: User,
        /// The order.
        order: &'a OrderReq,
    },
    /// `cancel` / `cancelByCloid`.
    Cancel {
        /// Signer.
        user: User,
        /// Legs.
        cancels: &'a [CancelReq],
    },
    /// `modify` (one leg) or `batchModify`.
    Modify {
        /// Signer.
        user: User,
        /// Legs.
        modifies: &'a [ModifyReq],
    },
    /// New reference prices, for the minimum value of orders that fill at
    /// once: per asset the smallest size worth enough, `None` without a price.
    /// Applied at the action's place in the block; it has no statuses.
    /// With them the prices an asset's mark is made of
    /// ([`crate::margin::MarkInput`]), for the margin check.
    ReferencePrices(&'a [(Asset, Option<Sz>)], &'a [crate::margin::MarkInput]),
    /// A validator's price votes, which a main-dex mark is made of too. They
    /// change nothing else; it has no statuses.
    PriceVotes {
        /// Its place in the loaded votes ([`crate::votes::VoteSeed::votes`]).
        voter: usize,
        /// One for each asset.
        votes: &'a [crate::votes::VoteInput],
    },
    /// Not an order: what it does to accounts, for the margin of the legs
    /// after it in the block.
    Accounts {
        /// In order.
        changes: &'a [crate::margin::Change],
        /// Whether the caller has the action's answer.
        answered: bool,
    },
    /// Orders without an answer that take their oids all the same.
    SpendOids {
        /// How many.
        legs: u32,
        /// Whether native runs the action after the cancels: it has a leg
        /// that is not ALO.
        taker: bool,
    },
    /// `noop`: changes nothing in the modelled state.
    Noop,
    /// Any action the engine does not model (its `type` string).
    Unsupported(&'a str),
}

/// Why a leg was rejected by a rule the engine models.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RejectReason {
    /// Zero size.
    ZeroSize,
    /// Zero price.
    ZeroPrice,
    /// More than 5 significant figures: native's "Price must be divisible by tick size."
    TickSize,
    /// More decimals than the price grid allows, or a price of 0: native's
    /// "Order has invalid price."
    InvalidPrice,
    /// More decimals than `szDecimals`: native's "Order has invalid size."
    LotSize,
    /// Native's "Order price cannot be more than 95% away from the reference
    /// price": over 20 times it or under a 20th. It takes no oid.
    PriceBand,
    /// ALO that would cross: native's "Post only order would have
    /// immediately matched, bbo was BID@ASK". The best bid and ask at that moment.
    AloWouldCross {
        /// Best bid.
        bid: Option<Px>,
        /// Best ask.
        ask: Option<Px>,
    },
    /// ALO on an outcome market that an order of the partner book would
    /// fill: native's "Post only order would have immediately matched."
    /// with no prices.
    AloWouldCrossPartner,
    /// IOC that found nothing to match.
    IocNoMatch,
    /// A resting order worth less than native's minimum ([`MinValue`]):
    /// "Order must have minimum value of $10." It has taken its oid.
    MinValue,
    /// Reduce-only with no position on the other side: native's "Reduce only
    /// order would increase position." It has taken its oid.
    ReduceOnlyIncrease,
    /// Cancel of an order that is not resting (or not this user's): native's
    /// "Order was never placed, already canceled, or filled."
    UnknownOrder,
    /// Modify of an order that is not resting: native's "Cannot modify
    /// canceled or filled order"; nothing is placed.
    ModifyUnknownOrder,
    /// Modify to the other side or the other reduce-only flag: native's
    /// "Attempted to modify to invalid new order"; the old order stays.
    ModifyChangesOrder,
    /// Asset not in the engine's table.
    UnknownAsset,
    /// The order's oid (hint) is already resting.
    DuplicateOid,
    /// A level total would exceed `u64::MAX` lots.
    LevelOverflow,
    /// Native's "Insufficient margin to place order." It has taken its oid
    /// and one more (the oid model over recorded blocks: gap 2).
    InsufficientMargin,
    /// The book storage is full (preallocated capacity reached).
    CapacityExhausted,
    /// The account is at its limit of open orders: native's "Too many open
    /// orders". It has taken two oids.
    TooManyOpenOrders,
    /// Native's "Cannot increase position when open interest is at cap." It
    /// has taken its oid.
    OiCapIncrease,
    /// Native's "Cannot flip position when open interest is at cap." It has
    /// taken its oid.
    OiCapFlip,
    /// Native's "Insufficient spot balance". It has taken two oids.
    InsufficientSpotBalance,
}

/// Outcome of one leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrderStatus {
    /// An order leg: what matched and what rests. Native shows `resting{oid}`
    /// when `rested > 0`, `filled{totalSz, avgPx, oid}` when it filled fully;
    /// `avg_px = notional / filled` (rounding to native's string is the
    /// driver's, UNVERIFIED).
    Placed {
        /// Oid used.
        oid: Oid,
        /// Total filled size in lots.
        filled: Sz,
        /// Sum of `px * sz` over the fills (ticks x lots).
        notional: u128,
        /// Size that came to rest (0 for IOC and fully filled orders).
        rested: Sz,
    },
    /// A trigger order was accepted and waits.
    Waiting {
        /// Its oid.
        oid: Oid,
    },
    /// A cancel succeeded (native `"success"`).
    Cancelled,
    /// Rejected by a modelled rule; nothing placed. The book is unchanged by
    /// this leg, except that a modify refused only when placing (a post-only
    /// order that would cross, an IOC with no match, a full level or book) has
    /// already cancelled the old order, as native does.
    Rejected(RejectReason),
    /// Needs state or rules the engine does not model; nothing placed. The
    /// book is unchanged by this leg, except that a modify into a reduce-only
    /// or trigger order has cancelled the old order: native accepts nearly all
    /// of those.
    Unsupported,
    /// Like `Unsupported`, for an order near native's minimum value that
    /// the recorded answers do not decide. It took its oid.
    Undecided(Undecided),
}

/// What a waiting trigger order does when the mark reaches its price. Set with
/// [`crate::Engine::set_fire`].
///
/// From mainnet blocks 1232430001..=1232440000, all of which the rule was read
/// from (157 orders fired, in 89 blocks): they fire directly after new prices,
/// asset by asset upwards (41 of 41 pairs), and in no other place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fire {
    /// The trigger price; reached is enough.
    pub px: Px,
    /// Fires at `px` or above, else at `px` or below.
    pub up: bool,
    /// The side it trades on.
    pub side: Side,
    /// Its limit price once fired.
    pub limit: Px,
    /// Its size; `None`: the whole position. Never more than the position.
    pub sz: Option<Sz>,
    /// Sent as reduce-only. Another one has an answer only where it does no
    /// more than close a position.
    pub reduce_only: bool,
    /// What does not match rests, with the oid it has; else it is dropped.
    pub rests: bool,
    /// While this order rests it does not fire (820 of 820 that waited on).
    pub parent: Option<Oid>,
    /// The waiting order that goes when this one fires (27 of 27).
    pub pair: Option<Oid>,
}

/// Native's minimum order value on one asset, in the asset's ticks times
/// lots, so the engine needs no decimals. Set with
/// [`crate::Engine::set_min_value`]; without it the engine checks no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MinValue {
    /// An order that rests with `px * sz` under this is refused.
    pub limit: u128,
    /// An order that fills at once with no reference price and `px * sz`
    /// under this is left undecided.
    pub limit_no_ref: u128,
    /// The answer for such a buy instead, where native's is not known.
    pub undecided_buy: Option<Undecided>,
    /// The same for a sell.
    pub undecided_sell: Option<Undecided>,
}

/// Why the minimum value rule has no answer for a leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Undecided {
    /// Resting spot sell under the limit: native was seen to accept and refuse.
    SpotSell,
    /// Resting order under the limit on a pair not quoted in USDC.
    SpotQuote,
    /// Fills at once, worth too little at the reference price. Native takes
    /// and refuses such orders by a rule the records do not show.
    TakerAtRef,
    /// Fills at once, worth enough at the reference price but not at its own
    /// limit price, and may rest in part (GTC).
    TakerLimit,
    /// Fills at once, worth little at its limit price; no reference price.
    TakerNoRef,
}

impl Undecided {
    /// The name reports count it under.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::SpotSell => "minvalue-spot-sell",
            Self::SpotQuote => "minvalue-spot-quote",
            Self::TakerAtRef => "minvalue-taker",
            Self::TakerLimit => "minvalue-taker-limit",
            Self::TakerNoRef => "minvalue-taker-no-ref",
        }
    }
}

/// Per-action response: a range into [`BlockOutcome::statuses`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ActionResponse {
    /// First status index.
    pub start: u32,
    /// One past the last status index.
    pub end: u32,
    /// The whole action was unsupported (status range empty).
    pub unsupported: bool,
    /// Rejected whole as "Action already expired" (`expiresAfter` < block
    /// time); status range empty, no oid taken, nothing changed.
    pub expired: bool,
}

/// What a book diff did, mirroring hl-node `raw_book_diff`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiffKind {
    /// Came to rest with `sz`, at the back of its level or in front of `insert_before`.
    New {
        /// Resting size.
        sz: Sz,
        /// Oid it goes in front of.
        insert_before: Option<Oid>,
    },
    /// Size changed in place.
    Update {
        /// Size before.
        orig: Sz,
        /// Size after (non-zero).
        new: Sz,
    },
    /// Left the book.
    Remove,
}

/// One book diff, in application order (hl-node `node_raw_book_diffs` event).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BookDiff {
    /// Asset.
    pub asset: Asset,
    /// Owner.
    pub user: User,
    /// Order id.
    pub oid: Oid,
    /// Side.
    pub side: Side,
    /// Price.
    pub px: Px,
    /// The change.
    pub kind: DiffKind,
    /// Client order id of a `New` order. Native raw diffs do not carry it;
    /// a driver feeding [`crate::Engine::resync`] fills it from the block's
    /// order statuses so later `cancelByCloid` still resolves. Ignore it
    /// when comparing with native diffs.
    pub cloid: Option<Cloid>,
    /// Priority-fee rate of the action that placed a `New` order, when the
    /// source has it. The engine's own diffs carry it. Native raw diffs do
    /// not: a driver feeding `resync` leaves `None`, and the engine counts
    /// such orders in `priority_unknown` instead of treating them as 0
    /// without a trace. Ignore it when comparing with native diffs.
    pub prio: Option<u64>,
}

/// One fill against a resting maker, at the maker's price. On an outcome
/// market the maker may rest on the partner book ([`PairRule`]): it is then
/// on the taker's side, at `maker_px`, and the taker's price is the rest to
/// one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fill {
    /// The taker's asset.
    pub asset: Asset,
    /// Taker oid.
    pub taker: Oid,
    /// Taker user.
    pub taker_user: User,
    /// Taker side.
    pub taker_side: Side,
    /// Maker oid.
    pub maker: Oid,
    /// Maker user.
    pub maker_user: User,
    /// The taker's price: the maker's on the taker's book.
    pub px: Px,
    /// Size.
    pub sz: Sz,
    /// The asset the maker rested on.
    pub maker_asset: Asset,
    /// The maker's price.
    pub maker_px: Px,
}

impl Fill {
    /// The side the maker rested on: the taker's on the partner book.
    #[must_use]
    pub fn maker_side(&self) -> Side {
        if self.maker_asset == self.asset {
            self.taker_side.opposite()
        } else {
            self.taker_side
        }
    }
}

/// Two books that match each other: the two coins of an outcome. A resting
/// order of one at `q` acts in the other at `one - q` on the opposite side.
/// Set with [`crate::Engine::set_pair`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PairRule {
    /// The price 1.0 in ticks.
    pub one: Px,
    /// An order with `px * sz` under this has no answer (ticks times lots):
    /// the recorded blocks refuse none for its value and hold none below it.
    pub min_value: u128,
}

/// Everything one block produced. Buffers are reused across blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockOutcome {
    /// Block time (ms) as given.
    pub block_time_ms: u64,
    /// One response per input action, in input order.
    pub responses: Vec<ActionResponse>,
    /// Leg statuses, indexed by [`ActionResponse`] ranges.
    pub statuses: Vec<OrderStatus>,
    /// Book diffs in application order.
    pub diffs: Vec<BookDiff>,
    /// Fills in execution order.
    pub fills: Vec<Fill>,
    /// At least one action or leg was unsupported: the block cannot count as reproduced.
    pub has_unsupported: bool,
    /// Legs whose `oid_hint` differed from the engine's own counter, or
    /// was `Some` on a leg that took no oid.
    pub oid_mismatches: u32,
}

impl BlockOutcome {
    /// The leg statuses of action `i`.
    #[must_use]
    pub fn statuses_of(&self, i: usize) -> &[OrderStatus] {
        self.responses.get(i).map_or(&[], |r| {
            let s = usize::try_from(r.start).unwrap_or(usize::MAX);
            let e = usize::try_from(r.end).unwrap_or(usize::MAX);
            self.statuses.get(s..e).unwrap_or(&[])
        })
    }

    pub(crate) fn clear(&mut self, block_time_ms: u64) {
        self.block_time_ms = block_time_ms;
        self.responses.clear();
        self.statuses.clear();
        self.diffs.clear();
        self.fills.clear();
        self.has_unsupported = false;
        self.oid_mismatches = 0;
    }
}

/// One resting order, as loaded from an `l4Snapshots` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RestingOrder {
    /// Asset.
    pub asset: Asset,
    /// Owner.
    pub user: User,
    /// Order id.
    pub oid: Oid,
    /// Side.
    pub side: Side,
    /// Price.
    pub px: Px,
    /// Remaining size.
    pub sz: Sz,
    /// Client order id, if the snapshot carries one.
    pub cloid: Option<Cloid>,
    /// Placement time (ms), for ALO priority (0 when unknown: locked).
    pub t_ms: u64,
    /// Priority-fee rate of the action that placed it. Native's `l4Snapshots`
    /// orders do not carry it (fields: coin, side, limitPx, sz, oid,
    /// timestamp, trigger fields, reduceOnly, orderType, tif, cloid), so a
    /// loader passes `None`; the engine then counts the order in
    /// `priority_unknown` and ranks it as 0.
    pub prio: Option<u64>,
    /// The order's reduce-only flag.
    pub reduce_only: bool,
}

/// Preallocation sizes. Exceeding them still works but allocates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Capacity {
    /// Resting orders across all assets.
    pub orders: usize,
    /// Price levels per side per asset.
    pub levels_per_side: usize,
    /// Actions per block (response buffer).
    pub actions_per_block: usize,
    /// Legs, diffs and fills per block.
    pub events_per_block: usize,
}

impl Default for Capacity {
    fn default() -> Self {
        Self {
            orders: 1 << 20,
            levels_per_side: 1024,
            actions_per_block: 8192,
            events_per_block: 1 << 16,
        }
    }
}
