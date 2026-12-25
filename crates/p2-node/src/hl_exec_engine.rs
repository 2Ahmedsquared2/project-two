//! Adapter: lane 1's `hl-exec` behind the replay driver's [`Engine`] contract.
//!
//! Translates decoded block actions into `hl-exec`'s typed legs, and its
//! outcome back into native's response JSON and raw book diff schema.
//!
//! Modelled: `order` (limit Gtc/Alo/Ioc/FrontendMarket, reduce-only when the
//! position is known, `grouping` `"na"` or `{"p": N}`, attached triggers, with
//! or without a builder fee), TWAP slices, `modify`, `batchModify`, `cancel`,
//! `cancelByCloid`, `noop` (also of a signer native does not know, see
//! [`crate::signer`]), trigger orders while they wait, and from a seed
//! `evmRawTx` (`evm_pool`) and the actions of [`crate::system`]. Everything else, and any action with a leg
//! the engine rejected for a reason whose native text is not recorded, is
//! [`ActionResult::Unsupported`]: no rejection string is guessed, so such a
//! block never counts as reproduced. Texts and shapes come from recorded
//! blocks 1256340001.. (counts are in the tests and the PR).
//!
//! Refused with native's text: prices and sizes off the grid, size 0, and
//! orders that would rest under the $10 minimum value. A small order that
//! fills at once is never refused: native's line for those is not known, so
//! it is Unsupported and counted by name ([`HlExecEngine::undecided_legs`]).
//!
//! Builder fees: native refuses an order whose user did not approve the
//! builder's fee ("Builder fee has not been approved.", 61 and 62 legs in the
//! two recorded files of 10,000 blocks). Such an order runs only when a seeded
//! approval ([`HlExecEngine::approve_builder`]) covers its fee; otherwise it is
//! Unsupported and counted as `builder-approval-unknown`. An approval makes its
//! user's approvals unknown for the rest of its block; after the block native's
//! answer says what they are.
//!
//! Blocks run in native's in-block order: [`Engine::execute_block_bundled`]
//! gets the bundle lengths and the engine runs three passes per bundle (ALO
//! and modify, then cancel, then GTC/IOC). [`Engine::execute_block`] keeps the
//! order given.
//!
//! `vaultAddress`: the order, modify and cancel kinds above run with the vault
//! as book owner, because native's response `user` is the vault address on
//! every such action of blocks 1256340000 and 1256350000 (about 4.9 million;
//! `scripts/vault_scan.py owner`), and refusal texts are the same as without a
//! vault. Not seen in the data, so still Unsupported: a native `user` that
//! differs from the vault. The data never has one signer acting both with and
//! without a vault (the signer is not in the blocks), so the signer's own
//! cancel of a vault order is just another user's cancel: "never placed", as
//! recorded for other users.
//!
//! Other gaps (each makes blocks Unsupported or divergent, never falsely
//! reproduced): without `from_snapshot` no seed book (callers resync from native diffs), signer
//! recovery only for a `noop` without a user (else native's `user` is used), and translation allocates per block
//! (timing here is not a speed claim).
//!
//! After a miss, `resync_block` corrects the book from native's block. What the
//! block does not show stays in doubt, and its answers Unsupported:
//! - the cloid of an order that nothing in the block explains;
//! - trigger orders that wait and whose oid native did not print, in a block
//!   with nothing to compare our oid with.
//!
//! The next oid is an estimate when native's last legs print none; the next
//! block's oids then differ, which is a miss, never a false match.

use crate::accounts::{AccountSeed, Accounts, NativeFill, TimerAnswer};
use hl_exec::margin::{Change, IsoAnswer, MarkInput};
use hl_exec::votes::VoteInput;
use hl_exec::{
    Asset, CancelReq, Capacity, Cloid, DiffKind as XDiff, EngineConfig, MinValue, ModifyReq, Oid,
    OrderRef, OrderReq, OrderStatus, PairRule, Px, RejectReason, RestingOrder, Side, Sz, Tif,
    Undecided, User,
};
use hl_node_convert::node::{BookDiff, DiffKind, NodeSide};
use hl_node_convert::snapshot::{L4Snapshot, SnapshotOrder};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::engine::{bundle_lens, ActionResult, BlockOutcome, Engine, UserAction};
use crate::evm_pool::EvmPool;
use crate::replay::ReplayBlock;
use crate::signer::{signer_of, KnownAddresses, Signer};
use crate::system::{self, Holdings, Quotes, System};
use crate::twap::{SliceCheck, Twap, TwapSeed, Twaps};

/// Static price and size grid of one asset (from the public `meta`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetGrid {
    /// Hyperliquid asset index.
    pub asset: Asset,
    /// Coin name as raw book diffs print it.
    pub coin: String,
    /// Price decimals (`ticks = price * 10^px_decimals`).
    pub px_decimals: u32,
    /// Size decimals.
    pub sz_decimals: u32,
    /// A spot pair quoted in USDC. Missing in grid files written before this
    /// field: the minimum value of spot orders is then left undecided.
    #[serde(default)]
    pub usdc_quote: bool,
}

impl AssetGrid {
    fn is_spot(&self) -> bool {
        (10_000..100_000).contains(&self.asset)
    }

    /// Neither a spot pair nor an outcome market.
    fn is_perp(&self) -> bool {
        self.asset < 100_000_000 && !self.is_spot()
    }

    /// `dollars` in this asset's ticks times lots. Saturating is exact enough:
    /// what does not fit is above every price times size.
    fn dollars(&self, dollars: u128) -> u128 {
        10u128
            .saturating_pow(self.px_decimals.saturating_add(self.sz_decimals))
            .saturating_mul(dollars)
    }

    /// The smallest size worth $10.01 at the reference price `px`. Native's
    /// answers are clear from there up. `None`: no usable price.
    fn clear_size(&self, px: &str) -> Option<Sz> {
        let scale = px.split_once('.').map_or(0, |(_, f)| f.len());
        let scale = u32::try_from(scale).ok()?;
        let px = parse_fixed(px, scale).filter(|&p| p > 0)?;
        let cents = 10u128
            .checked_pow(self.sz_decimals.checked_add(scale)?)?
            .checked_mul(1001)?;
        let lots = cents.div_ceil(u128::from(px) * 100);
        Some(Sz(u64::try_from(lots).unwrap_or(u64::MAX)))
    }

    /// Native's $10 minimum, as far as recorded blocks 1256340000..=1256359999
    /// decide it (`scripts/refusal_scan.py`).
    fn min_value(&self) -> MinValue {
        let spot = self.is_spot();
        let quote = (spot && !self.usdc_quote).then_some(Undecided::SpotQuote);
        MinValue {
            limit: self.dollars(10),
            // Native refused legs of up to 11.97 here (the limit of a market
            // order is far from its value); 20 leaves room.
            limit_no_ref: self.dollars(20),
            undecided_buy: quote,
            undecided_sell: quote.or(spot.then_some(Undecided::SpotSell)),
        }
    }
}

/// One match between a taker and a resting maker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillText {
    /// Coin as native prints it; the taker's.
    pub coin: String,
    /// Price, the maker's; the taker's when the maker rested on the partner
    /// coin of an outcome.
    pub px: String,
    /// Size.
    pub sz: String,
    /// Taker oid.
    pub taker: u64,
    /// Maker oid.
    pub maker: u64,
}

/// `hl-exec` as a replay engine.
#[derive(Debug)]
pub struct HlExecEngine {
    inner: hl_exec::Engine,
    grids: Vec<AssetGrid>,
    /// Blocks whose native diffs `resync` could not apply. The engine is then
    /// at the start of that block, or, when a diff could not be converted
    /// (unknown coin, off the grid, no side), as `execute_block` left it.
    pub resync_errors: u64,
    /// Why the last [`Engine::resync`] could not apply native's diffs.
    pub last_resync_error: Option<String>,
    /// Owners of an order in `unexplained`, as of the last correction: a
    /// refused `cancelByCloid` may only mean "cloid unknown".
    cloids_lossy: HashSet<User>,
    /// Orders native holds and we do not: triggers that wait with an oid we do
    /// not know. A target that may be one is never called "never placed".
    unheld: Unheld,
    /// Our oids of the last block's waiting triggers, by action and leg.
    waits: HashMap<(usize, usize), u64>,
    /// Trigger orders fire: a seed said what those of the snapshot do.
    triggers: bool,
    /// Resting orders no action explains (a trigger that fired): whether they
    /// are reduce-only, their cloid and their priority are unknown.
    unexplained: HashMap<u64, User>,
    /// Resting orders of which only the priority is unknown.
    prio_unknown: HashSet<u64>,
    /// The oid counter when the last block began.
    block_start_oid: u64,
    /// Legs left undecided, by [`Undecided::name`], [`BUILDER_UNKNOWN`] or
    /// [`UNMATCHED_GROUP`].
    undecided: BTreeMap<&'static str, u64>,
    /// Highest approved fee by (user, builder), in the unit of an order's `f`.
    /// A pair that is missing is unknown, not refused.
    approvals: HashMap<(User, User), u64>,
    /// The value of builders' perp accounts at the seed, in millionths.
    builders: HashMap<User, u64>,
    /// Who approves a builder or sends in the block.
    rights: moves::Rights,
    agents: crate::agents::Agents,
    /// Of the seeded sub-accounts.
    masters: HashMap<User, User>,
    accounts: Accounts,
    twaps: Twaps,
    /// Markets native said are halted, until one of them may trade again.
    halted: HashSet<Asset>,
    evm: EvmPool,
    /// Actions that are not orders.
    system: System,
    /// What the senders of the block's transfers had, by action.
    funds: HashMap<usize, moves::Funds>,
    /// Height of the snapshot, for [`Self::seed_accounts`].
    seed_height: Option<u64>,
    /// The approvals this block's approval actions made unknown; `None` when
    /// it cannot be said whose they changed.
    forgotten: Option<Vec<((User, User), u64)>>,
    /// Who has an account or an API wallet, to know who has none.
    known: Option<KnownAddresses>,
    /// For the margin rule.
    margin: margin::Driver,
    /// The driver's side of `hl_exec::checks`.
    checks: crate::checks::Driver,
}

mod margin;
mod moves;
mod triggers;

/// Waiting trigger orders. Native's answer to one gives no oid, so all oids of
/// its block are in doubt for its owner.
#[derive(Debug, Default)]
struct Unheld {
    cloids: HashSet<(User, Asset, Cloid)>,
    /// `(first, one past the last)` oid that may be one, for each block that
    /// placed some; the last is `u64::MAX` until native prints an oid.
    oids: HashMap<User, Vec<(u64, u64)>>,
    /// Owners with such a span.
    open: HashSet<User>,
    /// What is known of those whose oid is: the order rests with it when the
    /// trigger fires.
    known: HashMap<u64, Placed>,
}

impl Unheld {
    /// Native printed `oid`, if any: what it placed before has a lower one.
    fn close(&mut self, oid: Option<u64>) {
        let Some(oid) = oid else { return };
        for user in self.open.drain() {
            for span in self.oids.get_mut(&user).into_iter().flatten() {
                if span.1 == u64::MAX {
                    span.1 = oid;
                }
            }
        }
    }

    fn may_be(&self, user: User, asset: Asset, target: &OrderRef) -> bool {
        match *target {
            OrderRef::Cloid(c) => self.cloids.contains(&(user, asset, c)),
            OrderRef::Oid(o) => self
                .oids
                .get(&user)
                .is_some_and(|l| l.iter().any(|&(a, z)| (a..z).contains(&o.0))),
        }
    }
}

/// What native's block says of a waiting trigger. The order matters: one
/// block may place and cancel the same one.
enum WaitingNews {
    /// Cancelled or replaced.
    Gone(User, Option<Asset>, OrderRef),
    New(Oid, User, Asset, Placed),
    /// Fired, and rests.
    Fired(User, Oid),
}

/// Legs of orders whose builder fee no known approval covers.
const BUILDER_UNKNOWN: &str = "builder-approval-unknown";
/// Native's answer to a `twapOrder` on a market that does not trade.
const HALTED: &str = "Trading is halted.";
/// Legs of a take-profit and stop-loss group of a form not recorded.
const UNMATCHED_GROUP: &str = "grouped-order";

/// Actions that are not orders and take oids.
const NOT_AN_ORDER: &str = "action-with-oids";

enum Plan {
    /// [`Ctx::Order`], or [`Ctx::Position`] for a `positionTpsl`.
    Order(User, Vec<OrderReq>, Ctx),
    /// `normalTpsl`: an order and its triggers.
    Group(User, Vec<OrderReq>),
    Cancel(User, Vec<CancelReq>, &'static str),
    /// `modify` (`false`) or `batchModify` (`true`).
    Modify(User, Vec<ModifyReq>, bool),
    /// `SetGlobalAction`, or a `perpDeploy` that sets oracle prices: only
    /// its reference prices and the prices marks are made of are used, and
    /// the quotes its answer needs.
    References(Vec<(Asset, Option<Sz>)>, Vec<MarkInput>, Quotes),
    /// `validatorL1UpdateReferenceOracle`: who votes, and the prices.
    Votes(usize, Vec<VoteInput>),
    /// An `order` with no answer for the reason named, or an action of
    /// [`oids_taken`]: its legs only spend their oids.
    OidsOnly {
        legs: u32,
        taker: bool,
        why: &'static str,
    },
    /// `scheduleCancel`, with the time it is due.
    Timer(User, Option<u64>),
    /// `evmRawTx`: [`EvmPool`] answers it.
    Evm,
    /// Answered by [`System`], with the quotes a `setOracle` needs and what
    /// the action does to the margin of accounts.
    System(Quotes, Vec<Change>),
    /// No answer, but what it does to the margin of accounts.
    Moves(Vec<Change>),
    /// [`moves::handles`]: moves money or grants a right, with an answer.
    Money(Vec<Change>),
    Noop,
    /// `twapOrder`: its slices are orders of later blocks.
    Twap,
    /// A `noop` native resolved no user for.
    NoUser,
    Unsupported,
}

impl Plan {
    /// What the engine is given for it.
    fn typed(&self) -> hl_exec::UserAction<'_> {
        match self {
            Plan::OidsOnly { legs, taker, .. } => hl_exec::UserAction::SpendOids {
                legs: *legs,
                taker: *taker,
            },
            Plan::Group(u, l) => hl_exec::UserAction::Group {
                user: *u,
                orders: l,
            },
            Plan::Order(u, l, _) => hl_exec::UserAction::Order {
                user: *u,
                orders: l,
            },
            Plan::Cancel(u, c, _) => hl_exec::UserAction::Cancel {
                user: *u,
                cancels: c,
            },
            Plan::Modify(u, m, _) => hl_exec::UserAction::Modify {
                user: *u,
                modifies: m,
            },
            Plan::References(l, m, _) => hl_exec::UserAction::ReferencePrices(l, m),
            Plan::Votes(voter, given) => hl_exec::UserAction::PriceVotes {
                voter: *voter,
                votes: given,
            },
            Plan::System(_, changes) | Plan::Money(changes) => hl_exec::UserAction::Accounts {
                changes,
                answered: true,
            },
            Plan::Moves(changes) => hl_exec::UserAction::Accounts {
                changes,
                answered: false,
            },
            Plan::Noop | Plan::NoUser | Plan::Evm | Plan::Timer(..) | Plan::Twap => {
                hl_exec::UserAction::Noop
            }
            Plan::Unsupported => hl_exec::UserAction::Unsupported("unsupported"),
        }
    }
}

impl HlExecEngine {
    /// An empty engine over `grids`.
    #[must_use]
    pub fn new(grids: &[AssetGrid]) -> Self {
        let assets: Vec<Asset> = grids.iter().map(|g| g.asset).collect();
        let mut e = Self {
            inner: hl_exec::Engine::new(&assets, Capacity::default(), EngineConfig::default()),
            grids: grids.to_vec(),
            resync_errors: 0,
            last_resync_error: None,
            cloids_lossy: HashSet::new(),
            unheld: Unheld::default(),
            waits: HashMap::new(),
            triggers: false,
            unexplained: HashMap::new(),
            prio_unknown: HashSet::new(),
            block_start_oid: 0,
            undecided: BTreeMap::new(),
            approvals: HashMap::new(),
            builders: HashMap::new(),
            rights: moves::Rights::default(),
            funds: HashMap::new(),
            agents: crate::agents::Agents::default(),
            masters: HashMap::new(),
            accounts: Accounts::default(),
            twaps: Twaps::default(),
            halted: HashSet::new(),
            evm: EvmPool::default(),
            system: System::default(),
            seed_height: None,
            forgotten: None,
            known: None,
            margin: margin::Driver::default(),
            checks: crate::checks::Driver::default(),
        };
        e.set_rules();
        e
    }

    /// Like [`Self::new`], but rejects grids `fmt_fixed` cannot print
    /// (decimals above 19 overflow `10u64.pow`) or that are ambiguous
    /// (a duplicate asset index or coin name).
    ///
    /// # Errors
    /// The first invalid grid entry, described.
    pub fn try_new(grids: &[AssetGrid]) -> Result<Self, String> {
        validate_grids(grids)?;
        Ok(Self::new(grids))
    }

    /// The last block's fills in the order they happened, printed as native's
    /// fills file prints them. Read it before [`Engine::resync`].
    #[must_use]
    pub fn last_fills(&self) -> Vec<FillText> {
        let fills = self.inner.outcome().fills.iter();
        fills
            .filter_map(|f| {
                let g = self.grid(f.asset)?;
                Some(FillText {
                    coin: g.coin.clone(),
                    px: fmt_fixed(f.px.0, g.px_decimals, true),
                    sz: fmt_fixed(f.sz.0, g.sz_decimals, true),
                    taker: f.taker.0,
                    maker: f.maker.0,
                })
            })
            .collect()
    }

    /// Legs left Unsupported by the minimum value rule or for an unknown
    /// builder approval so far: name, count.
    pub fn undecided_legs(&self) -> impl Iterator<Item = (&'static str, u64)> + '_ {
        self.undecided.iter().map(|(&k, &n)| (k, n))
    }

    /// The oid the next order gets.
    #[must_use]
    pub fn next_oid(&self) -> u64 {
        self.inner.next_oid().0
    }

    /// Legs the account rules of `hl_exec::checks` left without an answer so
    /// far: reason, count.
    pub fn abstained_legs(&self) -> impl Iterator<Item = (&'static str, u64)> + '_ {
        self.inner.hook().abstained().iter().copied()
    }

    /// Seeds one approval: `user` lets `builder` take up to `max_fee`, in the
    /// unit of an order's `builder.f`. It replaces the pair's earlier one.
    /// `false`, and no change, when an address does not parse.
    #[must_use]
    pub fn approve_builder(&mut self, user: &str, builder: &str, max_fee: u64) -> bool {
        let pair = parse_user(user).zip(parse_user(builder));
        pair.map(|p| self.approvals.insert(p, max_fee)).is_some()
    }

    /// Adds what native's state says of accounts at the snapshot's height.
    ///
    /// # Errors
    /// Another height than the snapshot's, or an address that does not parse;
    /// then part of `seed` may have been taken.
    pub fn seed_accounts(&mut self, seed: &AccountSeed) -> Result<(), String> {
        if self.seed_height != Some(seed.height) {
            return Err(format!(
                "accounts are of height {}, the snapshot of {:?}",
                seed.height, self.seed_height
            ));
        }
        for (user, builder, max) in &seed.approvals {
            if !self.approve_builder(user, builder, *max) {
                return Err("an approval's address does not parse".into());
            }
        }
        for (builder, micro) in &seed.builders {
            let builder = parse_user(builder).ok_or("a builder's address does not parse")?;
            // A debt is less than any builder may have.
            self.builders
                .insert(builder, u64::try_from(*micro).unwrap_or(0));
        }
        if let Some(agents) = &seed.agents {
            self.agents = crate::agents::Agents::seed(agents, parse_user)?;
        }
        for (user, cents) in &seed.volume_cents {
            let user = parse_user(user).ok_or("a volume's address does not parse")?;
            self.accounts.set_volume(user, *cents);
        }
        self.seed_positions(&seed.positions)?;
        for (sub, master) in &seed.masters {
            let pair = parse_user(sub).zip(parse_user(master));
            let (sub, master) = pair.ok_or("a sub-account's address does not parse")?;
            self.masters.insert(sub, master);
        }
        for family in &seed.siblings {
            let users: Option<Vec<User>> = family.iter().map(|u| parse_user(u)).collect();
            let users = users.ok_or("a child vault's address does not parse")?;
            self.inner.add_family(&users);
        }
        for user in &seed.users {
            let user = parse_user(user).ok_or("a user's address does not parse")?;
            self.inner.set_positions_known(user, true);
        }
        if let Some(evm) = &seed.evm {
            self.evm.seed(evm, address)?;
        }
        let perps = self.grids.iter().filter(|g| g.is_perp());
        let perps: HashMap<&str, Asset> = perps.map(|g| (g.coin.as_str(), g.asset)).collect();
        self.system = System::seed(&seed.system, &seed.users, seed.height, |coin| {
            perps.get(coin).copied()
        })?;
        if let Some(m) = &seed.margin {
            self.seed_margin(m)?;
        }
        if let Some(c) = &seed.checks {
            self.checks = crate::checks::Driver::seed(&mut self.inner, &self.grids, c)?;
        }
        if let Some(t) = &seed.triggers {
            self.seed_triggers(t)?;
        }
        self.seed_twaps(&seed.twaps)
    }

    fn seed_positions(&mut self, positions: &[(String, String, i64)]) -> Result<(), String> {
        for (user, coin, lots) in positions {
            let user = parse_user(user).ok_or("a position's address does not parse")?;
            let g = self.grid_by_coin(coin).filter(|g| g.is_perp());
            let asset = g.ok_or_else(|| format!("no perp {coin}"))?.asset;
            if !self.inner.set_position(user, asset, *lots) {
                return Err(format!("no room for a position on {coin}"));
            }
        }
        Ok(())
    }

    /// Adds running TWAPs.
    ///
    /// # Errors
    /// An id twice, an asset without a grid, an address that does not parse,
    /// or numbers that contradict each other; the ones before it were added.
    pub fn seed_twaps(&mut self, seeds: &[TwapSeed]) -> Result<(), String> {
        for s in seeds {
            let user = parse_user(&s.user).ok_or("a TWAP's address does not parse")?;
            if self.grid(s.asset).is_none() {
                return Err(format!("TWAP {}: no asset {}", s.id, s.asset));
            }
            let t = Twap::from_seed(s, user)
                .ok_or_else(|| format!("TWAP {}: its numbers contradict each other", s.id))?;
            if !self.twaps.add(t) {
                return Err(format!("TWAP {} is there twice", s.id));
            }
        }
        Ok(())
    }

    /// Slices that were due and not run, because a size or position was unknown.
    #[must_use]
    pub fn slices_in_doubt(&self) -> u64 {
        self.twaps.in_doubt
    }

    /// Says that every position of `user` is as set. `false`: no such address.
    pub fn know_positions(&mut self, user: &str) -> bool {
        let user = parse_user(user);
        user.map(|u| self.inner.set_positions_known(u, true))
            .is_some()
    }

    /// The TWAP orders native sends in a block at `now_ns`: id, user, order.
    /// Prices are those before the block.
    fn slices(&mut self, now_ns: u64) -> Vec<(u64, User, OrderReq)> {
        let mut out = Vec::new();
        for t in self.twaps.due(now_ns) {
            let book = self.inner.book(t.asset);
            let best = |s| book.and_then(|b| b.best(s)).map(|p| u128::from(p.0));
            let mid = best(Side::Bid).zip(best(Side::Ask)).map(|(b, a)| b + a);
            let twelve = self.grid(t.asset).map(|g| g.dollars(12));
            let (Some(mid), Some(twelve)) = (mid, twelve) else {
                self.twaps.in_doubt += 1;
                continue;
            };
            if t.paused(mid) {
                continue;
            }
            if t.reduce_only {
                match self.inner.reducible(t.user, t.asset, t.side) {
                    Some(0) => continue,
                    Some(_) => {}
                    None => {
                        self.twaps.in_doubt += 1;
                        continue;
                    }
                }
            }
            let Some((sz, px)) = t.size(now_ns, mid, twelve).zip(t.limit(mid)) else {
                continue;
            };
            let order = OrderReq {
                asset: t.asset,
                side: t.side,
                px: Px(px),
                sz: Sz(sz),
                reduce_only: t.reduce_only,
                tif: Tif::Ioc,
                cloid: None,
                priority: 0,
                pre_reject: None,
                oid_hint: None,
            };
            out.push((t.id, t.user, order));
        }
        out
    }

    /// Takes over the TWAPs native started or stopped in `b`.
    fn note_twaps(&mut self, b: &ReplayBlock) {
        self.twaps.disown();
        let mut started = Vec::new();
        for (a, r) in b.user_actions().iter().zip(b.native_responses()) {
            let status = r.pointer("/response/data/status");
            match a.action_type {
                "twapCancel" if status.is_some_and(|s| s == "success") => {
                    if let Some(id) = a.action.get("t").and_then(Value::as_u64) {
                        self.twaps.cancel(id);
                    }
                }
                "perpDeploy" | "multiSig" => {
                    let deploy = a.action.pointer("/payload/action").unwrap_or(a.action);
                    if deploy.get("haltTrading").is_some() {
                        self.halted.clear();
                    }
                }
                "twapOrder" => {
                    let asset = a.action.pointer("/twap/a").and_then(Value::as_u64);
                    if status.is_some_and(|s| s["error"] == HALTED) {
                        let asset = asset.and_then(|a| u32::try_from(a).ok());
                        self.halted.extend(asset);
                    }
                    let id = status.and_then(|s| s.pointer("/running/twapId"));
                    if let Some(id) = id.and_then(Value::as_u64) {
                        self.twaps.next_id = self.twaps.next_id.max(id.checked_add(1));
                    }
                    let id = id.and_then(Value::as_u64);
                    let seed = id.and_then(|id| self.twap_seed(a.action, id));
                    started.extend(seed.zip(Self::owner(a)));
                }
                _ => {}
            }
        }
        for (seed, user) in started {
            self.twaps.start(seed, user, b.block().time_ns);
        }
    }

    /// The TWAP a `twapOrder` starts as `id`.
    fn twap_seed(&self, action: &Value, id: u64) -> Option<TwapSeed> {
        let t = action.get("twap")?;
        let asset = u32::try_from(t["a"].as_u64()?).ok()?;
        Some(TwapSeed {
            id,
            user: String::new(),
            asset,
            buy: t["b"].as_bool()?,
            lots: lots_of(t["s"].as_str()?, self.grid(asset)?)?,
            secs: t["m"].as_u64()?.checked_mul(60)?,
            reduce_only: t["r"].as_bool()?,
            randomize: t["t"].as_bool()?,
            // Not recorded in an order yet.
            stop: None,
            due_ns: 0,
            slice: 1,
            done: 0,
        })
    }

    /// What native says of a `twapOrder`, and the TWAP it
    /// starts; `before` were
    /// started earlier in the block. In all 193 recorded in blocks
    /// 1232430001..=1232440000 it gives the next id (137), or says that the
    /// market is halted and takes none (56, all with an empty book). It asks
    /// for no margin: 94 of the 137 were refused at their first slice.
    ///
    /// No answer for what was not recorded: under 5 minutes or over 10,080,
    /// worth under 113 dollars, reduce-only, a book without two sides whose
    /// market native did not call halted.
    fn twap_json(&self, action: &Value, before: usize) -> Option<(Value, Option<TwapSeed>)> {
        let t = action.get("twap")?;
        let asset = u32::try_from(t["a"].as_u64()?).ok()?;
        let g = self.grid(asset)?;
        let lots = lots_of(t["s"].as_str()?, g)?;
        t["b"].as_bool()?;
        t["t"].as_bool()?;
        let status = |s: Value| json!({"status": "ok", "response": {"type": "twapOrder", "data": {"status": s}}});
        let book = self.inner.book(asset)?;
        let (bid, ask) = (book.best(Side::Bid), book.best(Side::Ask));
        if bid.is_none() && ask.is_none() && self.halted.contains(&asset) {
            return Some((status(json!({"error": HALTED})), None));
        }
        let twice_mid = u128::from(bid?.0) + u128::from(ask?.0);
        let recorded = (5..=10_080).contains(&t["m"].as_u64()?)
            && !t["r"].as_bool()?
            && twice_mid.checked_mul(u128::from(lots))? >= g.dollars(2 * 113);
        let id = self.twaps.next_id?;
        let id = id.checked_add(u64::try_from(before).ok()?)?;
        let seed = Some(self.twap_seed(action, id).filter(|_| recorded)?);
        Some((status(json!({"running": {"twapId": id}})), seed))
    }

    /// [`Self::twap_json`], adding a TWAP it starts to the block's `started`.
    fn twap_answer(
        &self,
        a: &UserAction<'_>,
        started: &mut Vec<(TwapSeed, User)>,
    ) -> Option<Value> {
        let user = Self::owner(a)?;
        let (said, seed) = self.twap_json(a.action, started.len())?;
        started.extend(seed.map(|s| (s, user)));
        Some(said)
    }

    fn slice_fills(&self, fills: &[NativeFill]) -> Vec<(u64, u64)> {
        let one = |f: &NativeFill| {
            let g = self.grid_by_coin(&f.coin)?;
            Some((f.twap_id?, lots_of(&f.sz, g)?))
        };
        fills.iter().filter_map(one).collect()
    }

    /// The last block's TWAP slices against native's fills of it. Call it
    /// before [`Self::learn_fills`].
    #[must_use]
    pub fn compare_slices(&self, fills: &[NativeFill]) -> SliceCheck {
        self.twaps.compare(&self.slice_fills(fills))
    }

    /// Adds every address native's state holds at the snapshot's height.
    /// Without it an action whose signer is not known has no answer.
    ///
    /// # Errors
    /// Another height than the snapshot's.
    pub fn seed_addresses(&mut self, known: KnownAddresses) -> Result<(), String> {
        if self.seed_height != Some(known.height) {
            return Err(format!(
                "addresses are of height {}, the snapshot of {:?}",
                known.height, self.seed_height
            ));
        }
        self.known = Some(known);
        Ok(())
    }

    /// Native's fills of the block, in order, after [`Engine::resync_block`].
    /// Without this call every account may have traded.
    pub fn learn_fills(&mut self, fills: &[NativeFill]) {
        self.twaps.correct(&self.slice_fills(fills));
        for f in fills {
            // A trigger that fired and filled at once.
            if let Some((oid, user)) = f.oid.zip(parse_user(&f.user)) {
                self.inner.remove_fired(user, Oid(oid));
            }
        }
        self.accounts
            .traders(fills.iter().filter_map(|f| parse_user(&f.user)));
        for f in fills {
            let Some(user) = parse_user(&f.user) else {
                self.inner.forget_positions();
                return;
            };
            let after = self.grid_by_coin(&f.coin).and_then(|g| {
                if !g.is_perp() {
                    return None;
                }
                let lots = |s: &str| i64::try_from(lots_of(s, g)?).ok();
                let start = match f.start_position.strip_prefix('-') {
                    Some(s) => -lots(s)?,
                    None => lots(&f.start_position)?,
                };
                let sz = lots(&f.sz)?;
                let sz = if f.side == "B" { sz } else { -sz };
                Some((g.asset, start.checked_add(sz)?))
            });
            let set = after.is_some_and(|(a, lots)| self.inner.set_position(user, a, lots));
            if !set && self.grid_by_coin(&f.coin).is_none_or(AssetGrid::is_perp) {
                self.inner.set_positions_known(user, false);
            }
        }
    }

    /// What native's fills of the block moved, every side of every fill,
    /// after [`Engine::resync_block`]. Without this call no balance and no
    /// traded volume is known from the next block on.
    pub fn learn_amounts(&mut self, fills: &[crate::checks::FillAmounts]) {
        self.checks.learn(&mut self.inner, &self.grids, fills);
    }

    /// After a block equal to native's: the fees native took for its fills.
    /// `same_fills`: our fills of the block were native's. Without this
    /// call the accounts that traded get no answer on their spot balance.
    pub fn learn_fees(&mut self, fills: &[crate::checks::FillAmounts], same_fills: bool) {
        self.checks
            .learn_fees(&mut self.inner, &self.grids, fills, same_fills);
    }

    /// `fills`: this block's, because they add to the volume that is printed.
    /// The timer itself is not run: all four that came due in the recorded
    /// blocks belonged to users with nothing on the book.
    fn timer_json(
        &self,
        user: User,
        time: Option<u64>,
        now_ms: u64,
        fills: &[hl_exec::Fill],
    ) -> Option<Value> {
        let text = match self.accounts.timer(user, time, now_ms) {
            TimerAnswer::Set => {
                return Some(json!({"status": "ok", "response": {"type": "default"}}));
            }
            TimerAnswer::TooEarly => {
                "Scheduled cancel time too early, must be at least 5 seconds from now.".to_owned()
            }
            TimerAnswer::TooLittleVolume(cents) => {
                let mine = |f: &hl_exec::Fill| f.taker_user == user || f.maker_user == user;
                if fills.iter().any(mine) {
                    return None;
                }
                format!(
                    "Cannot set scheduled cancel time until enough volume traded. \
                     Required: $1000000. Traded: ${}.",
                    fmt_fixed(cents, 2, false)
                )
            }
            TimerAnswer::Unknown => return None,
        };
        Some(json!({"status": "err", "response": text}))
    }

    /// What an approval action changed is not decoded, so its user's approvals
    /// are unknown from its block on; everyone's, when the user is not clear.
    fn forget_approvals(&mut self, a: &UserAction<'_>) {
        let user = match a.action_type {
            "approveBuilderFee" => Self::owner(a),
            "multiSig" => match a.action.pointer("/payload/action/type") {
                Some(Value::String(t)) if t != "approveBuilderFee" => return,
                _ => None,
            },
            _ => return,
        };
        let Some(user) = user else {
            self.approvals.clear();
            self.forgotten = None;
            return;
        };
        let known = &mut self.forgotten;
        self.approvals.retain(|&(owner, builder), &mut max| {
            let keep = owner != user;
            if let (false, Some(l)) = (keep, known.as_mut()) {
                l.push(((owner, builder), max));
            }
            keep
        });
    }

    /// Native's answers say what this block's approvals changed: a refused one
    /// nothing, an accepted one its pair (the end state holds the rate of
    /// every approval accepted in blocks 1232430001..=1232440000).
    fn learn_approvals(&mut self, b: &ReplayBlock) {
        let Some(before) = self.forgotten.take() else {
            return;
        };
        self.approvals.extend(before);
        for (a, answer) in b.user_actions().iter().zip(b.native_responses()) {
            if a.action_type != "approveBuilderFee" || answer["status"] != "ok" {
                continue;
            }
            let text = |k: &str| a.action.get(k).and_then(Value::as_str);
            let Some(pair) = Self::owner(a).zip(text("builder").and_then(parse_user)) else {
                self.approvals.clear();
                return;
            };
            // Percent with three decimals is the unit of an order's fee.
            let max = text("maxFeeRate")
                .and_then(|r| r.strip_suffix('%'))
                .and_then(|r| parse_fixed(r, 3));
            match max {
                Some(max) => self.approvals.insert(pair, max),
                None => self.approvals.remove(&pair),
            };
        }
    }

    /// Whether `user` is known to have approved the order's builder fee. A fee
    /// of 0 needs no approval (7,977 of 7,977 legs with none were accepted in
    /// blocks 1232430001..=1232440000). For a sub-account its master's approval
    /// counts: it covers the fee in all 612 recorded orders with one, by 15
    /// pairs of sub-account and builder.
    fn builder_approved(&self, a: &UserAction<'_>, user: User, fee: &BuilderFee) -> bool {
        let owner = match a.vault_address {
            None => Some(&user),
            Some(_) => self.masters.get(&user),
        };
        let max = owner.and_then(|&o| self.approvals.get(&(o, fee.builder)));
        fee.fee == 0 || max.is_some_and(|&m| fee.fee <= m)
    }

    fn set_rules(&mut self) {
        for g in &self.grids {
            // Outcome markets have none: 991 legs under $10 rested or filled in
            // blocks 1232430001..=1232432000, none was refused for its value.
            let rule = (g.asset < 100_000_000).then(|| g.min_value());
            self.inner.set_min_value(g.asset, rule);
        }
        // The two coins of an outcome match each other: asset 100,000,000 +
        // 10 * outcome + side, side 0 or 1 (Hyperliquid's docs, asset ids;
        // all 602 coins of the seed book of 1232430000 are 301 such pairs,
        // and 960 of 960 recorded fills across books are inside one).
        let outcome = |g: &&AssetGrid| g.asset >= 100_000_000 && g.asset.is_multiple_of(2);
        for g in self.grids.iter().filter(outcome) {
            let same =
                |h: &AssetGrid| h.px_decimals == g.px_decimals && h.sz_decimals == g.sz_decimals;
            let one = 10u64.checked_pow(g.px_decimals);
            if let (Some(h), Some(one)) = (self.grid(g.asset + 1).filter(|h| same(h)), one) {
                let rule = PairRule {
                    one: Px(one),
                    // No leg under 1.00 was recorded on an outcome coin
                    // but one IOC sell of 0.80.
                    min_value: g.dollars(1),
                };
                self.inner.set_pair(g.asset, h.asset, rule);
            }
        }
    }

    fn grid(&self, a: Asset) -> Option<&AssetGrid> {
        self.grids.iter().find(|g| g.asset == a)
    }

    fn grid_by_coin(&self, c: &str) -> Option<&AssetGrid> {
        self.grids.iter().find(|g| g.coin == c)
    }

    /// Whose book an action acts on. Without `vaultAddress` it is native's
    /// `user`. With it, recorded blocks show native's `user` is the vault
    /// address itself (every vault action of 1256340000 and 1256350000), so
    /// the vault owns the order. A `user` that differs from the vault, or an
    /// address that does not parse, has no recorded answer: `None`.
    fn owner(a: &UserAction<'_>) -> Option<User> {
        match (a.vault_address, a.user) {
            (None, u) => u.and_then(parse_user),
            (Some(v), None) => parse_user(v),
            (Some(v), Some(u)) if u.eq_ignore_ascii_case(v) => parse_user(v),
            (Some(_), Some(_)) => None,
        }
    }

    /// The reference prices of a `SetGlobalAction`: the second of each pair in
    /// `pxs`, by perp asset. The list replaces the one before; an empty or
    /// missing one changes nothing.
    fn references(&self, v: &Value) -> Plan {
        let pxs = v.get("pxs").and_then(Value::as_array);
        let Some(pxs) = pxs.filter(|l| !l.is_empty()) else {
            return Plan::Unsupported;
        };
        let marks = self.global_marks(v);
        let perps = self.grids.iter().filter(|g| g.asset < 10_000);
        let clear = |g: &AssetGrid| {
            let pair = pxs.get(usize::try_from(g.asset).ok()?)?;
            g.clear_size(pair.get(1)?.as_str()?)
        };
        Plan::References(
            perps.map(|g| (g.asset, clear(g))).collect(),
            marks,
            Quotes::new(),
        )
    }

    /// Best prices of the dex whose prices a `setOracle` sends.
    fn quotes(&self, action: &Value) -> Quotes {
        let set = system::set_oracle(action);
        let Some(dex) = set.and_then(|s| s.get("dex")?.as_str()) else {
            return Quotes::new();
        };
        let of_dex = |g: &&AssetGrid| {
            let rest = g.coin.strip_prefix(dex);
            rest.is_some_and(|r| r.starts_with(':'))
        };
        let quote = |g: &AssetGrid| {
            let unit = 10u128.checked_pow(system::SCALE.checked_sub(g.px_decimals)?)?;
            let book = self.inner.book(g.asset)?;
            let best = |side| book.best(side).map(|p| u128::from(p.0) * unit);
            Some((g.coin.clone(), (best(Side::Bid), best(Side::Ask))))
        };
        self.grids.iter().filter(of_dex).filter_map(quote).collect()
    }

    /// The position at an action's place: unknown when the account trades the
    /// asset in the block.
    fn position_all_block(&self, user: User, asset: Asset) -> Option<i64> {
        let mine = |f: &hl_exec::Fill| f.taker_user == user || f.maker_user == user;
        let mut fills = self.inner.outcome().fills.iter();
        let traded = fills.any(|f| (f.asset == asset || f.maker_asset == asset) && mine(f));
        self.inner.position(user, asset).filter(|_| !traded)
    }

    /// Whether the account has, or had in the block, an order on the book.
    fn has_order(&self, user: User, asset: Asset) -> bool {
        let mut diffs = self.inner.outcome().diffs.iter();
        diffs.any(|d| d.asset == asset && d.user == user)
            || self.inner.book(asset).is_some_and(|b| {
                [Side::Bid, Side::Ask].into_iter().any(|side| {
                    let mut queues = b.levels(side).map(|px| b.queue(side, px));
                    queues.any(|mut q| q.any(|n| n.user == user))
                })
            })
    }

    fn system_answer(&mut self, a: &UserAction<'_>, quotes: &Quotes, ms: u64) -> Option<Value> {
        let user = Self::owner(a)?;
        let room = self.room_left(user, a);
        // Taken out so that it can ask the engine.
        let mut system = std::mem::take(&mut self.system);
        let held = Holdings {
            position: &|asset| self.position_all_block(user, asset),
            resting: &|asset| self.has_order(user, asset),
            room,
        };
        let answer = system.answer(a, user, ms, quotes, &held);
        self.system = system;
        if a.action_type == "updateIsolatedMargin" {
            return self.isolated_answer(user, a.action).or(answer);
        }
        if a.action_type == "NetChildVaultPositionsAction" {
            // Its effect on the children is not known.
            let children = a.action["childVaultAddresses"].as_array();
            let children = children.into_iter().flatten();
            for child in children.filter_map(|c| parse_user(c.as_str()?)) {
                self.inner.set_positions_known(child, false);
            }
        }
        answer
    }

    /// From the margin state at the action's place.
    fn room_left(&mut self, user: User, a: &UserAction<'_>) -> Option<i128> {
        if a.action_type != "updateLeverage" {
            return None;
        }
        let uid = self.inner.accounts().lookup(&user)?.0;
        let field = |k: &str| u32::try_from(a.action.get(k)?.as_u64()?).ok();
        let (asset, lev) = (field("asset")?, field("leverage")?);
        let margin = self.inner.hook_mut().margin_mut()?;
        margin.lowered(uid, asset, lev)
    }

    fn isolated_answer(&mut self, user: User, v: &Value) -> Option<Value> {
        let uid = self.inner.accounts().lookup(&user)?.0;
        let asset = u32::try_from(v.get("asset")?.as_u64()?).ok()?;
        let ntli = i128::from(v.get("ntli")?.as_i64()?);
        let margin = self.inner.hook_mut().margin_mut()?;
        let answer = margin.asked(uid, asset, ntli)?.answer(ntli)?;
        let text = match answer {
            IsoAnswer::Accepted => {
                return Some(json!({"status": "ok", "response": {"type": "default"}}));
            }
            IsoAnswer::Empty => "Cannot update margin for empty position.",
            IsoAnswer::NoIncrease => {
                "Account does not have sufficient margin available for increase."
            }
            IsoAnswer::NoReduction => "Position does not have sufficient margin for reduction.",
        };
        Some(json!({"status": "err", "response": text}))
    }

    fn plan_order(&self, a: &UserAction<'_>, user: User) -> Plan {
        let v = a.action;
        let fee = match v.get("builder") {
            None | Some(Value::Null) => None,
            Some(b) => match builder_fee(b) {
                Some(f) => Some(f),
                None => return Plan::Unsupported,
            },
        };
        let grouping = v.get("grouping");
        let group = grouping.and_then(Value::as_str);
        let grouped = matches!(group, Some("normalTpsl" | "positionTpsl"));
        let priority = match priority_of(grouping) {
            Some(p) => p,
            None if grouped => 0,
            None => return Plan::Unsupported,
        };
        let Some(legs) = v.get("orders").and_then(Value::as_array) else {
            return Plan::Unsupported;
        };
        let waits = |o: &Value| o["t"].get("trigger").is_some();
        let position = group == Some("positionTpsl") && legs.iter().all(waits);
        // An order that does not wait, then its triggers: 356 recorded.
        let attached = group == Some("normalTpsl")
            && legs
                .split_first()
                .is_some_and(|(o, l)| !waits(o) && !l.is_empty() && l.iter().all(waits));
        let mut out = Vec::with_capacity(legs.len());
        for o in legs {
            let read = self.leg(o, priority, Ctx::Order);
            match read.or_else(|| self.oid_only_leg(o, position)) {
                Some(l) => out.push(l),
                None => return Plan::Unsupported,
            }
        }
        // One leg out of the band refuses the whole order, with one answer
        // (60 of 60 orders with more than one leg, none of them grouped).
        let banned = |l: &OrderReq| l.pre_reject == Some(RejectReason::PriceBand);
        if out.len() > 1 && out.iter().any(banned) {
            if grouped {
                return Plan::Unsupported;
            }
            out.retain(banned);
            out.truncate(1);
        }
        let why = if grouped && !position && !attached {
            UNMATCHED_GROUP
        } else if fee.is_some_and(|f| !self.builder_approved(a, user, &f)) {
            BUILDER_UNKNOWN
        } else {
            return match (attached, position) {
                (true, _) => Plan::Group(user, out),
                (_, true) => Plan::Order(user, out, Ctx::Position),
                _ => Plan::Order(user, out, Ctx::Order),
            };
        };
        // A leg off the grid takes none.
        let spent = out.iter().filter(|l| l.pre_reject.is_none());
        Plan::OidsOnly {
            legs: u32::try_from(spent.count()).unwrap_or(u32::MAX),
            taker: out.iter().any(|l| l.tif != Tif::Alo),
            why,
        }
    }

    fn plan(&self, a: &UserAction<'_>) -> Plan {
        // Sent by the chain itself, so there is no user.
        if a.action_type == "SetGlobalAction" {
            return self.references(a.action);
        }
        if a.action_type == "noop" && a.user.is_none() {
            return Plan::NoUser;
        }
        // Whether native accepts it is not known yet: the prices are taken
        // as set, which the recorded blocks do not contradict.
        // The largest builder dex sends them through a multi-sig.
        let deploy = match a.action_type {
            "perpDeploy" => Some(a.action),
            "multiSig" => a.action.pointer("/payload/action"),
            _ => None,
        };
        if let Some(marks) = deploy.and_then(|d| self.oracle_marks(d)) {
            return Plan::References(Vec::new(), marks, self.quotes(a.action));
        }
        // Its sender is in the transaction, not native's `user`.
        if a.action_type == "evmRawTx" {
            return Plan::Evm;
        }
        if system::handles(a.action_type) {
            let changes = self.margin_changes(a);
            let votes = Some(a).filter(|a| {
                a.action_type == "validatorL1UpdateReferenceOracle" && changes.is_empty()
            });
            if let Some((voter, given)) = votes.and_then(|a| self.price_votes(a)) {
                return Plan::Votes(voter, given);
            }
            return Plan::System(self.quotes(a.action), changes);
        }
        let Some(user) = Self::owner(a) else {
            return Plan::Unsupported;
        };
        let v = a.action;
        match a.action_type {
            "noop" => Plan::Noop,
            "twapOrder" => Plan::Twap,
            "scheduleCancel" => match v.get("time") {
                None | Some(Value::Null) => Plan::Timer(user, None),
                Some(t) => t
                    .as_u64()
                    .map_or(Plan::Unsupported, |t| Plan::Timer(user, Some(t))),
            },
            "order" => self.plan_order(a, user),
            "modify" => match self.modify_leg(v, Ctx::Modify) {
                Some(m) => Plan::Modify(user, vec![m], false),
                None => Plan::Unsupported,
            },
            "batchModify" => {
                let Some(ms) = v.get("modifies").and_then(Value::as_array) else {
                    return Plan::Unsupported;
                };
                let mut out = Vec::with_capacity(ms.len());
                for m in ms {
                    match self.modify_leg(m, Ctx::BatchModify) {
                        Some(l) => out.push(l),
                        None => return Plan::Unsupported,
                    }
                }
                Plan::Modify(user, out, true)
            }
            "cancel" | "cancelByCloid" => {
                let by_cloid = a.action_type == "cancelByCloid";
                let Some(cs) = v.get("cancels").and_then(Value::as_array) else {
                    return Plan::Unsupported;
                };
                let mut out = Vec::with_capacity(cs.len());
                for c in cs {
                    match cancel_of(c, by_cloid) {
                        Some(c) if self.grid(c.asset).is_some() => out.push(c),
                        _ => return Plan::Unsupported,
                    }
                }
                Plan::Cancel(user, out, "cancel")
            }
            ty if moves::handles(ty) => Plan::Money(self.margin_changes(a)),
            _ => match oids_taken(a.action) {
                0 => Plan::Moves(self.margin_changes(a)),
                legs => Plan::OidsOnly {
                    legs,
                    taker: pass_of(a.action_type, a.action) == 2,
                    why: NOT_AN_ORDER,
                },
            },
        }
    }

    /// One leg; a success is `default` whatever it placed (2,068 of 2,087
    /// recorded), a refusal is an action-level error.
    fn single_modify_json(
        &self,
        user: User,
        legs: &[ModifyReq],
        st: &[OrderStatus],
    ) -> Option<Value> {
        match (legs.first(), st.first()) {
            (Some(_), Some(OrderStatus::Placed { .. } | OrderStatus::Waiting { .. }))
                if legs.len() == 1 =>
            {
                Some(json!({"status": "ok", "response": {"type": "default"}}))
            }
            // Recorded on `batchModify` only.
            (_, Some(OrderStatus::Rejected(RejectReason::ModifyChangesOrder))) => None,
            (Some(l), Some(OrderStatus::Rejected(r)))
                if legs.len() == 1 && !self.target_in_doubt(user, l.order.asset, &l.target) =>
            {
                self.grid(l.order.asset)
                    .and_then(|g| modify_refusal(g, *r))
                    .map(|e| json!({"status": "err", "response": e}))
            }
            _ => None,
        }
    }

    /// Whether a target we do not find may still exist at native: the user has
    /// an order whose cloid we do not know, or it is a trigger order that waits.
    fn target_in_doubt(&self, user: User, asset: Asset, target: &OrderRef) -> bool {
        (matches!(target, OrderRef::Cloid(_)) && self.cloids_lossy.contains(&user))
            || self.unheld.may_be(user, asset, target)
    }

    /// Whether a modify names an order that may be reduce-only or not: native
    /// refuses one that changes the flag, so there is no answer.
    fn flag_in_doubt(&self, legs: &[ModifyReq]) -> bool {
        legs.iter()
            .any(|l| matches!(l.target, OrderRef::Oid(o) if self.unexplained.contains_key(&o.0)))
    }

    /// `{"oid": <number or cloid string>, "order": <leg>}`; a modify carries
    /// no grouping, so no priority fee.
    fn modify_leg(&self, m: &Value, ctx: Ctx) -> Option<ModifyReq> {
        let target = match m.get("oid")? {
            Value::Number(n) => OrderRef::Oid(Oid(n.as_u64()?)),
            Value::String(c) => OrderRef::Cloid(parse_cloid(c)?),
            _ => return None,
        };
        Some(ModifyReq {
            target,
            order: {
                let o = m.get("order")?;
                self.leg(o, 0, ctx)
                    .or_else(|| self.oid_only_leg(o, false))?
            },
        })
    }

    /// `None` where native's answer is not modelled or not recorded: the
    /// whole action is then Unsupported.
    fn leg(&self, o: &Value, priority: u64, ctx: Ctx) -> Option<OrderReq> {
        let asset = u32::try_from(o.get("a")?.as_u64()?).ok()?;
        let g = self.grid(asset)?;
        let reduce_only = o.get("r")?.as_bool()?;
        // Recorded on perps only.
        if reduce_only && !g.is_perp() {
            return None;
        }
        let tif = match o.get("t")?.get("limit")?.get("tif")?.as_str()? {
            "Gtc" => Tif::Gtc,
            "Alo" => Tif::Alo,
            "Ioc" => Tif::Ioc,
            // All 1,103 recorded: 1,009 filled and none rested, the rest
            // refused with the texts of an IOC order.
            "FrontendMarket" if matches!(ctx, Ctx::Order) => Tif::Ioc,
            _ => return None,
        };
        let on_grid = |s: &str, dec| match fixed(s, dec) {
            Err(BadNumber::Malformed) => None,
            read => Some(read.ok()),
        };
        let px = on_grid(o.get("p")?.as_str()?, g.px_decimals)?;
        let sz = on_grid(o.get("s")?.as_str()?, g.sz_decimals)?;
        let pre_reject = match (grid_fault(g, px, sz), ctx) {
            (Fault::None, _) => None,
            (Fault::Refused(r), Ctx::Order)
            | (Fault::Refused(r @ RejectReason::ZeroSize), Ctx::BatchModify) => Some(r),
            // Never recorded.
            _ => return None,
        };
        if reduce_only && pre_reject == Some(RejectReason::ZeroSize) {
            return None;
        }
        let pre_reject = match (pre_reject, px.map(|p| self.band(g, p)), ctx) {
            (None, Some(Band::Outside), Ctx::Order) => Some(RejectReason::PriceBand),
            // On a modify it was never recorded.
            (None, Some(Band::Outside | Band::Near), _) => return None,
            (other, ..) => other,
        };
        let (px, sz) = (px.unwrap_or(0), sz.unwrap_or(0));
        // Native would print it as a double that may stand for another size.
        if sz >= SIZE_LIMIT {
            return None;
        }
        let cloid = match o.get("c") {
            None | Some(Value::Null) => None,
            Some(c) => Some(parse_cloid(c.as_str()?)?),
        };
        Some(OrderReq {
            asset,
            side: if o.get("b")?.as_bool()? {
                Side::Bid
            } else {
                Side::Ask
            },
            px: Px(px),
            sz: Sz(sz),
            reduce_only,
            tif,
            cloid,
            priority,
            pre_reject,
            oid_hint: None,
        })
    }

    /// Where a price lies in native's band of 20 times its reference price
    /// either way. That price is not known, but the best bid and ask as the
    /// block begins are close to it: in blocks 1232430001..=1232440000 every
    /// leg from 0.053 to 16.4 times the market was accepted and all 169 below
    /// 0.023 or above 23.5 were refused; between, there is no answer. Outcome
    /// markets have no band.
    fn band(&self, g: &AssetGrid, px: u64) -> Band {
        let book = self.inner.book(g.asset).filter(|_| g.asset < 100_000_000);
        let Some(book) = book else {
            return Band::Inside;
        };
        let best = |side| book.best(side).map(|p| p.0);
        let (bid, ask) = (best(Side::Bid), best(Side::Ask));
        // In thousandths of the best bid, or of the best ask.
        let under = |n: u128| bid.is_some_and(|b| u128::from(px) * 1_000 < u128::from(b) * n);
        let over = |n: u128| ask.is_some_and(|a| u128::from(px) * 1_000 > u128::from(a) * n);
        if under(23) || over(23_500) {
            return Band::Outside;
        }
        if under(53) || over(16_400) {
            return Band::Near;
        }
        Band::Inside
    }

    /// A trigger leg, which waits, or a reduce-only leg we cannot read, which
    /// has no answer. Both spend their oid as native's do (460 of 461 recorded
    /// gaps with refused reduce-only legs, 358 of 362 with waiting triggers).
    /// `None` for a leg we cannot read for another reason, or one off the grid
    /// or of size 0: no recorded answer says what native does with those.
    /// Size 0 of a trigger stands for the whole position when it is sent as
    /// `position` (`positionTpsl`) or is reduce-only (229 of 229 accepted).
    fn oid_only_leg(&self, o: &Value, position: bool) -> Option<OrderReq> {
        let mut plain = o.clone();
        let trigger = o.get("t")?.get("trigger").is_some();
        if !trigger && o.get("r")?.as_bool() != Some(true) {
            return None;
        }
        plain["r"] = false.into();
        if trigger {
            plain["t"] = json!({"limit": {"tif": "Gtc"}});
        }
        let whole = trigger && (position || o.get("r")?.as_bool() == Some(true));
        let none = whole && fixed(o.get("s")?.as_str()?, 0).ok() == Some(0);
        if none {
            plain["s"] = "1".into();
        }
        let leg = self.leg(&plain, 0, Ctx::Order)?;
        let banned = trigger && leg.pre_reject == Some(RejectReason::PriceBand);
        (banned || leg.pre_reject.is_none()).then_some(OrderReq {
            reduce_only: o.get("r")?.as_bool()?,
            tif: if trigger { Tif::Trigger } else { Tif::Other },
            sz: if none { Sz(0) } else { leg.sz },
            ..leg
        })
    }

    /// One leg's status in native's shape. Every shape and text here was
    /// read from recorded blocks (counts in the tests and the PR); a status
    /// with no recorded shape is `None` (the action is then Unsupported).
    fn leg_json(
        &self,
        leg: Option<&OrderReq>,
        asset: Asset,
        s: OrderStatus,
        ctx: Ctx,
    ) -> Option<Value> {
        let g = self.grid(asset)?;
        let cloid = leg.and_then(|l| l.cloid);
        let with_cloid = |mut inner: Value| {
            if let Some(c) = cloid {
                inner["cloid"] = json!(format!("0x{:032x}", c.0));
            }
            inner
        };
        match (ctx, s) {
            // A leg that filled anything answers `filled` with the filled
            // part, also when the rest then rests (10 of 10 recorded GTCs).
            (
                Ctx::Order,
                OrderStatus::Placed {
                    oid,
                    filled,
                    notional,
                    ..
                },
            ) if filled.0 > 0 => {
                let avg = u64::try_from(notional / u128::from(filled.0)).ok()?;
                Some(json!({"filled": with_cloid(json!({
                    "totalSz": fmt_fixed(filled.0, g.sz_decimals, true),
                    "avgPx": fmt_fixed(avg, g.px_decimals, true),
                    "oid": oid.0}))}))
            }
            // A modify leg that fills was never recorded: no guess.
            (
                Ctx::Order | Ctx::BatchModify,
                OrderStatus::Placed {
                    oid,
                    filled,
                    rested,
                    ..
                },
            ) if filled.0 == 0 && rested.0 > 0 => {
                Some(json!({"resting": with_cloid(json!({"oid": oid.0}))}))
            }
            // A trigger order: 3,248 legs `resting`, 437 `waitingForTrigger`.
            (Ctx::Order | Ctx::BatchModify, OrderStatus::Waiting { oid }) => {
                Some(json!({"resting": with_cloid(json!({"oid": oid.0}))}))
            }
            (Ctx::Position, OrderStatus::Waiting { .. }) => Some(json!("waitingForTrigger")),
            (Ctx::Cancel, OrderStatus::Cancelled) => Some(json!("success")),
            (Ctx::Order, OrderStatus::Rejected(RejectReason::AloWouldCross { bid, ask })) => {
                let t = bbo_text(g, bid, ask)?;
                Some(
                    json!({"error": format!("Post only order would have immediately matched, bbo was {t}. asset={asset}")}),
                )
            }
            // 64 + 51 legs on outcome coins, blocks 1232430001..=1232440000.
            (Ctx::Order, OrderStatus::Rejected(RejectReason::AloWouldCrossPartner)) => Some(
                json!({"error": format!("Post only order would have immediately matched. asset={asset}")}),
            ),
            (Ctx::Order, OrderStatus::Rejected(RejectReason::IocNoMatch)) => Some(json!({"error":
                format!("Order could not immediately match against any resting orders. asset={asset}")})),
            (Ctx::Order, OrderStatus::Rejected(RejectReason::MinValue)) => {
                let min = if g.is_spot() { "10 USDC" } else { "$10" };
                Some(
                    json!({"error": format!("Order must have minimum value of {min}. asset={asset}")}),
                )
            }
            // Never recorded on a spot pair.
            (Ctx::BatchModify, OrderStatus::Rejected(RejectReason::MinValue)) => (!g.is_spot())
                .then(|| {
                    json!({"error":
                    "Error placing new order during modify: Order must have minimum value of $10."})
                }),
            (Ctx::Order, OrderStatus::Rejected(r)) => {
                static_refusal(r, asset).map(|e| json!({"error": e}))
            }
            (Ctx::Cancel, OrderStatus::Rejected(RejectReason::UnknownOrder)) => {
                Some(json!({"error":
                format!("Order was never placed, already canceled, or filled. asset={asset}")}))
            }
            (Ctx::BatchModify, OrderStatus::Rejected(RejectReason::ZeroSize)) => {
                Some(json!({"error": ZERO_SIZE}))
            }
            (Ctx::BatchModify, OrderStatus::Rejected(r)) => {
                modify_refusal(g, r).map(|e| json!({"error": e}))
            }
            _ => None,
        }
    }

    /// Decided by who signed, from our own table of addresses. Native's `user`
    /// only withholds an answer: a known signer it resolved nobody for is a
    /// case we have no rule for. Without the table the signer is not checked.
    fn noop_json(&self, a: &UserAction<'_>, ms: u64) -> Option<Value> {
        let resolved = a.user.is_some();
        let signer = match &self.known {
            Some(known) => signer_of(a, ms, known)?,
            None => Signer::Known,
        };
        match signer {
            Signer::Known => {
                resolved.then(|| json!({"status": "ok", "response": {"type": "default"}}))
            }
            Signer::Unknown(s) => {
                let text = format!("User or API Wallet {} does not exist.", fmt_user(User(s)));
                Some(json!({"status": "err", "response": text}))
            }
        }
    }

    /// What native says of an order with attached triggers (356 recorded): the
    /// order's own status, and for each trigger that it waits for the order to
    /// fill, or for its price once any of it has. A refused order stands alone.
    fn group_json(&self, legs: &[OrderReq], st: &[OrderStatus]) -> Option<Value> {
        let (leg, s) = legs.first().zip(st.first())?;
        let mut all = vec![self.leg_json(Some(leg), leg.asset, *s, Ctx::Order)?];
        if let OrderStatus::Placed { filled, .. } = s {
            let text = if filled.0 > 0 {
                "waitingForTrigger"
            } else {
                "waitingForFill"
            };
            for t in st.iter().skip(1) {
                matches!(t, OrderStatus::Waiting { .. }).then(|| all.push(json!(text)))?;
            }
            if all.len() != legs.len() {
                return None;
            }
        }
        Some(json!({"status": "ok", "response": {"type": "order", "data": {"statuses": all}}}))
    }

    fn diff_json(&self, d: &hl_exec::BookDiff) -> Option<BookDiff> {
        let g = self.grid(d.asset)?;
        let sz = |s: Sz| fmt_fixed(s.0, g.sz_decimals, true);
        Some(BookDiff {
            user: fmt_user(d.user),
            oid: d.oid.0,
            coin: g.coin.clone(),
            px: fmt_fixed(d.px.0, g.px_decimals, true),
            side: Some(match d.side {
                Side::Bid => NodeSide::Bid,
                Side::Ask => NodeSide::Ask,
            }),
            raw_book_diff: match d.kind {
                XDiff::New {
                    sz: s,
                    insert_before,
                } => DiffKind::New {
                    sz: sz(s),
                    insert_before: insert_before.map(|o| o.0),
                },
                XDiff::Update { orig, new } => DiffKind::Update {
                    orig_sz: sz(orig),
                    new_sz: sz(new),
                },
                XDiff::Remove => DiffKind::Remove,
            },
        })
    }
}

/// The oid native assigns next, and where the number came from. Native's
/// `l4Snapshots` does not hold the counter, so it is never guessed silently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextOid {
    /// The counter.
    pub oid: u64,
    /// How it was obtained, printed in the report.
    pub source: String,
}

impl NextOid {
    /// An explicit input (`--seed-next-oid`).
    #[must_use]
    pub fn given(oid: u64) -> Self {
        Self {
            oid,
            source: "given as input".into(),
        }
    }

    /// The smallest oid native's own data shows in the first block that shows
    /// any (a resting or filled status, or a `new` diff). Exact only when the
    /// first oid the block spent is on one of those; oids spent on legs that
    /// printed none (rejects) before it would make it too high, and the
    /// report says "derived" so nobody reads it as read from the node.
    #[must_use]
    pub fn derive(blocks: &[crate::replay::ReplayBlock]) -> Option<Self> {
        Self::derive_from(blocks)
    }

    /// [`NextOid::derive`] over blocks that are read one at a time; stops at
    /// the first block that has an oid.
    pub fn derive_from<B: std::borrow::Borrow<crate::replay::ReplayBlock>>(
        blocks: impl IntoIterator<Item = B>,
    ) -> Option<Self> {
        blocks.into_iter().find_map(|b| {
            let b = b.borrow();
            let mut oids = Vec::new();
            for r in b.native_responses() {
                let st = r
                    .pointer("/response/data/statuses")
                    .and_then(Value::as_array);
                for x in st.into_iter().flatten() {
                    let o = x.get("resting").or_else(|| x.get("filled"));
                    oids.extend(o.and_then(|o| o.get("oid")).and_then(Value::as_u64));
                }
            }
            oids.extend(
                b.native_diffs()
                    .iter()
                    .filter(|d| matches!(d.raw_book_diff, DiffKind::New { .. }))
                    .map(|d| d.oid),
            );
            oids.into_iter().min().map(|oid| Self {
                oid,
                source: format!(
                    "derived from block {} native data (smallest oid seen)",
                    b.height()
                ),
            })
        })
    }
}

/// What loading a snapshot did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeedReport {
    /// Snapshot height.
    pub height: u64,
    /// Orders loaded.
    pub loaded: u64,
    /// Trigger orders left out.
    pub trigger: u64,
    /// Reduce-only orders left out.
    pub reduce_only: u64,
    /// Orders of a coin with no grid left out.
    pub unknown_coin: u64,
    /// Orders whose price or size is off the grid or whose cloid is malformed.
    pub unconvertible: u64,
    /// Loaded orders with no known priority fee (ranked 0; the snapshot has none).
    pub priority_unknown: u64,
    /// The oid counter.
    pub next_oid: u64,
    /// Where it came from.
    pub next_oid_source: String,
}

impl SeedReport {
    /// Orders in the snapshot the engine does not hold.
    #[must_use]
    pub fn skipped(&self) -> u64 {
        self.trigger + self.unknown_coin + self.unconvertible
    }

    /// Report lines.
    #[must_use]
    pub fn to_text(&self) -> String {
        format!(
            "seed: snapshot height {}, orders loaded {} (reduce-only {}), not held {} (trigger {}, unknown coin {}, off grid {}), priority unknown {}\nseed: next oid {} ({})\n",
            self.height, self.loaded, self.reduce_only, self.skipped(), self.trigger,
            self.unknown_coin, self.unconvertible, self.priority_unknown, self.next_oid,
            self.next_oid_source
        )
    }
}

/// Result of comparing the whole book with a native snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndCheck {
    /// Books compared (one per grid).
    pub books: u64,
    /// Native orders compared.
    pub orders: u64,
    /// Of those, orders whose reduce-only flag, cloid or priority we know we
    /// do not know, so not all of it was compared.
    pub in_doubt: u64,
    /// The first difference, `None` when none was found.
    pub difference: Option<String>,
}

impl EndCheck {
    /// Passed only when at least one book was compared and none differed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.books > 0 && self.difference.is_none()
    }

    /// Report line.
    #[must_use]
    pub fn to_text(&self) -> String {
        let head = format!(
            "end check: {} books, {} orders compared (flag, cloid or priority unknown for {})",
            self.books, self.orders, self.in_doubt
        );
        match (&self.difference, self.books) {
            (None, 0) => format!("{head}; end check FAILED: no book was compared\n"),
            (None, _) => format!("{head}; end check passed: whole book equals native's\n"),
            (Some(d), _) => format!("{head}; end check FAILED: first difference: {d}\n"),
        }
    }
}

/// `(price ticks, oid, user, size lots)` of one order.
type Row = (u64, u64, User, u64);

/// Reduce-only flag, cloid and priority of one order; `None` is unknown.
type Kept = (Option<bool>, Option<Option<Cloid>>, Option<u64>);

impl HlExecEngine {
    /// Starts from native's `l4Snapshots` at `snapshot_height`: every
    /// resting order with its cloid, placement time and queue place (each
    /// side in the listed order), and the oid counter `next`. Trigger
    /// orders and orders of a coin with no grid are not held;
    /// they are counted in the report, never dropped silently.
    ///
    /// # Errors
    /// The grids are invalid, the snapshot's height is not `snapshot_height`, or the engine refuses
    /// the load (duplicate oid, counter not above every resting oid).
    pub fn from_snapshot(
        grids: &[AssetGrid],
        snap: &L4Snapshot,
        snapshot_height: u64,
        next: &NextOid,
    ) -> Result<(Self, SeedReport), String> {
        if snap.height != snapshot_height {
            return Err(format!(
                "seed snapshot is at height {}, --snapshot-height is {snapshot_height}",
                snap.height
            ));
        }
        validate_grids(grids)?;
        let mut rep = SeedReport {
            height: snap.height,
            next_oid: next.oid,
            next_oid_source: next.source.clone(),
            ..SeedReport::default()
        };
        let mut orders = Vec::new();
        let mut unheld = Unheld::default();
        let mut waiting = Vec::new();
        for book in &snap.books {
            let g = grids.iter().find(|g| g.coin == book.coin);
            for (listed, list) in [(Side::Bid, &book.bids), (Side::Ask, &book.asks)] {
                for o in list {
                    let Some(g) = g else {
                        rep.unknown_coin += 1;
                        continue;
                    };
                    if o.is_trigger {
                        rep.trigger += 1;
                        if let Some(u) = parse_user(&o.user) {
                            let c = o.cloid.as_deref().and_then(parse_cloid);
                            // A cloid that does not parse: as if not known.
                            if c.is_some() == o.cloid.is_some() {
                                let of = Placed {
                                    cloid: c,
                                    prio: o.priority,
                                    reduce_only: o.reduce_only,
                                };
                                unheld.known.insert(o.oid, of);
                                waiting.push((Oid(o.oid), u, g.asset, of));
                            } else {
                                let l = unheld.oids.entry(u).or_default();
                                l.push((o.oid, o.oid.saturating_add(1)));
                            }
                        }
                    } else if let Some(r) = resting_of(g, o, listed) {
                        rep.reduce_only += u64::from(o.reduce_only);
                        rep.priority_unknown += u64::from(o.priority.is_none());
                        orders.push(r);
                    } else {
                        rep.unconvertible += 1;
                    }
                }
            }
        }
        rep.loaded = u64::try_from(orders.len()).unwrap_or(u64::MAX);
        let assets: Vec<Asset> = grids.iter().map(|g| g.asset).collect();
        let inner = hl_exec::Engine::from_l4_snapshot(
            &assets,
            orders,
            Some(Oid(next.oid)),
            Capacity::default(),
            EngineConfig::default(),
        )
        .map_err(|e| format!("seed load: {e:?}"))?;
        let mut e = Self {
            inner,
            grids: grids.to_vec(),
            resync_errors: 0,
            last_resync_error: None,
            cloids_lossy: HashSet::new(),
            unheld: Unheld::default(),
            waits: HashMap::new(),
            triggers: false,
            unexplained: HashMap::new(),
            prio_unknown: HashSet::new(),
            block_start_oid: 0,
            undecided: BTreeMap::new(),
            approvals: HashMap::new(),
            builders: HashMap::new(),
            rights: moves::Rights::default(),
            funds: HashMap::new(),
            agents: crate::agents::Agents::default(),
            masters: HashMap::new(),
            twaps: Twaps::default(),
            halted: HashSet::new(),
            accounts: Accounts::default(),
            evm: EvmPool::default(),
            system: System::default(),
            margin: margin::Driver::default(),
            seed_height: Some(snap.height),
            forgotten: None,
            known: None,
            checks: crate::checks::Driver::default(),
        };
        e.unheld = unheld;
        for (oid, user, asset, of) in waiting {
            let (cloid, reduce_only) = (of.cloid, of.reduce_only);
            if !e.inner.add_waiting(oid, user, asset, cloid, reduce_only) {
                return Err(format!("trigger order {}: no asset {asset}", oid.0));
            }
        }
        e.set_rules();
        Ok((e, rep))
    }

    /// Compares every grid's whole book, queue order included, with `snap`.
    /// `last_height` is the last replayed height; a snapshot at another
    /// height is a difference. A native book of a coin with no grid that has
    /// orders is a difference too: it was not compared.
    #[must_use]
    pub fn end_check(&self, snap: &L4Snapshot, last_height: Option<u64>) -> EndCheck {
        let mut c = EndCheck::default();
        if last_height != Some(snap.height) {
            c.difference = Some(format!(
                "end snapshot is at height {}, last replayed height is {last_height:?}",
                snap.height
            ));
            return c;
        }
        for g in &self.grids {
            let native = snap.book(&g.coin);
            for (side, name) in [(Side::Bid, "bid"), (Side::Ask, "ask")] {
                let theirs: Vec<Row> = native
                    .map(|b| if side == Side::Bid { &b.bids } else { &b.asks })
                    .into_iter()
                    .flatten()
                    .filter(|o| !o.is_trigger)
                    .filter_map(|o| row_of(g, o))
                    .collect();
                let kept: HashMap<u64, Kept> = native
                    .map(|b| if side == Side::Bid { &b.bids } else { &b.asks })
                    .into_iter()
                    .flatten()
                    .map(|o| {
                        let cloid = o.cloid.as_deref().map(parse_cloid);
                        let cloid = cloid.map_or(Some(None), |c| c.map(Some));
                        (o.oid, (Some(o.reduce_only), cloid, o.priority))
                    })
                    .collect();
                let raw = native
                    .map(|b| if side == Side::Bid { &b.bids } else { &b.asks })
                    .map_or(0, |l| l.iter().filter(|o| !o.is_trigger).count());
                c.orders += u64::try_from(raw).unwrap_or(u64::MAX);
                if theirs.len() != raw && c.difference.is_none() {
                    c.difference =
                        Some(format!("{} {name}: a native order is off the grid", g.coin));
                }
                // Native's own order within each price, stable by price.
                let mut by_px: BTreeMap<u64, Vec<Row>> = BTreeMap::new();
                for r in theirs {
                    by_px.entry(r.0).or_default().push(r);
                }
                let theirs: Vec<Row> = by_px.into_values().flatten().collect();
                let mut ours: Vec<Row> = Vec::new();
                if let Some(b) = self.inner.book(g.asset) {
                    let mut pxs: Vec<Px> = b.levels(side).collect();
                    pxs.sort_by_key(|p| p.0);
                    for p in pxs {
                        for n in b.queue(side, p) {
                            ours.push((n.px.0, n.oid.0, n.user, n.sz.0));
                            let know = !self.unexplained.contains_key(&n.oid.0);
                            let prio = know && !self.prio_unknown.contains(&n.oid.0);
                            c.in_doubt += u64::from(!prio);
                            let held: Kept = (
                                know.then_some(n.reduce_only),
                                know.then_some(n.cloid),
                                prio.then_some(n.prio),
                            );
                            let theirs = kept.get(&n.oid.0);
                            if c.difference.is_none() && theirs.is_some_and(|t| differs(&held, t)) {
                                c.difference = Some(format!(
                                    "{} {name} oid {}: reduce-only, cloid, priority: \
                                     ours {held:?}, native {theirs:?}",
                                    g.coin, n.oid.0
                                ));
                            }
                        }
                    }
                }
                if c.difference.is_none() {
                    c.difference = first_difference(&g.coin, name, g, &ours, &theirs);
                }
            }
            if native.is_some() {
                c.books += 1;
            } else if c.difference.is_none() {
                c.difference = Some(format!(
                    "{}: the snapshot has no book for this grid",
                    g.coin
                ));
            }
        }
        for b in &snap.books {
            let n = b
                .bids
                .iter()
                .chain(&b.asks)
                .filter(|o| !o.is_trigger)
                .count();
            if n > 0 && !self.grids.iter().any(|g| g.coin == b.coin) && c.difference.is_none() {
                c.difference = Some(format!(
                    "{}: {n} native orders in a book with no grid, not compared",
                    b.coin
                ));
            }
        }
        c
    }

    /// Orders loaded or resynced in with no known priority fee.
    #[must_use]
    pub fn priority_unknown(&self) -> u64 {
        self.inner.priority_unknown()
    }
}

/// One leg of a `cancel` or `cancelByCloid`.
fn cancel_of(c: &Value, by_cloid: bool) -> Option<CancelReq> {
    let (asset, target) = if by_cloid {
        let cloid = parse_cloid(c.get("cloid")?.as_str()?)?;
        (c.get("asset")?, OrderRef::Cloid(cloid))
    } else {
        (c.get("a")?, OrderRef::Oid(Oid(c.get("o")?.as_u64()?)))
    };
    let asset = u32::try_from(asset.as_u64()?).ok()?;
    Some(CancelReq { asset, target })
}

/// The orders a `modify` or `batchModify` replaces; none if one cannot be read.
fn targets(action: &Value) -> Vec<OrderRef> {
    let read = |m: &Value| match m.get("oid")? {
        Value::Number(n) => Some(OrderRef::Oid(Oid(n.as_u64()?))),
        Value::String(c) => Some(OrderRef::Cloid(parse_cloid(c)?)),
        _ => None,
    };
    let many = action["modifies"].as_array();
    let all = many.map_or(std::slice::from_ref(action), Vec::as_slice);
    all.iter()
        .map(read)
        .collect::<Option<_>>()
        .unwrap_or_default()
}

/// Whether a part both sides know differs.
fn differs(a: &Kept, b: &Kept) -> bool {
    fn part<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
        a.zip(b).is_some_and(|(a, b)| a != b)
    }
    part(a.0, b.0) || part(a.1, b.1) || part(a.2, b.2)
}

fn row_of(g: &AssetGrid, o: &SnapshotOrder) -> Option<Row> {
    Some((
        parse_fixed(&o.limit_px, g.px_decimals)?,
        o.oid,
        parse_user(&o.user)?,
        lots_of(&o.sz, g)?,
    ))
}

/// Lots from which on a double may stand for more than one size.
const SIZE_LIMIT: u64 = 1 << 53;

/// A size native printed, `None` from [`SIZE_LIMIT`] on.
fn lots_of(s: &str, g: &AssetGrid) -> Option<u64> {
    parse_printed(s, g.sz_decimals).filter(|&lots| lots < SIZE_LIMIT)
}

fn resting_of(g: &AssetGrid, o: &SnapshotOrder, side: Side) -> Option<RestingOrder> {
    let (px, oid, user, sz) = row_of(g, o)?;
    let cloid = match &o.cloid {
        None => None,
        Some(c) => Some(parse_cloid(c)?),
    };
    Some(RestingOrder {
        asset: g.asset,
        user,
        oid: Oid(oid),
        side,
        px: Px(px),
        sz: Sz(sz),
        cloid,
        t_ms: o.timestamp_ms.unwrap_or(0),
        prio: o.priority,
        reduce_only: o.reduce_only,
    })
}

fn first_difference(
    coin: &str,
    side: &str,
    g: &AssetGrid,
    ours: &[Row],
    theirs: &[Row],
) -> Option<String> {
    let show = |r: Option<&Row>| {
        r.map_or("none".to_owned(), |r| {
            format!(
                "oid {} px {} sz {} user {}",
                r.1,
                fmt_fixed(r.0, g.px_decimals, false),
                fmt_fixed(r.3, g.sz_decimals, false),
                fmt_user(r.2)
            )
        })
    };
    let i = (0..ours.len().max(theirs.len())).find(|&i| ours.get(i) != theirs.get(i))?;
    Some(format!(
        "{coin} {side} position {i} (of ours {}, native {}): ours {}, native {}",
        ours.len(),
        theirs.len(),
        show(ours.get(i)),
        show(theirs.get(i))
    ))
}

impl Engine for HlExecEngine {
    fn execute_block(&mut self, block_time_ns: u64, actions: &[UserAction<'_>]) -> BlockOutcome {
        self.run_block(block_time_ns, actions, None)
    }

    fn execute_block_bundled(
        &mut self,
        block_time_ns: u64,
        actions: &[UserAction<'_>],
        bundle_lens: &[u32],
    ) -> BlockOutcome {
        self.run_block(block_time_ns, actions, Some(bundle_lens))
    }

    fn resync(&mut self, _height: u64, native_diffs: &[BookDiff]) {
        self.evm.correct(&[]);
        self.resync_diffs(native_diffs, &HashMap::new());
    }

    fn resync_block(&mut self, b: &ReplayBlock, out: &BlockOutcome) {
        self.accounts.corrected();
        self.evm.correct(b.native_responses());
        let placed = self.placed(b);
        let next = self.native_next_oid(b, out, &placed);
        let waiting = self.note_waiting(b, out);
        self.learn_approvals(b);
        self.learn_rights(b, true);
        self.note_twaps(b);
        let both = b.user_actions().into_iter().zip(b.native_responses());
        let of = both.filter_map(|(a, native)| Some((Self::owner(&a)?, a.action, native)));
        self.system.learn(of);
        self.checks
            .settle(&mut self.inner, &b.user_actions(), b.native_responses());
        self.resync_diffs(b.native_diffs(), &placed);
        if self.last_resync_error.is_none() {
            for (&oid, _) in placed.iter().filter(|(_, p)| p.reduce_only) {
                self.inner.set_reduce_only(Oid(oid));
            }
        }
        for news in waiting {
            match news {
                WaitingNews::Gone(user, asset, target) => {
                    self.inner.remove_waiting(user, asset, target);
                }
                WaitingNews::New(oid, user, asset, of) => {
                    let (cloid, reduce_only) = (of.cloid, of.reduce_only);
                    self.inner.add_waiting(oid, user, asset, cloid, reduce_only);
                }
                WaitingNews::Fired(user, oid) => {
                    self.inner.remove_fired(user, oid);
                }
            }
        }
        self.learn_triggers(b);
        // Outright, also downwards: an earlier estimate may have been high.
        self.inner.set_next_oid(Oid(next));
    }

    fn resync_errors(&self) -> u64 {
        self.resync_errors
    }
}

impl HlExecEngine {
    /// Notes the block's first oid and reads its actions.
    fn begin(&mut self, block_time_ns: u64, actions: &[UserAction<'_>]) -> Vec<Plan> {
        self.block_start_oid = self.inner.next_oid().0;
        if self.accounts.begin() {
            self.inner.forget_positions();
        }
        self.system.begin(block_time_ns);
        self.forgotten = Some(Vec::new());
        self.agents.begin();
        self.read_rights(actions);
        // First: noting them puts every balance they name in doubt.
        self.funds = self.read_funds(actions);
        self.checks.note(&mut self.inner, actions);
        for a in actions {
            self.forget_approvals(a);
            if let Some(known) = &mut self.known {
                known.note(a);
            }
        }
        actions.iter().map(|a| self.plan(a)).collect()
    }

    /// Runs `slices` as a bundle of their own, then the actions `plans` stand for.
    fn execute(
        &mut self,
        ms: u64,
        slices: &[(u64, User, OrderReq)],
        plans: &[Plan],
        actions: &[UserAction<'_>],
        bundle_lens: Option<&[u32]>,
    ) -> hl_exec::BlockOutcome {
        let own = slices.len();
        let slice = |(_, user, order): &(u64, User, OrderReq)| (*user, *order);
        let sent: Vec<(User, OrderReq)> = slices.iter().map(slice).collect();
        let typed: Vec<hl_exec::UserAction<'_>> = sent
            .iter()
            .map(|(user, order)| hl_exec::UserAction::Slice { user: *user, order })
            .chain(plans.iter().map(Plan::typed))
            .collect();
        let expiry: Vec<Option<u64>> = std::iter::repeat_n(None, own)
            .chain(actions.iter().map(|a| a.expires_after))
            .collect();
        match bundle_lens {
            None => self.inner.execute_block_with_expiry(ms, &typed, &expiry),
            Some(l) if own == 0 => self.inner.execute_block_bundled(ms, &typed, &expiry, l),
            Some(l) => {
                let first = u32::try_from(own).unwrap_or(u32::MAX);
                let lens: Vec<u32> = std::iter::once(first).chain(l.iter().copied()).collect();
                self.inner.execute_block_bundled(ms, &typed, &expiry, &lens)
            }
        }
        .clone()
    }

    /// Books what the TWAP orders `slices`, the first actions of `out`, filled.
    fn slices_sent(&mut self, slices: &[(u64, User, OrderReq)], out: &hl_exec::BlockOutcome) {
        for (i, (id, ..)) in slices.iter().enumerate() {
            let mut done = 0;
            for s in out.statuses_of(i) {
                if let OrderStatus::Placed { filled, .. } = s {
                    done = filled.0;
                }
                if *s == OrderStatus::Rejected(RejectReason::InsufficientMargin) {
                    self.twaps.end(*id);
                }
            }
            self.twaps.sent(*id, done);
        }
    }

    /// `bundle_lens`: `None` runs the actions in the order given; `Some`
    /// runs native's three passes inside each bundle.
    fn run_block(
        &mut self,
        block_time_ns: u64,
        actions: &[UserAction<'_>],
        bundle_lens: Option<&[u32]>,
    ) -> BlockOutcome {
        let plans = self.begin(block_time_ns, actions);
        let slices = self.slices(block_time_ns);
        let own = slices.len();
        let ms = block_time_ns / 1_000_000;
        self.margin_begin(ms);
        let out = self.execute(ms, &slices, &plans, actions, bundle_lens);
        self.slices_sent(&slices, &out);
        for s in &out.statuses {
            if let OrderStatus::Undecided(u) = s {
                *self.undecided.entry(u.name()).or_default() += 1;
            }
        }
        self.waits.clear();
        let expired = |i: usize| out.responses.get(own + i).is_some_and(|r| r.expired);
        let sent = actions.iter().enumerate().map(|(i, a)| (a, expired(i)));
        let mut evm = self.evm.run(ms, sent, address);
        let mut results = Vec::with_capacity(actions.len());
        let mut new_twaps = Vec::new();
        for (i, p) in plans.iter().enumerate() {
            let r = out.responses.get(own + i).copied().unwrap_or_default();
            let st = out.statuses_of(own + i);
            if let (Plan::OidsOnly { legs, why, .. }, false) = (p, r.expired) {
                *self.undecided.entry(why).or_default() += u64::from(*legs);
            }
            for (leg, s) in st.iter().enumerate() {
                if let OrderStatus::Waiting { oid } = s {
                    self.waits.insert((i, leg), oid.0);
                }
            }
            let legs_n = match p {
                Plan::Order(_, l, _) => l.len(),
                Plan::Cancel(_, l, _) => l.len(),
                Plan::Modify(_, l, _) => l.len(),
                _ => st.len(),
            };
            let res = match p {
                // Which of the two refusals native gives is not recorded.
                Plan::NoUser if r.expired => None,
                _ if r.expired => Some(json!({"status": "err", "response": "Action already expired"})),
                _ if r.unsupported => None,
                _ if st.len() != legs_n => None,
                // `a: true` (always_place): the docs say the new order is placed
                // also when the old one is gone. The engine did not place it.
                Plan::Modify(..)
                    if actions[i].action.get("a").and_then(Value::as_bool) == Some(true)
                        && st.contains(&OrderStatus::Rejected(RejectReason::ModifyUnknownOrder)) =>
                {
                    None
                }
                Plan::Modify(_, legs, _) if self.flag_in_doubt(legs) => None,
                Plan::Noop | Plan::NoUser => self.noop_json(&actions[i], ms),
                Plan::Evm => evm.get_mut(i).and_then(Option::take),
                Plan::Timer(user, time) => self.timer_json(*user, *time, ms, &out.fills),
                Plan::References(_, _, quotes) | Plan::System(quotes, _) => self.system_answer(&actions[i], quotes, ms),
                Plan::Votes(..) => self.system_answer(&actions[i], &Quotes::new(), ms),
                Plan::Money(_) => self.money_answer(&actions[i], i, ms),
                Plan::Twap => self.twap_answer(&actions[i], &mut new_twaps),
                Plan::OidsOnly { .. } | Plan::Moves(_) | Plan::Unsupported => None,
                Plan::Group(_, legs) => self.group_json(legs, st),
                Plan::Order(_, legs, ctx) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| self.leg_json(Some(l), l.asset, *s, *ctx))
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": "order", "data": {"statuses": s}}})),
                Plan::Cancel(user, legs, ty) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| {
                        if matches!(s, OrderStatus::Rejected(_)) && self.target_in_doubt(*user, l.asset, &l.target) {
                            return None;
                        }
                        self.leg_json(None, l.asset, *s, Ctx::Cancel)
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": ty, "data": {"statuses": s}}})),
                Plan::Modify(user, legs, false) => self.single_modify_json(*user, legs, st),
                Plan::Modify(user, legs, true) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| {
                        if matches!(s, OrderStatus::Rejected(_)) && self.target_in_doubt(*user, l.order.asset, &l.target) {
                            return None;
                        }
                        self.leg_json(Some(&l.order), l.order.asset, *s, Ctx::BatchModify)
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": "order", "data": {"statuses": s}}})),
            };
            results.push(res.map_or(ActionResult::Unsupported, ActionResult::Response));
        }
        self.twaps.answered(new_twaps, block_time_ns);
        for f in &out.fills {
            self.accounts.traded(f.taker_user);
            self.accounts.traded(f.maker_user);
        }
        let book_diffs = out.diffs.iter().filter_map(|d| self.diff_json(d)).collect();
        BlockOutcome {
            results,
            book_diffs,
        }
    }

    /// Our oids and native's of the legs both printed, by ours.
    fn printed_pairs(b: &ReplayBlock, out: &BlockOutcome) -> BTreeMap<u64, u64> {
        let both = b.native_responses().iter().zip(&out.results);
        both.filter_map(|(n, o)| match o {
            ActionResult::Response(o) => Some((n, o)),
            ActionResult::Unsupported => None,
        })
        .flat_map(|(n, o)| statuses(o).zip(statuses(n)))
        .filter_map(|(o, n)| placed_oid(o).zip(placed_oid(n)))
        .collect()
    }

    /// Native's oid for our `oid`: the legs around it must agree on the
    /// distance, and one must be there.
    fn native_oid(pairs: &BTreeMap<u64, u64>, oid: u64) -> Option<u64> {
        let far = |(o, n): (&u64, &u64)| i128::from(*n) - i128::from(*o);
        let before = pairs.range(..oid).next_back().map(far);
        let after = pairs.range(oid..).next().map(far);
        let d = before.or(after)?;
        if after.is_some_and(|a| a != d) {
            return None;
        }
        u64::try_from(i128::from(oid) + d).ok()
    }

    /// Remembers the trigger orders native accepted, cancelled or replaced in
    /// `b`. A status that is text (`waitingForTrigger`), or a single modify,
    /// prints no oid: if we gave the same answer the oids around ours say
    /// which it is, else [`OidWalk`]. If neither does, it may be any up to the
    /// next one native prints, in this block or a later one.
    fn note_waiting(&mut self, b: &ReplayBlock, out: &BlockOutcome) -> Vec<WaitingNews> {
        let mut news = Vec::new();
        let mut took = HashMap::new();
        // After the cancels: one of the block may have run before the order.
        let mut doubtful = Vec::new();
        let pairs = Self::printed_pairs(b, out);
        let walk = self.walk(b);
        let printed = b.native_responses().iter().flat_map(statuses);
        let first = printed.filter_map(placed_oid).min();
        self.unheld.close(first);
        let start = first.unwrap_or(u64::MAX).min(self.block_start_oid);
        for (i, (a, native)) in b
            .user_actions()
            .iter()
            .zip(b.native_responses())
            .enumerate()
        {
            let Some(user) = Self::owner(a) else { continue };
            // A `multiSig` carries the action of another account.
            let inner = a
                .action
                .get("payload")
                .filter(|_| a.action_type == "multiSig");
            let (action, action_type) = match inner.and_then(|p| p.get("action")) {
                Some(x) => (x, x["type"].as_str().unwrap_or_default()),
                None => (a.action, a.action_type),
            };
            let of = inner.and_then(|p| p["multiSigUser"].as_str());
            let user = of.and_then(parse_user).unwrap_or(user);
            if matches!(action_type, "cancel" | "cancelByCloid") {
                let cancels = action["cancels"].as_array().into_iter().flatten();
                for (c, s) in cancels.zip(statuses(native)) {
                    if s == "success" {
                        let c = cancel_of(c, action_type == "cancelByCloid");
                        if let Some((a, OrderRef::Cloid(c))) = c.map(|c| (c.asset, c.target)) {
                            self.unheld.cloids.remove(&(user, a, c));
                        }
                        news.extend(c.map(|c| WaitingNews::Gone(user, Some(c.asset), c.target)));
                    }
                }
                continue;
            }
            let legs = order_legs(action);
            let single = action_type == "modify" && native["status"] == "ok";
            let answers: Vec<Option<&Value>> = if single {
                vec![None]
            } else {
                statuses(native).map(Some).collect()
            };
            let targets = targets(action);
            let same = matches!(out.results.get(i), Some(ActionResult::Response(o)) if o == native);
            let prio = match action_type {
                "order" => priority_of(action.get("grouping")),
                _ => Some(0),
            };
            let mut open = false;
            for (l, s) in answers.into_iter().enumerate() {
                let oid = s.and_then(placed_oid);
                let text = s.is_some_and(Value::is_string);
                let leg = legs.get(l);
                let asset = leg.and_then(|o| u32::try_from(o["a"].as_u64()?).ok());
                if let (Some(&t), true) = (targets.get(l), oid.is_some() || s.is_none()) {
                    news.push(WaitingNews::Gone(user, asset, t));
                }
                let waits = leg.is_some_and(|o| o["t"].get("trigger").is_some());
                if !(text || waits && (s.is_none() || oid.is_some())) {
                    continue;
                }
                let cloid = leg.and_then(|o| parse_cloid(o["c"].as_str()?));
                let ours = self.waits.get(&(i, l)).filter(|_| same);
                let oid = oid
                    .or_else(|| Self::native_oid(&pairs, *ours?))
                    .or_else(|| walk.legs.get(&(i, l)).copied());
                if let (Some(oid), Some(asset), Some(leg)) = (oid, asset, leg) {
                    let of = Placed {
                        cloid,
                        prio,
                        reduce_only: leg["r"] == true,
                    };
                    self.unheld.known.insert(oid, of);
                    took.insert((i, l), oid);
                    news.push(WaitingNews::New(Oid(oid), user, asset, of));
                } else {
                    open = true;
                    let key = asset.zip(cloid).map(|(asset, c)| (user, asset, c));
                    doubtful.extend(key);
                }
            }
            if open {
                let spans = self.unheld.oids.entry(user).or_default();
                spans.push((start, u64::MAX));
                self.unheld.open.insert(user);
            }
        }
        for d in b.native_diffs() {
            if matches!(d.raw_book_diff, DiffKind::New { .. }) {
                let fired = parse_user(&d.user);
                news.extend(fired.map(|u| WaitingNews::Fired(u, Oid(d.oid))));
            }
        }
        self.unheld.cloids.extend(doubtful);
        self.waits = took;
        news
    }

    fn walk(&self, b: &ReplayBlock) -> OidWalk {
        OidWalk::new(b, &self.after_own(b))
    }

    /// The legs without a match that may have cancelled a resting order of
    /// their own account or family, and the oids each took: two, or `None`
    /// when the block does not tell which leg, or whether a cancel, did it.
    fn after_own(&self, b: &ReplayBlock) -> HashMap<(usize, usize), Option<u64>> {
        let mut found = HashMap::new();
        let filled = |d: &&BookDiff| matches!(d.raw_book_diff, DiffKind::Update { .. });
        let filled: HashSet<u64> = b
            .native_diffs()
            .iter()
            .filter(filled)
            .map(|d| d.oid)
            .collect();
        let gone: Vec<(&BookDiff, User)> = b
            .native_diffs()
            .iter()
            .filter(|d| d.raw_book_diff == DiffKind::Remove && !filled.contains(&d.oid))
            .filter_map(|d| Some((d, parse_user(&d.user)?)))
            .collect();
        if gone.is_empty() {
            return found;
        }
        let acts = b.user_actions();
        // What the owners took away themselves.
        let mut by_oid = HashSet::new();
        let mut by_cloid = HashSet::new();
        for (a, native) in acts.iter().zip(b.native_responses()) {
            let Some(user) = Self::owner(a) else { continue };
            let refs: Vec<OrderRef> = if matches!(a.action_type, "cancel" | "cancelByCloid") {
                let cancels = a.action["cancels"].as_array().into_iter().flatten();
                let done = cancels
                    .zip(statuses(native))
                    .filter(|(_, s)| *s == "success");
                done.filter_map(|(c, _)| cancel_of(c, a.action_type == "cancelByCloid"))
                    .map(|c| c.target)
                    .collect()
            } else {
                targets(a.action)
            };
            for r in refs {
                match r {
                    OrderRef::Oid(o) => drop(by_oid.insert(o.0)),
                    OrderRef::Cloid(_) => drop(by_cloid.insert(user)),
                }
            }
        }
        let mut claimed: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
        for (i, (a, native)) in acts.iter().zip(b.native_responses()).enumerate() {
            let Some(user) = Self::owner(a) else { continue };
            let family = self.inner.family(user);
            for (l, (o, s)) in order_legs(a.action)
                .into_iter()
                .zip(statuses(native))
                .enumerate()
            {
                let text = s["error"].as_str().unwrap_or_default();
                if !text.contains("could not immediately match") {
                    continue;
                }
                let grid = o["a"]
                    .as_u64()
                    .and_then(|a| self.grid(u32::try_from(a).ok()?));
                let Some(g) = grid else { continue };
                let px = |p: &str| parse_fixed(p, g.px_decimals);
                let Some(limit) = o["p"].as_str().and_then(px) else {
                    continue;
                };
                for (d, owner) in &gone {
                    let at = px(&d.px);
                    let met = match o["b"].as_bool() {
                        Some(true) => {
                            d.side != Some(NodeSide::Bid) && at.is_some_and(|p| p <= limit)
                        }
                        _ => d.side != Some(NodeSide::Ask) && at.is_some_and(|p| p >= limit),
                    };
                    let kin = *owner == user || family.contains(owner);
                    if !(kin && met && d.coin == g.coin) || by_oid.contains(&d.oid) {
                        continue;
                    }
                    let sure = !by_cloid.contains(owner);
                    found.insert((i, l), sure.then_some(2));
                    claimed.entry(d.oid).or_default().push((i, l));
                }
            }
        }
        for legs in claimed.values().filter(|c| c.len() > 1) {
            found.extend(legs.iter().map(|&at| (at, None)));
        }
        found
    }

    /// What native's block says of each order it placed, by oid. An order
    /// that rests and is not in here (a trigger that fired, an action we do
    /// not read) has an unknown cloid and priority.
    fn placed(&self, b: &ReplayBlock) -> HashMap<u64, Placed> {
        let mut by_oid = HashMap::new();
        let mut single = Vec::new();
        let walk = self.walk(b);
        let news = b.native_diffs().iter();
        let news = news.filter(|d| matches!(d.raw_book_diff, DiffKind::New { .. }));
        let news: HashMap<u64, &BookDiff> = news.map(|d| (d.oid, d)).collect();
        // The size may differ: a part may have filled at once.
        let fits = |d: &BookDiff, user: User, o: &Value| {
            let g = self.grid_by_coin(&d.coin)?;
            let px = parse_fixed(o["p"].as_str()?, g.px_decimals)?;
            let same = Some(user) == parse_user(&d.user)
                && o["a"].as_u64() == Some(u64::from(g.asset))
                && o["b"].as_bool() == d.side.map(|s| s == NodeSide::Bid)
                && Some(px) == parse_fixed(&d.px, g.px_decimals);
            same.then_some(())
        };
        let both = b.user_actions().into_iter().zip(b.native_responses());
        for (i, (a, native)) in both.enumerate() {
            // A `multiSig` carries the action of another account.
            let inner = a.action.pointer("/payload/action");
            let (action, ty) = match inner.filter(|_| a.action_type == "multiSig") {
                Some(x) => (x, x["type"].as_str().unwrap_or_default()),
                None => (a.action, a.action_type),
            };
            let prio = match ty {
                "order" => priority_of(action.get("grouping")),
                "batchModify" => Some(0),
                "modify" if native["status"] == "ok" && inner.is_none() => {
                    let (user, order) = (Self::owner(&a), &action["order"]);
                    let Some(user) = user else { continue };
                    // Its answer prints no oid.
                    let oid = walk.legs.get(&(i, 0)).copied();
                    let new = oid.and_then(|o| news.get(&o));
                    if let Some(d) = new.filter(|d| fits(d, user, order).is_some()) {
                        by_oid.insert(d.oid, Placed::of(order, Some(0)));
                    } else {
                        single.push((user, order));
                    }
                    continue;
                }
                _ => continue,
            };
            let legs = order_legs(action);
            let st = native.pointer("/response/data/statuses");
            let st = st.and_then(Value::as_array).into_iter().flatten();
            for (leg, s) in legs.into_iter().zip(st) {
                if let Some(oid) = placed_oid(s) {
                    by_oid.insert(oid, Placed::of(leg, prio));
                }
            }
        }
        for d in b.native_diffs() {
            let DiffKind::New { sz, .. } = &d.raw_book_diff else {
                continue;
            };
            // A trigger that fired rests with the oid it got when it was sent.
            if let Some(&of) = self.unheld.known.get(&d.oid) {
                by_oid.entry(d.oid).or_insert(of);
            }
            if single.is_empty() || by_oid.contains_key(&d.oid) {
                continue;
            }
            let Some(g) = self.grid_by_coin(&d.coin) else {
                continue;
            };
            let same: Vec<usize> = (0..single.len())
                .filter(|&i| {
                    let (u, o) = single[i];
                    let num = |k: &str, dec| o[k].as_str().and_then(|s| parse_fixed(s, dec));
                    Some(u) == parse_user(&d.user)
                        && o["a"].as_u64() == Some(u64::from(g.asset))
                        && o["b"].as_bool() == d.side.map(|s| s == NodeSide::Bid)
                        && num("p", g.px_decimals) == parse_fixed(&d.px, g.px_decimals)
                        && num("s", g.sz_decimals) == parse_printed(sz, g.sz_decimals)
                })
                .collect();
            let Some(&i) = same.first() else { continue };
            // Look-alikes that differ in the cloid: which is which is unknown,
            // so the order stays unexplained.
            if same.iter().any(|&j| single[j].1["c"] != single[i].1["c"]) {
                continue;
            }
            let (_, o) = single.remove(i);
            by_oid.insert(d.oid, Placed::of(o, Some(0)));
        }
        by_oid
    }

    /// The oid native assigns after block `b`: from its own answers alone
    /// where they say it, else from the oids it printed and
    /// from ours: the distance at the last oid both sides printed for the
    /// same leg holds for the legs after it that printed none.
    fn native_next_oid(
        &self,
        b: &ReplayBlock,
        out: &BlockOutcome,
        placed: &HashMap<u64, Placed>,
    ) -> u64 {
        let mut last: Option<(u64, u64)> = None;
        let mut next = 0;
        let printed = |v: &Value| -> Vec<Option<u64>> {
            let s = v
                .pointer("/response/data/statuses")
                .and_then(Value::as_array);
            s.into_iter().flatten().map(placed_oid).collect()
        };
        for (native, ours) in b.native_responses().iter().zip(&out.results) {
            let native = printed(native);
            let ours = match ours {
                ActionResult::Response(v) => printed(v),
                ActionResult::Unsupported => Vec::new(),
            };
            for (i, theirs) in native.iter().enumerate() {
                let Some(theirs) = *theirs else { continue };
                next = next.max(theirs.saturating_add(1));
                if let Some(Some(our)) = ours.get(i) {
                    last = last.max(Some((theirs, *our)));
                }
            }
        }
        for d in b.native_diffs() {
            // A trigger that fires rests with the oid it got long ago.
            let fired = self.unheld.known.contains_key(&d.oid);
            let fresh = placed.contains_key(&d.oid) && !fired || d.oid >= self.block_start_oid;
            if fresh && matches!(d.raw_book_diff, DiffKind::New { .. }) {
                next = next.max(d.oid.saturating_add(1));
            }
        }
        if let Some(n) = self.walk(b).next {
            return next.max(n);
        }
        let after = self.inner.next_oid().0;
        match last {
            Some((n, o)) => next.max(n.saturating_add(after.saturating_sub(o))),
            None if next == 0 => after,
            None => next,
        }
    }

    fn resync_diffs(&mut self, native_diffs: &[BookDiff], placed: &HashMap<u64, Placed>) {
        self.last_resync_error = None;
        // Also when a diff below does not convert.
        let unexplained = native_diffs.iter().filter(|d| {
            matches!(d.raw_book_diff, DiffKind::New { .. }) && !placed.contains_key(&d.oid)
        });
        let owners = unexplained.filter_map(|d| parse_user(&d.user));
        self.cloids_lossy.extend(owners);
        for d in native_diffs {
            match d.raw_book_diff {
                DiffKind::New { .. } => match placed.get(&d.oid) {
                    None => {
                        // It may be reduce-only: what fits the position is unknown.
                        if let Some(user) = parse_user(&d.user) {
                            self.unexplained.insert(d.oid, user);
                            self.inner.set_positions_known(user, false);
                        }
                    }
                    Some(p) if p.prio.is_none() => drop(self.prio_unknown.insert(d.oid)),
                    Some(_) => {}
                },
                DiffKind::Remove => {
                    self.unexplained.remove(&d.oid);
                    self.prio_unknown.remove(&d.oid);
                }
                DiffKind::Update { .. } => {}
            }
        }
        let mut conv = Vec::with_capacity(native_diffs.len());
        for d in native_diffs {
            let Some(g) = self.grid_by_coin(&d.coin) else {
                self.last_resync_error = Some(format!("no grid for {}", d.coin));
                self.resync_errors += 1;
                return;
            };
            let lots_of = |s: &str| lots_of(s, g).map(Sz);
            let kind = match &d.raw_book_diff {
                DiffKind::New {
                    sz: s,
                    insert_before,
                } => lots_of(s).map(|s| XDiff::New {
                    sz: s,
                    insert_before: insert_before.map(Oid),
                }),
                DiffKind::Update { orig_sz, new_sz } => lots_of(orig_sz)
                    .zip(lots_of(new_sz))
                    .map(|(o, n)| XDiff::Update { orig: o, new: n }),
                DiffKind::Remove => Some(XDiff::Remove),
            };
            let (Some(kind), Some(px), Some(user), Some(side)) = (
                kind,
                parse_fixed(&d.px, g.px_decimals),
                parse_user(&d.user),
                d.side,
            ) else {
                self.last_resync_error = Some(format!("oid {} does not convert", d.oid));
                self.resync_errors += 1;
                return;
            };
            let known = placed.get(&d.oid);
            conv.push(hl_exec::BookDiff {
                asset: g.asset,
                user,
                oid: Oid(d.oid),
                side: match side {
                    NodeSide::Bid => Side::Bid,
                    NodeSide::Ask => Side::Ask,
                },
                px: Px(px),
                kind,
                cloid: known.and_then(|p| p.cloid),
                // `None` when the block does not say: the engine counts it.
                prio: known.and_then(|p| p.prio),
            });
        }
        if let Err(e) = self.inner.resync(&conv) {
            self.last_resync_error = Some(format!("{e:?}"));
            self.resync_errors += 1;
            return;
        }
        // Filled or cancelled since: nothing can name it any more.
        let inner = &self.inner;
        self.unexplained.retain(|&o, _| inner.is_resting(Oid(o)));
        self.cloids_lossy.clear();
        self.cloids_lossy.extend(self.unexplained.values());
    }
}

/// What native's block says of an order it placed.
#[derive(Clone, Copy, Debug)]
struct Placed {
    cloid: Option<Cloid>,
    prio: Option<u64>,
    reduce_only: bool,
}

impl Placed {
    /// What an order's own fields say.
    fn of(order: &Value, prio: Option<u64>) -> Self {
        Self {
            cloid: order["c"].as_str().and_then(parse_cloid),
            prio,
            reduce_only: order["r"] == true,
        }
    }
}

/// The oids of one block's orders, counted from those native printed: a leg
/// takes the next one, and what it spends is known from its answer.
struct OidWalk {
    /// Of legs whose answer prints none, by action and leg.
    legs: HashMap<(usize, usize), u64>,
    /// The next one after the block. `None`: none was printed, or a leg after
    /// the last has an answer whose cost was not recorded. Right for the next
    /// block's first oid in 8,085 of 8,493 pairs of blocks
    /// 1232430001..=1232440000; the others start with TWAP slices that did
    /// not fill.
    next: Option<u64>,
}

impl OidWalk {
    /// `cancelled`: see [`HlExecEngine::after_own`].
    fn new(b: &ReplayBlock, cancelled: &HashMap<(usize, usize), Option<u64>>) -> Self {
        // In the order they ran: action and leg, printed oid, oids spent.
        type Leg = ((usize, usize), Option<u64>, Option<u64>);
        let mut run: Vec<Leg> = Vec::new();
        let acts = b.user_actions();
        let mut both = acts.iter().zip(b.native_responses()).enumerate();
        for len in bundle_lens(b.block()) {
            let len = usize::try_from(len).unwrap_or(usize::MAX);
            let mut bundle: Vec<_> = both.by_ref().take(len).collect();
            bundle.sort_by_key(|(_, (a, _))| pass_of(a.action_type, a.action));
            for (i, (a, native)) in bundle {
                let orders = |t: &str| matches!(t, "order" | "modify" | "batchModify");
                if !orders(a.action_type) {
                    let at = (i, usize::MAX);
                    let inner = a.action.pointer("/payload/action");
                    let ty = |a: &Value| a["type"].as_str().is_some_and(orders);
                    if inner.is_some_and(|a| ty(a) || oids_taken(a) > 0) {
                        // When a `multiSig` runs its orders was not recorded.
                        run.push((at, None, None));
                    }
                    let taken = u64::from(oids_taken(a.action));
                    if taken > 0 && native["status"] == "ok" {
                        let oid = native.pointer("/response/data/oid");
                        run.push((at, oid.and_then(Value::as_u64), Some(taken)));
                    } else if taken > 0 {
                        // One was recorded: a trailing stop out of range.
                        run.push((at, None, None));
                    }
                    continue;
                }
                let answer = native.get("response");
                // A refusal of the action, or a single modify, has none.
                let whole = match answer {
                    Some(Value::String(t)) => json!({ "error": t }),
                    _ => json!("default"),
                };
                let legs = answer.and_then(|r| r.pointer("/data/statuses"));
                let legs = legs.and_then(Value::as_array).map(Vec::as_slice);
                let legs = legs.unwrap_or(std::slice::from_ref(&whole));
                run.extend(legs.iter().enumerate().map(|(l, leg)| {
                    let oid = placed_oid(leg);
                    let cost = cancelled.get(&(i, l)).copied();
                    let cost = cost.unwrap_or_else(|| oids_spent(leg));
                    ((i, l), oid, oid.map(|_| 1).or(cost))
                }));
            }
        }
        let mut next = None;
        let mut on = Vec::with_capacity(run.len());
        for (_, printed, cost) in &run {
            next = printed.or(next);
            on.push(next);
            next = next.zip(*cost).and_then(|(n, c)| n.checked_add(c));
        }
        let mut legs = HashMap::new();
        let mut back = None;
        for ((at, printed, cost), on) in run.into_iter().zip(on).rev() {
            back = printed.or_else(|| back.zip(cost).and_then(|(n, c)| u64::checked_sub(n, c)));
            // Between two printed oids both ways must agree.
            let oid = match (on, back) {
                (Some(a), Some(b)) if a != b => None,
                (a, b) => a.or(b),
            };
            if let (Some(oid), None, Some(1)) = (oid, printed, cost) {
                legs.insert(at, oid);
            }
        }
        Self { legs, next }
    }
}

/// The oids an action that is no order takes when native lets it through. For
/// a `userOutcome` native makes its own fills: four for one outcome, eight for
/// a question. In blocks 1232430001..=1232440000 the oids printed around 39 of
/// 91 are exactly so far apart; around the others none is printed, or other
/// legs without one lie between.
fn oids_taken(action: &Value) -> u32 {
    match action["type"].as_str() {
        Some("trailingStop") => 1,
        Some("userOutcome") => {
            let of = |k: &str| action.get(k).is_some_and(Value::is_object);
            if of("mergeOutcome") || of("splitOutcome") {
                4
            } else if of("mergeQuestion") || of("negateOutcome") {
                8
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// Which of native's three passes over a bundle runs an action.
fn pass_of(ty: &str, action: &Value) -> u8 {
    let alo = |l: &&Value| l.pointer("/t/limit/tif").and_then(Value::as_str) == Some("Alo");
    match ty {
        "cancel" | "cancelByCloid" => 1,
        // By the oids printed around it: 26 of 26 where they can tell.
        "userOutcome" if oids_taken(action) > 0 => 2,
        _ => u8::from(!order_legs(action).iter().all(alo)) * 2,
    }
}

/// How many oids native spent on a leg whose answer prints none; `None` when
/// that was not recorded.
fn oids_spent(status: &Value) -> Option<u64> {
    let Some(text) = status.get("error").and_then(Value::as_str) else {
        let known = ["default", "waitingForFill", "waitingForTrigger"];
        return known.contains(&status.as_str()?).then_some(1);
    };
    let text = text
        .strip_prefix("Error placing new order during modify: ")
        .unwrap_or(text);
    let of = [
        (2, "Insufficient margin to place order."),
        (2, "Insufficient spot balance"),
        (2, "Too many open orders"),
        (1, "Post only order would have immediately matched, bbo was"),
        (1, "Order could not immediately match"),
        (1, "Order must have minimum value"),
        (1, "Reduce only order would increase position"),
        (1, "Cannot increase position when open interest is at cap"),
        (1, "Cannot flip position when open interest is at cap"),
        // Without the prices: refused before it was an order.
        (0, "Post only order would have immediately matched."),
        (0, "Order price cannot be more than"),
        (0, "Cannot modify canceled or filled order"),
        (0, "Attempted to modify to invalid new order"),
        (0, "Action already expired"),
        (0, "Order has zero size"),
        (0, "Order has invalid"),
        (0, "Price must be divisible by tick size"),
        (0, "Invalid TP/SL price"),
    ];
    of.iter().find(|x| text.starts_with(x.1)).map(|x| x.0)
}

/// The statuses of a response that has them.
fn statuses(response: &Value) -> impl Iterator<Item = &Value> {
    let s = response.pointer("/response/data/statuses");
    s.and_then(Value::as_array).into_iter().flatten()
}

/// The order legs of an `order`, `modify` or `batchModify`.
fn order_legs(action: &Value) -> Vec<&Value> {
    let list = |k: &str| action.get(k).and_then(Value::as_array);
    if let Some(l) = list("orders") {
        return l.iter().collect();
    }
    match list("modifies") {
        Some(l) => l.iter().map(|m| &m["order"]).collect(),
        None => action.get("order").into_iter().collect(),
    }
}

/// The oid in a `resting` or `filled` status.
fn placed_oid(status: &Value) -> Option<u64> {
    let s = status.get("resting").or_else(|| status.get("filled"))?;
    s.get("oid")?.as_u64()
}

/// Which action a leg belongs to: the same engine status prints differently.
#[derive(Clone, Copy)]
enum Ctx {
    Order,
    /// A `positionTpsl`: all its legs are triggers.
    Position,
    Cancel,
    Modify,
    BatchModify,
}

/// What the price and size grid say about a leg.
enum Fault {
    None,
    /// Native refuses it for this reason.
    Refused(RejectReason),
    /// A combination of faults native was never seen to answer.
    Unrecorded,
}

/// Native's checks of price and size, in its order (recorded blocks
/// 1256340000..=1256359999; `scripts/refusal_scan.py`, section `grid`). `None`
/// as a price or size: more decimals than the grid has.
fn grid_fault(g: &AssetGrid, px: Option<u64>, sz: Option<u64>) -> Fault {
    let Some(px) = px.filter(|&p| p > 0) else {
        return Fault::Refused(RejectReason::InvalidPrice);
    };
    let Some(sz) = sz else {
        return Fault::Refused(RejectReason::LotSize);
    };
    match (on_tick(px, g.px_decimals), sz) {
        (true, 0) => Fault::Refused(RejectReason::ZeroSize),
        (true, _) => Fault::None,
        (false, 0) => Fault::Unrecorded,
        (false, _) => Fault::Refused(RejectReason::TickSize),
    }
}

/// See [`HlExecEngine::band`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Band {
    Inside,
    /// Too close to the edge to tell.
    Near,
    Outside,
}

/// At most 5 significant figures, or a whole number.
fn on_tick(px: u64, px_decimals: u32) -> bool {
    let whole = 10u64.checked_pow(px_decimals);
    if whole.is_some_and(|w| px.is_multiple_of(w)) {
        return true;
    }
    let mut figures = px;
    while figures >= 100_000 && figures.is_multiple_of(10) {
        figures /= 10;
    }
    figures < 100_000
}

const ZERO_SIZE: &str = "Order has zero size.";

/// Native's text for an `order` leg refused by the checks of the leg itself.
fn static_refusal(r: RejectReason, asset: Asset) -> Option<String> {
    match r {
        RejectReason::InvalidPrice => Some("Order has invalid price.".into()),
        RejectReason::LotSize => Some("Order has invalid size.".into()),
        RejectReason::TickSize => Some(format!(
            "Price must be divisible by tick size. asset={asset}"
        )),
        RejectReason::ZeroSize => Some(ZERO_SIZE.into()),
        RejectReason::PriceBand => {
            Some("Order price cannot be more than 95% away from the reference price".into())
        }
        RejectReason::ReduceOnlyIncrease => Some(format!(
            "Reduce only order would increase position. asset={asset}"
        )),
        // 51,519 legs of mainnet blocks 1232430001..=1232432000.
        RejectReason::InsufficientMargin => {
            Some(format!("Insufficient margin to place order. asset={asset}"))
        }
        // 11,119, 366, 171 and 12,641 legs of blocks 1232430001..=1232437000.
        RejectReason::TooManyOpenOrders => Some(format!("Too many open orders asset={asset}")),
        RejectReason::OiCapIncrease => Some(format!(
            "Cannot increase position when open interest is at cap. asset={asset}"
        )),
        RejectReason::OiCapFlip => Some(format!(
            "Cannot flip position when open interest is at cap. asset={asset}"
        )),
        RejectReason::InsufficientSpotBalance => {
            Some(format!("Insufficient spot balance asset={asset}"))
        }
        _ => None,
    }
}

/// The `builder` of an order. The fee moves balances only, not the book.
struct BuilderFee {
    builder: User,
    fee: u64,
}

/// `{"b": <address>, "f": <fee>}`; `None` for any other form.
fn builder_fee(b: &Value) -> Option<BuilderFee> {
    Some(BuilderFee {
        builder: parse_user(b.get("b")?.as_str()?)?,
        fee: b.get("f")?.as_u64()?,
    })
}

/// `grouping`: `"na"` is no priority fee, `{"p": N}` is fee rate `N` (38,009
/// of 74,586 recorded order actions); anything else (`normalTpsl`,
/// `positionTpsl`, extra keys) is not modelled.
fn priority_of(g: Option<&Value>) -> Option<u64> {
    match g? {
        Value::String(s) if s == "na" => Some(0),
        Value::Object(m) if m.len() == 1 => m.get("p")?.as_u64(),
        _ => None,
    }
}

/// `"99@101"` (best bid at best ask), both sides needed; prices plain, no
/// `.0` (native prints `47786@47787`, `61.252@61.253`).
fn bbo_text(g: &AssetGrid, bid: Option<Px>, ask: Option<Px>) -> Option<String> {
    Some(format!(
        "{}@{}",
        fmt_fixed(bid?.0, g.px_decimals, false),
        fmt_fixed(ask?.0, g.px_decimals, false)
    ))
}

/// Why native refused a modify, when the engine's reason determines the text
/// (recorded: 10 + 12,798 missing target; 9 + 33 post-only that would cross).
fn modify_refusal(g: &AssetGrid, r: RejectReason) -> Option<String> {
    match r {
        RejectReason::ModifyUnknownOrder => Some("Cannot modify canceled or filled order".into()),
        RejectReason::ModifyChangesOrder => Some("Attempted to modify to invalid new order".into()),
        RejectReason::AloWouldCross { bid, ask } => Some(format!(
            "Error placing new order during modify: Post only order would have immediately matched, bbo was {}.",
            bbo_text(g, bid, ask)?
        )),
        RejectReason::AloWouldCrossPartner => Some(
            "Error placing new order during modify: Post only order would have immediately matched."
                .into(),
        ),
        // 50 legs of mainnet blocks 1232430001..=1232432000.
        RejectReason::InsufficientMargin => Some(
            "Error placing new order during modify: Insufficient margin to place order.".into(),
        ),
        _ => None,
    }
}

/// Checks grids before use: decimals at most 19, asset and coin unique.
///
/// # Errors
/// The first invalid grid entry, described.
pub fn validate_grids(grids: &[AssetGrid]) -> Result<(), String> {
    for (i, g) in grids.iter().enumerate() {
        if g.px_decimals > 19 || g.sz_decimals > 19 {
            return Err(format!("grid {}: decimals above 19", g.coin));
        }
        if grids[..i].iter().any(|h| h.asset == g.asset) {
            return Err(format!("grid {}: duplicate asset {}", g.coin, g.asset));
        }
        if grids[..i].iter().any(|h| h.coin == g.coin) {
            return Err(format!("grid {}: duplicate coin", g.coin));
        }
    }
    Ok(())
}

/// `"12.5"` at 2 decimals -> 1250. `None` if off the grid or malformed.
fn parse_fixed(s: &str, dec: u32) -> Option<u64> {
    fixed(s, dec).ok()
}

/// A size native printed: [`fmt_fixed`]'s form, read back.
fn parse_printed(s: &str, dec: u32) -> Option<u64> {
    parse_fixed(s, dec).or_else(|| {
        let (whole, frac) = s.split_once('.')?;
        let kept = frac.get(..usize::try_from(dec).ok()?)?;
        let low = parse_fixed(&format!("{whole}.{kept}"), dec)?;
        let high = low.checked_add(1)?;
        let prints = |v| fmt_fixed(v, dec, false) == s;
        // Near 2^53 two sizes can print the same: then it is unknown.
        match (prints(low), prints(high)) {
            (true, false) => Some(low),
            (false, true) => Some(high),
            _ => None,
        }
    })
}

/// Why [`fixed`] gives no integer.
enum BadNumber {
    /// More decimals than the grid: native has an answer for it.
    TooFine,
    /// No plain decimal, or over `u64`: native was never seen to answer it.
    Malformed,
}

/// [`parse_fixed`] with the reason for a failure.
fn fixed(s: &str, dec: u32) -> Result<u64, BadNumber> {
    let dec = usize::try_from(dec).map_err(|_| BadNumber::Malformed)?;
    let (w, f) = s.split_once('.').unwrap_or((s, ""));
    let f = f.trim_end_matches('0');
    if w.is_empty() && f.is_empty() || !w.bytes().chain(f.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(BadNumber::Malformed);
    }
    if f.len() > dec {
        return Err(BadNumber::TooFine);
    }
    let mut frac = f.to_owned();
    frac.extend(std::iter::repeat_n('0', dec - f.len()));
    format!("{}{frac}", if w.is_empty() { "0" } else { w })
        .parse()
        .map_err(|_| BadNumber::Malformed)
}

/// Inverse of [`parse_fixed`], trailing zeros trimmed; `whole_dot0` prints a
/// whole number as `"100.0"` (native's price form).
///
/// Native prints the nearest double at 10 decimals, zeros cut: 37483017 at 1
/// decimal is `3748301.7000000002` (all 5,494,698 sizes and 10,860,589 prices
/// of blocks 1232430001..=1232440000). Below 2^18 the double's error is under
/// half of the tenth decimal, so the exact digits are the same. Where a
/// double's step is a unit or more, two sizes would print the same; native was
/// never seen there, so the exact digits stay.
fn fmt_fixed(v: u64, dec: u32, whole_dot0: bool) -> String {
    let p = 10u64.pow(dec);
    let (mut w, mut f, mut width) = (v / p, v % p, dec);
    if w >= 1 << 18 && f != 0 && step_under_a_unit(w, p) {
        (w, f) = double_at_10_decimals(v, p);
        width = 10;
    }
    let f = format!("{f:0width$}", width = usize::try_from(width).unwrap_or(0));
    let f = f.trim_end_matches('0');
    if !f.is_empty() {
        format!("{w}.{f}")
    } else if whole_dot0 {
        format!("{w}.0")
    } else {
        w.to_string()
    }
}

/// Whether doubles near `w` are closer together than `1 / p`.
fn step_under_a_unit(w: u64, p: u64) -> bool {
    52_u32
        .checked_sub(w.max(1).ilog2())
        .is_some_and(|scale| 1_u64 << scale > p)
}

/// The nearest double to `v / p`, rounded to 10 decimals: its whole part and
/// its ten decimals. In integers: `v / p` is scaled by a power of two until it
/// has 53 bits, as a double holds it. For [`step_under_a_unit`] and a whole
/// part of at least 2^18, so the scale is at most 2^34 and nothing overflows.
fn double_at_10_decimals(v: u64, p: u64) -> (u64, u64) {
    const TEN: u128 = 10_000_000_000;
    let half_even = |n: u128, d: u128| {
        let (q, rest) = (n / d, n % d);
        q + u128::from(rest * 2 > d || (rest * 2 == d && q % 2 == 1))
    };
    let scale = 52_u32.saturating_sub((v / p).max(1).ilog2());
    let mantissa = half_even(u128::from(v) << scale, u128::from(p));
    let n = half_even(mantissa * TEN, 1 << scale);
    let part = |x: u128| u64::try_from(x).unwrap_or(u64::MAX);
    (part(n / TEN), part(n % TEN))
}

fn address(s: &str) -> Option<[u8; 20]> {
    parse_user(s).map(|u| u.0)
}

pub(crate) fn parse_user(s: &str) -> Option<User> {
    let h = s.strip_prefix("0x")?;
    let mut b = [0u8; 20];
    if h.len() != 40 {
        return None;
    }
    for (i, out) in b.iter_mut().enumerate() {
        *out = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(User(b))
}

fn fmt_user(u: User) -> String {
    let mut s = String::from("0x");
    for b in u.0 {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn parse_cloid(s: &str) -> Option<Cloid> {
    let h = s.strip_prefix("0x")?;
    (h.len() == 32)
        .then(|| u128::from_str_radix(h, 16).ok().map(Cloid))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::{fmt_fixed, parse_fixed};

    /// The first three are native's own; the others are Python's
    /// `format(v / 10**d, ".10f")`, zeros cut.
    #[test]
    fn a_large_size_prints_as_the_nearest_double() {
        for (v, dec, text) in [
            (37_483_017, 1, "3748301.7000000002"),
            (486_655_512, 2, "4866555.1200000001"),
            (62_169_723, 1, "6216972.2999999998"),
            (4_877_469_848_102_872, 3, "4877469848102.8720703125"),
            (2_556_620_760_762_869, 5, "25566207607.6286888123"),
            (681_625_957_971_229, 2, "6816259579712.2900390625"),
            (1_926_388_529_666_422, 7, "192638852.9666422009"),
            (5_104_375_769_413_323, 1, "510437576941332.3125"),
            (8_010_401_697_500_206, 3, "8010401697500.2060546875"),
            (3_013_780_332_669_910, 3, "3013780332669.91015625"),
        ] {
            assert_eq!(super::fmt_fixed(v, dec, true), text);
            assert_eq!(super::parse_printed(text, dec), Some(v), "{text}");
        }
    }

    /// From 2^49 whole units on, doubles are 0.125 apart: .2 and .3 would both
    /// print as .25, so such sizes keep their exact digits.
    #[test]
    fn every_printed_size_reads_back() {
        for v in 5_629_499_534_213_100..5_629_499_534_213_140 {
            let text = super::fmt_fixed(v, 1, false);
            assert_eq!(super::parse_printed(&text, 1), Some(v), "{text}");
        }
        for v in 5_629_499_999_999_980..5_629_500_000_000_020 {
            let text = super::fmt_fixed(v, 1, false);
            assert_eq!(super::parse_printed(&text, 1), Some(v), "{text}");
        }
    }

    #[test]
    fn fixed_round_trip() {
        assert_eq!(parse_fixed("0.038385", 6), Some(38_385));
        assert_eq!(parse_fixed("100", 1), Some(1000));
        assert_eq!(parse_fixed("100.05", 1), None);
        assert_eq!(parse_fixed("1e3", 1), None);
        assert_eq!(fmt_fixed(1000, 1, true), "100.0");
        assert_eq!(fmt_fixed(6, 3, false), "0.006");
        assert_eq!(fmt_fixed(10, 3, false), "0.01");
    }
}
