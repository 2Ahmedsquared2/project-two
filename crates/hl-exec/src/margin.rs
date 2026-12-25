//! Perp margin: what an account's open orders reserve, what it has free,
//! and native's "Insufficient margin to place order." refusal.
//!
//! The rule is a fit to recorded mainnet blocks 1232430001..=1232437000 (the
//! public docs do not say how open orders reserve margin); it passed one
//! frozen test on 1232433001..=1232437000. Where it cannot tell, the answer
//! is [`Verdict::Abstain`], never a guess:
//!
//! - an account that is not followed (not loaded, or one that did something
//!   whose effect on its balances is not modelled);
//! - a portfolio-margin account's order that a unified one could not pay;
//! - a leg priced past the mark that comes within a twentieth of
//!   [`Figures::charge`] of the limit;
//! - every account with a position once funding was settled (not recorded).
//!
//! Units are integers: prices on the asset's grid, sizes in lots, money in
//! millionths of a dollar (price times size of a perp is that already), spot
//! balances in 1e-8. Divisions floor; sums saturate, they never wrap.

use std::collections::HashMap;

use crate::engine::Fx;
use crate::types::{Asset, Side};
use crate::votes::{VoteInput, Votes};

/// The leverage up to which a dex lends its free margin to the others of a
/// unified account: `max_withdraw_leverage` in native's state.
const fn lend_leverage(dex: u32) -> i128 {
    if dex == 0 {
        10
    } else {
        50
    }
}

/// Floor of `a / b`; 0 when `b` is not positive.
fn fdiv(a: i128, b: i128) -> i128 {
    if b <= 0 {
        return 0;
    }
    a.div_euclid(b)
}

fn mul(a: i128, b: i128) -> i128 {
    a.saturating_mul(b)
}

/// What one side's `nt` notional over `s` lots still needs when the first
/// `off` lots only reduce the position; `p` is the mark.
#[must_use]
pub fn red(nt: i128, s: i128, off: i128, p: i128) -> i128 {
    if s <= off {
        return 0;
    }
    let after = nt.saturating_sub(mul(off, p));
    let rest = mul(s.saturating_sub(off), fdiv(nt, s));
    after.min(rest).max(0)
}

/// Notional the open bids and asks of one asset must be covered for, each
/// side alone, given the position `pos` (lots, long above 0) and the mark.
///
/// A side without lots needs 0, except that the side the position does not
/// offset counts its notional as it stands (the tested code; they differ only
/// for a start entry whose notional has no order).
#[must_use]
pub fn needs(ntl: [i128; 2], sz: [i128; 2], pos: i128, mark: i128) -> [i128; 2] {
    let bids = if pos > 0 {
        ntl[0]
    } else if sz[0] != 0 {
        red(ntl[0], sz[0], mul(-2, pos), mark)
    } else {
        0
    };
    let asks = if pos <= 0 {
        ntl[1]
    } else if sz[1] != 0 {
        red(ntl[1], sz[1], mul(2, pos), mark)
    } else {
        0
    };
    [bids, asks]
}

/// What the open orders of one asset reserve: the larger of [`needs`].
#[must_use]
pub fn need(ntl: [i128; 2], sz: [i128; 2], pos: i128, mark: i128) -> i128 {
    let [bids, asks] = needs(ntl, sz, pos, mark);
    bids.max(asks)
}

/// What a resting or new order loses against the mark, never below 0.
fn loss(buy: bool, px: i128, mark: i128, sz: i128) -> i128 {
    let past = if buy { px - mark } else { mark - px };
    mul(past, sz).max(0)
}

/// The numbers the refusal is decided from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Figures {
    /// The leg's own side needs margin with the leg; else it only reduces.
    pub gate: bool,
    /// The leg adds reservation: its side becomes the larger one.
    pub adds: bool,
    /// Free margin after what the leg's own side needs with it and the losses
    /// past the mark. The other side does not count, also when it is larger:
    /// so in 489 of the 494 legs on the smaller side in blocks
    /// 1232430001..=1232440000 with little or nothing free.
    pub room: i128,
    /// The leg's own loss past the mark.
    pub own_loss: i128,
    /// What a leg priced past the mark costs on top: its loss per unit of its
    /// own reservation, on all the account's other open orders reserve. It
    /// tells 3,366 of the 3,387 legs of the one account that came near it in
    /// blocks 1232430001..=1232440000; without it 2,602. 0 for a leg that
    /// matches at once.
    pub charge: i128,
}

impl Figures {
    /// The answer.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        if !self.gate {
            return Verdict::Pass;
        }
        let left = self.room.saturating_sub(self.charge);
        if self.room >= 0 && self.charge > 0 && mul(left.saturating_abs(), 20) <= self.charge {
            return Verdict::Abstain;
        }
        if left < 0 {
            return Verdict::Refuse;
        }
        Verdict::Pass
    }
}

/// What an account can spend on an order that matches at once. Native fills
/// lot by lot and drops the rest of the order at the first lot whose margin at
/// the mark, or loss past the mark, is not there; the fee does not count. Read
/// from 199 orders of mainnet blocks 1232430001..=1232440000 that came near
/// their account's limit: the same size as native in 48 of 65 it cut short of
/// what the book had, and no cut in 77 of 83 it filled whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    free: i128,
    buy: bool,
    mark: i128,
    lev: i128,
    lots: i128,
}

impl Budget {
    /// How many of `lots` at `px` it covers, which are then spent.
    pub fn take(&mut self, px: u64, lots: u64) -> u64 {
        let past = loss(self.buy, i128::from(px), self.mark, 1);
        // The most z with floor(mark * (lots + z) / lev) <= free - past * z.
        let over = mul(self.lev, self.free.saturating_add(1));
        let over = over.saturating_sub(mul(self.mark, self.lots));
        let each = self.mark.saturating_add(mul(self.lev, past)).max(1);
        let most = u64::try_from(fdiv(over.saturating_sub(1), each).max(0));
        let z = lots.min(most.unwrap_or(u64::MAX));
        self.lots = self.lots.saturating_add(i128::from(z));
        self.free = self.free.saturating_sub(mul(past, i128::from(z)));
        z
    }
}

/// What a transfer to a new account costs on top, in millionths.
pub const NEW_ACCOUNT: i128 = 1_000_000;

/// Whose transfer, from where, how much with the cost of a new account.
type Sent = (u32, Purse, i128);

/// How far an account's margin covers an order that matches at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    /// All of it, or margin is no matter.
    Whole,
    /// As far as this reaches.
    UpTo(Budget),
    /// Cannot tell.
    Unknown,
}

/// The margin check's answer for one leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not refused for margin.
    Pass,
    /// Native's "Insufficient margin to place order."
    Refuse,
    /// Cannot tell.
    Abstain,
}

/// How an account's collateral is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Each dex has its own balance.
    Standard,
    /// One balance over spot and every dex of the same collateral.
    Unified,
    /// Portfolio margin: answered only where a unified account could pay.
    Portfolio,
}

/// What an `updateIsolatedMargin` is answered from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsoFigures {
    /// Lots, long above 0.
    pub s: i64,
    /// Isolated.
    pub iso: bool,
    /// Leverage.
    pub lev: u32,
    /// The position at the mark.
    pub value: i128,
    /// Its margin with its profit, before the update.
    pub equity: i128,
    /// What the account has free in the asset's dex.
    pub free: i128,
    /// What its open orders reserve there; not part of `free`.
    pub reserved: i128,
}

/// Native's answer to an `updateIsolatedMargin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsoAnswer {
    /// Done.
    Accepted,
    /// "Cannot update margin for empty position."
    Empty,
    /// "Account does not have sufficient margin available for increase."
    NoIncrease,
    /// "Position does not have sufficient margin for reduction."
    NoReduction,
}

impl IsoFigures {
    /// The answer to moving `ntli` millionths into the position; `None` where
    /// it was not recorded or is too near the limit to tell. An increase needs
    /// that much free. A reduction must leave the position's value over its
    /// leverage. By these two limits, mainnet blocks 1232430001..=1232440000
    /// have all 102 refusals and 1,150 of 1,163 accepted updates; in the other
    /// 13 our figures fall short of the limit (10 increases, 3 reductions).
    #[must_use]
    pub fn answer(&self, ntli: i128) -> Option<IsoAnswer> {
        if !self.iso || ntli == 0 {
            return None;
        }
        if self.s == 0 {
            return Some(IsoAnswer::Empty);
        }
        if ntli > 0 {
            let short = ntli.saturating_sub(self.free);
            // Whether orders give their part back was not seen.
            return match short {
                ..=0 => Some(IsoAnswer::Accepted),
                _ if short > self.reserved => Some(IsoAnswer::NoIncrease),
                _ => None,
            };
        }
        let needed = fdiv(self.value, i128::from(self.lev.max(1)));
        let room = self.equity.saturating_add(ntli).saturating_sub(needed);
        if room < 0 && mul(room.saturating_neg(), 5_000) < self.value {
            // Our mark is off by that much now and then.
            return None;
        }
        Some(if room < 0 {
            IsoAnswer::NoReduction
        } else {
            IsoAnswer::Accepted
        })
    }
}

/// One thing an action or a fill does to an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The asset's last trade.
    Traded(Asset, u64),
    /// One side of a fill; `fee` in millionths.
    Fill {
        /// Whose.
        uid: u32,
        /// Of what.
        asset: Asset,
        /// Bought.
        buy: bool,
        /// Ticks.
        px: u64,
        /// Lots.
        sz: u64,
        /// Paid.
        fee: i128,
    },
    /// Not followed any more.
    Lose(u32),
    /// Not followed any more if its spot balance is part of its margin.
    LoseShared(u32),
    /// [`Margin::leverage`].
    Leverage(u32, Asset, u32, bool),
    /// [`Margin::isolated_margin`].
    Isolated(u32, Asset, i128),
    /// Millionths from one purse to another. A side that is not followed is
    /// `None`.
    Send(Option<(u32, Purse)>, Option<(u32, Purse)>, i128),
    /// Millionths from a purse to an account that is not there yet, which costs
    /// [`NEW_ACCOUNT`] on top.
    Create(u32, Purse, i128),
    /// Child vaults whose positions were netted on these assets.
    Netting(Vec<u32>, Vec<Asset>),
}

/// An account's position and leverage on one asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pos {
    /// Lots, long above 0.
    pub s: i64,
    /// Leverage, at least 1.
    pub lev: u32,
    /// Isolated.
    pub iso: bool,
    /// Isolated margin.
    pub iu: i128,
}

/// A resting order as the tracker counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Resting {
    oid: u64,
    buy: bool,
    px: u64,
    /// The size it came to rest with; partial fills do not reduce it.
    tracked: i128,
}

/// An account's open orders on one asset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Entry {
    ntl: [i128; 2],
    sz: [i128; 2],
    /// As of the last change of the orders, the position or the leverage;
    /// not of the mark.
    reserved: i128,
    orders: Vec<Resting>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Acct {
    mode: Mode,
    followed: bool,
    /// Its spot balance, part of its margin, changed in a way that is not
    /// booked yet: no answer until [`Margin::settle_spot`] gives it.
    spot_open: bool,
    /// By dex.
    cash: Vec<i128>,
    /// `(token, total, hold)`.
    spot: Vec<(u32, i128, i128)>,
    pos: Vec<(Asset, Pos)>,
    trk: Vec<(Asset, Entry)>,
    stamp: u32,
}

/// One perp asset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AssetM {
    dex: u32,
    mark: u64,
    last: u64,
    lev: u32,
    iso_only: bool,
    /// Its numbers were loaded.
    known: bool,
}

impl AssetM {
    /// The book's own price times [`MARK_SCALE`]: the middle of bid, ask and
    /// last trade; the last trade when a side is empty.
    fn book_price(&self, bid: Option<u64>, ask: Option<u64>) -> Option<u128> {
        let last = if self.last != 0 { self.last } else { self.mark };
        let price = match (bid, ask) {
            (Some(bid), Some(ask)) if last != 0 => {
                let mut three = [bid, ask, last];
                three.sort_unstable();
                Some(three[1])
            }
            // Never priced and never traded: the tested code took the mid.
            (Some(_), Some(_)) => None,
            _ => Some(last).filter(|&l| l != 0),
        };
        price.map(|p| u128::from(p) * MARK_SCALE)
    }
}

/// Bid and ask notional, bid and ask lots, and what they reserve.
pub type OrderTotals = ([i128; 2], [i128; 2], i128);

/// See [`Margin::view`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountView {
    /// Balance by dex.
    pub cash: Vec<i128>,
    /// Positions and leverage settings.
    pub positions: Vec<(Asset, Pos)>,
    /// Open-order totals.
    pub orders: Vec<(Asset, OrderTotals)>,
}

/// One price given for an asset's mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkInput {
    /// The asset.
    pub asset: Asset,
    /// Prices on the asset's grid times [`MARK_SCALE`]; the first `n` count.
    pub cands: [u128; 8],
    /// How many.
    pub n: u8,
    /// Main dex: the first price alone unless there are two more to take
    /// the middle of. Else: the middle of all of them.
    pub main: bool,
    /// Main dex: the spot price sent with them, scaled alike; 0: none.
    pub spot: u128,
}

/// [`MarkInput::cands`] carry this many parts of a grid step.
pub const MARK_SCALE: u128 = 1_000_000;

/// Where money sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purse {
    /// A dex's balance.
    Dex(u32),
    /// Spot balance of a token, in millionths.
    Spot(u32),
}

/// Margin state of the followed accounts.
#[derive(Clone, Debug, Default)]
pub struct Margin {
    /// Collateral token by dex.
    coll: Vec<u32>,
    assets: HashMap<Asset, AssetM, Fx>,
    users: HashMap<u32, Acct, Fx>,
    /// Resting orders of followed accounts: owner and asset.
    orders: HashMap<u64, (u32, Asset), Fx>,
    user_journal: Vec<(u32, Acct)>,
    order_journal: Vec<(u64, Option<(u32, Asset)>)>,
    /// Last trade prices from before the block, first change last.
    last_journal: Vec<(Asset, u64)>,
    /// The block's isolated margin updates, in order.
    asked: Vec<((u32, Asset, i128), Option<IsoFigures>)>,
    /// What was free at the block's updates to a lower cross leverage.
    lowered: Vec<((u32, Asset, u32), Option<i128>)>,
    /// What the sender could send at the block's transfers.
    sent: Vec<(Sent, Option<(i128, i128)>)>,
    /// Accounts that may wait for [`Margin::settle_spot`].
    open: Vec<u32>,
    epoch: u32,
    on: bool,
    funding: bool,
    /// Something happened that the state did not see: no answer any more.
    blind: bool,
    /// The validators' votes, a part of the main dex's marks. Like the
    /// marks they stay when a block is undone.
    votes: Votes,
}

/// The mean of two scaled prices on the grid, half to even.
fn mean_half_even(low: u128, high: u128) -> u64 {
    let sum = low.saturating_add(high);
    // Half of a sum: keep the odd half step for the rounding.
    let (half, odd) = (sum / 2, sum % 2);
    let (whole, part) = (half / MARK_SCALE, half % MARK_SCALE);
    let twice = part * 2 + odd;
    let up = twice > MARK_SCALE || (twice == MARK_SCALE && whole % 2 == 1);
    u64::try_from(whole + u128::from(up)).unwrap_or(u64::MAX)
}

pub(crate) fn half_even(v: u128) -> u64 {
    let (q, r) = (v / MARK_SCALE, v % MARK_SCALE);
    let up = r * 2 > MARK_SCALE || (r * 2 == MARK_SCALE && q % 2 == 1);
    u64::try_from(q + u128::from(up)).unwrap_or(u64::MAX)
}

impl Acct {
    fn pos(&self, a: Asset) -> Option<&Pos> {
        self.pos.iter().find(|(x, _)| *x == a).map(|(_, p)| p)
    }

    fn entry(&self, a: Asset) -> Option<&Entry> {
        self.trk.iter().find(|(x, _)| *x == a).map(|(_, e)| e)
    }

    /// The asset's entry for writing, made empty if there is none.
    fn entry_mut(&mut self, asset: Asset) -> &mut Entry {
        let at = self.trk.iter().position(|x| x.0 == asset);
        let at = at.unwrap_or_else(|| {
            self.trk.push((asset, Entry::default()));
            self.trk.len() - 1
        });
        &mut self.trk[at].1
    }

    fn cash_mut(&mut self, dex: u32) -> &mut i128 {
        let i = usize::try_from(dex).unwrap_or(usize::MAX).min(4096);
        if self.cash.len() <= i {
            self.cash.resize(i + 1, 0);
        }
        &mut self.cash[i]
    }

    fn cash(&self, dex: u32) -> i128 {
        let i = usize::try_from(dex).unwrap_or(usize::MAX);
        self.cash.get(i).copied().unwrap_or(0)
    }
}

impl Margin {
    /// No account and no asset; `coll` is the collateral token of each dex.
    #[must_use]
    pub fn new(coll: Vec<u32>) -> Self {
        Self {
            coll,
            epoch: 1,
            ..Self::default()
        }
    }

    /// A perp asset whose numbers are not loaded: its legs get no answer.
    pub fn add_asset(&mut self, asset: Asset, dex: u32) {
        let a = self.assets.entry(asset).or_default();
        a.dex = dex;
    }

    /// A perp asset's numbers at load. `lev`, `iso_only`: what an account
    /// that never touched the asset has.
    pub fn set_asset(&mut self, asset: Asset, mark: u64, last: u64, lev: u32, iso_only: bool) {
        let a = self.assets.entry(asset).or_default();
        a.mark = mark;
        a.last = last;
        a.lev = lev.max(1);
        a.iso_only = iso_only;
        a.known = true;
    }

    /// Follows an account from here on.
    pub fn add_user(&mut self, uid: u32, mode: Mode) {
        let a = Acct {
            mode,
            followed: true,
            spot_open: false,
            cash: Vec::new(),
            spot: Vec::new(),
            pos: Vec::new(),
            trk: Vec::new(),
            stamp: 0,
        };
        self.users.insert(uid, a);
    }

    /// Whether `uid` is followed.
    #[must_use]
    pub fn follows(&self, uid: u32) -> bool {
        self.users.get(&uid).is_some_and(|a| a.followed)
    }

    /// The account for writing, journaled at its first change in a block.
    /// `None` for an account that is not followed: nothing is kept for it.
    fn user_mut(&mut self, uid: u32) -> Option<&mut Acct> {
        let a = self.users.get_mut(&uid).filter(|a| a.followed)?;
        if self.on && a.stamp != self.epoch {
            self.user_journal.push((uid, a.clone()));
            a.stamp = self.epoch;
        }
        Some(a)
    }

    fn set_order(&mut self, oid: u64, v: Option<(u32, Asset)>) {
        let old = match v {
            Some(v) => self.orders.insert(oid, v),
            None => self.orders.remove(&oid),
        };
        if self.on {
            self.order_journal.push((oid, old));
        }
    }

    /// Load: a dex balance.
    pub fn set_cash(&mut self, uid: u32, dex: u32, micro: i128) {
        if let Some(a) = self.user_mut(uid) {
            *a.cash_mut(dex) = micro;
        }
    }

    /// Load: a spot balance and what is held of it, in 1e-8.
    pub fn set_spot(&mut self, uid: u32, token: u32, total: i128, hold: i128) {
        if let Some(a) = self.user_mut(uid) {
            a.spot.retain(|s| s.0 != token);
            a.spot.push((token, total, hold));
        }
    }

    /// Load: a position or a leverage setting.
    pub fn set_position(&mut self, uid: u32, asset: Asset, p: Pos) {
        if let Some(a) = self.user_mut(uid) {
            a.pos.retain(|x| x.0 != asset);
            a.pos.push((asset, p));
        }
    }

    /// Load: native's totals of an account's open orders on one asset and
    /// what it reserves for them.
    pub fn set_entry(
        &mut self,
        uid: u32,
        asset: Asset,
        ntl: [i128; 2],
        sz: [i128; 2],
        reserved: i128,
    ) {
        if let Some(a) = self.user_mut(uid) {
            let orders = a.entry(asset).map(|e| e.orders.clone()).unwrap_or_default();
            a.trk.retain(|x| x.0 != asset);
            let e = Entry {
                ntl,
                sz,
                reserved,
                orders,
            };
            a.trk.push((asset, e));
        }
    }

    /// Load: an order that rests already and is in the totals of
    /// [`Margin::set_entry`]. `tracked`: the size the tracker holds for it.
    pub fn seed_order(
        &mut self,
        uid: u32,
        asset: Asset,
        oid: u64,
        side: Side,
        px: u64,
        tracked: i128,
    ) {
        let Some(acct) = self.user_mut(uid) else {
            return;
        };
        acct.entry_mut(asset).orders.push(Resting {
            oid,
            buy: side == Side::Bid,
            px,
            tracked,
        });
        self.set_order(oid, Some((uid, asset)));
    }

    /// Start a block: forget how to undo the last.
    pub fn begin(&mut self) {
        self.user_journal.clear();
        self.order_journal.clear();
        self.last_journal.clear();
        self.asked.clear();
        self.lowered.clear();
        self.sent.clear();
        self.on = true;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Put accounts, orders and last trade prices back where the block
    /// started. Marks stay: native's of this block cannot be made again, and
    /// ours are nearer to them than those of the block before.
    pub fn undo(&mut self) {
        while let Some((uid, old)) = self.user_journal.pop() {
            self.users.insert(uid, old);
        }
        while let Some((oid, old)) = self.order_journal.pop() {
            match old {
                Some(v) => self.orders.insert(oid, v),
                None => self.orders.remove(&oid),
            };
        }
        while let Some((asset, last)) = self.last_journal.pop() {
            if let Some(a) = self.assets.get_mut(&asset) {
                a.last = last;
            }
        }
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn asset(&self, a: Asset) -> AssetM {
        self.assets.get(&a).copied().unwrap_or_default()
    }

    fn default_pos(&self, a: Asset) -> Pos {
        let m = self.asset(a);
        Pos {
            s: 0,
            lev: m.lev.clamp(1, 20),
            iso: m.iso_only,
            iu: 0,
        }
    }

    /// The position for writing, made with the asset's defaults if new.
    fn pos_mut(&mut self, uid: u32, asset: Asset) -> Option<&mut Pos> {
        let fresh = self.default_pos(asset);
        let acct = self.user_mut(uid)?;
        let at = acct.pos.iter().position(|x| x.0 == asset);
        let at = at.unwrap_or_else(|| {
            acct.pos.push((asset, fresh));
            acct.pos.len() - 1
        });
        acct.pos.get_mut(at).map(|x| &mut x.1)
    }

    /// Recompute what the asset's open orders reserve, at the mark of now.
    /// An entry without lots reserves nothing and forgets its notional; one
    /// without orders is dropped.
    fn reneed(&mut self, uid: u32, asset: Asset) {
        let mark = i128::from(self.asset(asset).mark);
        let fresh = self.default_pos(asset);
        let Some(a) = self.user_mut(uid) else {
            return;
        };
        let p = a.pos(asset).copied().unwrap_or(fresh);
        let Some(i) = a.trk.iter().position(|x| x.0 == asset) else {
            return;
        };
        let e = &mut a.trk[i].1;
        if e.sz == [0, 0] {
            e.ntl = [0, 0];
            e.reserved = 0;
            if e.orders.is_empty() {
                a.trk.swap_remove(i);
            }
            return;
        }
        e.reserved = fdiv(
            need(e.ntl, e.sz, i128::from(p.s), mark),
            i128::from(p.lev.max(1)),
        );
    }

    /// The account's spot balance changed in a way that is not booked: no
    /// answer for it, if that balance is part of its margin, until
    /// [`Margin::settle_spot`].
    pub fn spot_moved(&mut self, uid: u32) {
        let waits = |a: &Acct| a.mode == Mode::Standard || a.spot_open;
        if self.users.get(&uid).is_none_or(waits) {
            return;
        }
        if let Some(a) = self.user_mut(uid) {
            a.spot_open = true;
            self.open.push(uid);
        }
    }

    /// The accounts whose spot balances are to be given again.
    #[must_use]
    pub fn open_spot(&self) -> &[u32] {
        &self.open
    }

    /// The dexes' collateral tokens, some more than once.
    #[must_use]
    pub fn collaterals(&self) -> &[u32] {
        &self.coll
    }

    /// Between blocks: `(token, total, held)` of every collateral token of
    /// an account that [`Margin::open_spot`] names.
    pub fn settle_spot(&mut self, uid: u32, spot: Vec<(u32, i128, i128)>) {
        if let Some(a) = self.user_mut(uid).filter(|a| a.spot_open) {
            a.spot = spot;
            a.spot_open = false;
        }
        self.open.retain(|u| *u != uid);
    }

    /// Load: a resting order on something that is not a perp, of an account
    /// whose spot balance is part of its margin; when it goes, what it held
    /// is free again, which is not booked.
    pub fn seed_spot_order(&mut self, uid: u32, asset: Asset, oid: u64) {
        let shared = self.mode(uid).is_some_and(|m| m != Mode::Standard);
        if shared && !self.assets.contains_key(&asset) {
            self.set_order(oid, Some((uid, asset)));
        }
    }

    /// An order came to rest with `sz` lots.
    pub fn rested(&mut self, uid: u32, asset: Asset, oid: u64, side: Side, px: u64, sz: u64) {
        if !self.assets.contains_key(&asset) {
            // A spot order holds part of the balance.
            self.spot_moved(uid);
            return;
        }
        if self.orders.contains_key(&oid) {
            return;
        }
        let Some(acct) = self.user_mut(uid) else {
            return;
        };
        let ask = usize::from(side != Side::Bid);
        let lots = i128::from(sz);
        let entry = acct.entry_mut(asset);
        entry.ntl[ask] = entry.ntl[ask].saturating_add(mul(i128::from(px), lots));
        entry.sz[ask] = entry.sz[ask].saturating_add(lots);
        entry.orders.push(Resting {
            oid,
            buy: side == Side::Bid,
            px,
            tracked: lots,
        });
        self.set_order(oid, Some((uid, asset)));
        self.reneed(uid, asset);
    }

    /// A resting order is gone: filled completely, cancelled, expired or
    /// replaced.
    pub fn gone(&mut self, oid: u64) {
        let Some(&(uid, asset)) = self.orders.get(&oid) else {
            return;
        };
        self.set_order(oid, None);
        if !self.assets.contains_key(&asset) {
            self.spot_moved(uid);
            return;
        }
        let Some(a) = self.user_mut(uid) else {
            return;
        };
        let Some((_, e)) = a.trk.iter_mut().find(|x| x.0 == asset) else {
            return;
        };
        if let Some(i) = e.orders.iter().position(|r| r.oid == oid) {
            let r = e.orders.remove(i);
            let k = usize::from(!r.buy);
            e.ntl[k] = e.ntl[k].saturating_sub(mul(i128::from(r.px), r.tracked));
            e.sz[k] = e.sz[k].saturating_sub(r.tracked);
        }
        if e.orders.is_empty() {
            // With its last order the entry goes, whatever it still held.
            e.sz = [0, 0];
        }
        self.reneed(uid, asset);
    }

    /// A trade happened at `px`.
    pub fn traded(&mut self, asset: Asset, px: u64) {
        if let Some(a) = self.assets.get_mut(&asset) {
            if self.on && a.last != px {
                self.last_journal.push((asset, a.last));
            }
            a.last = px;
        }
    }

    /// One side of a fill. `fee` in millionths, 0 while it is not known.
    pub fn fill(&mut self, uid: u32, asset: Asset, buy: bool, px: u64, sz: u64, fee: i128) {
        let m = self.asset(asset);
        if !self.assets.contains_key(&asset) {
            // A spot trade.
            self.spot_moved(uid);
            return;
        }
        let (px, sz) = (i128::from(px), i128::from(sz));
        let Some(p) = self.pos_mut(uid, asset) else {
            return;
        };
        let old = i128::from(p.s);
        let new = if buy { old + sz } else { old - sz };
        let d = (if buy { -mul(px, sz) } else { mul(px, sz) }).saturating_sub(fee);
        let mut to_cash = 0i128;
        if p.iso {
            // A guess that fits the recorded isolated fills; the weakest part.
            let closed = if old != 0 && (old > 0) != buy {
                old.abs().min(sz)
            } else {
                0
            };
            let opened = sz - closed;
            p.iu = p.iu.saturating_add(d);
            if closed > 0 {
                let out = if opened > 0 {
                    p.iu.saturating_add(mul(new, px))
                } else if new == 0 {
                    p.iu
                } else {
                    let equity = p.iu.saturating_sub(d).saturating_add(mul(old, px));
                    fdiv(mul(equity, closed), old.abs()).saturating_sub(fee)
                };
                p.iu = p.iu.saturating_sub(out);
                to_cash = to_cash.saturating_add(out);
            }
            if opened > 0 {
                let mut put = fdiv(mul(px, opened), i128::from(p.lev.max(1)));
                if closed == 0 {
                    put = put.saturating_add(fee);
                }
                p.iu = p.iu.saturating_add(put);
                to_cash = to_cash.saturating_sub(put);
            }
        } else {
            to_cash = d;
        }
        p.s = i64::try_from(new).unwrap_or(if new > 0 { i64::MAX } else { i64::MIN });
        if let Some(a) = self.user_mut(uid) {
            let c = a.cash_mut(m.dex);
            *c = c.saturating_add(to_cash);
        }
        self.reneed(uid, asset);
    }

    /// `updateLeverage`, accepted.
    pub fn leverage(&mut self, uid: u32, asset: Asset, lev: u32, cross: bool) {
        let dex = self.asset(asset).dex;
        let Some(p) = self.pos_mut(uid, asset) else {
            return;
        };
        let open = p.s != 0;
        let mut back = 0;
        // Not recorded: what native moves when a position turns isolated or
        // changes its isolated leverage.
        let lost = open && !cross && (!p.iso || p.lev != lev);
        if p.iso && cross && open {
            back = p.iu;
            p.iu = 0;
        }
        p.lev = lev.max(1);
        p.iso = !cross;
        if let Some(a) = self.user_mut(uid) {
            let c = a.cash_mut(dex);
            *c = c.saturating_add(back);
        }
        self.reneed(uid, asset);
        if lost {
            self.unfollow(uid);
        }
    }

    /// `updateIsolatedMargin`, accepted: `ntli` millionths into the position.
    pub fn isolated_margin(&mut self, uid: u32, asset: Asset, ntli: i128) {
        let dex = self.asset(asset).dex;
        let Some(p) = self.pos_mut(uid, asset) else {
            return;
        };
        p.iu = p.iu.saturating_add(ntli);
        if let Some(a) = self.user_mut(uid) {
            let c = a.cash_mut(dex);
            *c = c.saturating_sub(ntli);
        }
    }

    /// Adds `micro` (signed) to one of an account's purses.
    pub fn pay(&mut self, uid: u32, purse: Purse, micro: i128) {
        let Some(a) = self.user_mut(uid) else {
            return;
        };
        match purse {
            Purse::Dex(d) => {
                let c = a.cash_mut(d);
                *c = c.saturating_add(micro);
            }
            Purse::Spot(t) => {
                let wei = mul(micro, 100);
                match a.spot.iter_mut().find(|s| s.0 == t) {
                    Some(s) => s.1 = s.1.saturating_add(wei),
                    None => a.spot.push((t, wei, 0)),
                }
            }
        }
    }

    /// Books what an action of the block does, at its place.
    pub fn act(&mut self, change: &Change) {
        if let Change::Isolated(uid, asset, ntli) = *change {
            let f = self.iso_figures(uid, asset);
            self.asked.push(((uid, asset, ntli), f));
            match f.and_then(|f| f.answer(ntli)) {
                Some(IsoAnswer::Accepted) => {}
                Some(_) => return,
                None => return self.unfollow(uid),
            }
        }
        if let Change::Leverage(uid, asset, lev, true) = *change {
            let own = self.position(uid, asset);
            if own.unwrap_or(self.default_pos(asset)).lev > lev {
                let room = self.room_at(uid, asset, lev);
                self.lowered.push(((uid, asset, lev), room));
                // Refused: 75 of 75 with less than nothing free, none of 86
                // others, in blocks 1232430001..=1232440000.
                match room {
                    Some(0..) => {}
                    Some(_) => return,
                    None => return self.unfollow(uid),
                }
            }
        }
        let sends = match *change {
            Change::Send(from, to, micro) => Some((from, to, micro, 0)),
            Change::Create(uid, purse, micro) => {
                let all = micro.saturating_add(NEW_ACCOUNT);
                Some((Some((uid, purse)), None, all, NEW_ACCOUNT))
            }
            _ => None,
        };
        if let Some((from, to, micro, fee)) = sends {
            let room = from.and_then(|(uid, purse)| self.sendable(uid, purse));
            if let Some((uid, purse)) = from {
                self.sent.push(((uid, purse, micro), room));
            }
            match room {
                Some((_, most)) if most < micro - fee => return,
                Some((least, _)) if least >= micro => {}
                // Whether it goes through is not known: for the rest of the
                // block neither is what the two have.
                _ => {
                    for (uid, _) in from.into_iter().chain(to) {
                        self.unfollow(uid);
                    }
                    return;
                }
            }
        }
        self.apply(change);
    }

    /// What was there for the block's next transfer like this, at least and at
    /// most.
    pub fn sent(&mut self, uid: u32, purse: Purse, micro: i128) -> Option<(i128, i128)> {
        let key = (uid, purse, micro);
        let at = self.sent.iter().position(|x| x.0 == key)?;
        self.sent.remove(at).1
    }

    /// What an account can send from a purse, at least and at most: what is
    /// free there. The docs (margining, transfers) keep back a tenth of the
    /// positions' value where that is more than their margin; no recorded
    /// transfer shows it, so between the two there is no answer. `None` for
    /// the spot balance of a standard account, which is no margin, and for a
    /// dex of a unified one: none was recorded.
    fn sendable(&self, uid: u32, purse: Purse) -> Option<(i128, i128)> {
        let acct = self.known(uid).filter(|_| !self.blind)?;
        if self.funding && acct.pos.iter().any(|x| x.1.s != 0) {
            return None;
        }
        let (free, coll) = match (acct.mode, purse) {
            (Mode::Standard, Purse::Dex(dex)) => (self.free_and_held(acct, dex, 0)?.0, None),
            (Mode::Unified, Purse::Spot(token)) => (self.free_of(uid, token)?, Some(token)),
            _ => return None,
        };
        let (mut value, mut margin) = (0i128, 0i128);
        for (asset, p) in acct.pos.iter().filter(|x| !x.1.iso) {
            let am = self.asset(*asset);
            let there = match purse {
                Purse::Dex(dex) => am.dex == dex,
                Purse::Spot(_) => self.collateral(am.dex) == coll,
            };
            if there {
                let v = mul(i128::from(p.s).abs(), i128::from(am.mark));
                value = value.saturating_add(v);
                margin = margin.saturating_add(fdiv(v, i128::from(p.lev.max(1))));
            }
        }
        let more = fdiv(value, 10).saturating_sub(margin).max(0);
        Some((free.saturating_sub(more), free))
    }

    /// What was free at the block's next update to a lower cross leverage
    /// like this.
    pub fn lowered(&mut self, uid: u32, asset: Asset, lev: u32) -> Option<i128> {
        let key = (uid, asset, lev);
        let at = self.lowered.iter().position(|x| x.0 == key)?;
        self.lowered.remove(at).1
    }

    /// The figures of the block's next `updateIsolatedMargin` like this.
    pub fn asked(&mut self, uid: u32, asset: Asset, ntli: i128) -> Option<IsoFigures> {
        let key = (uid, asset, ntli);
        let at = self.asked.iter().position(|x| x.0 == key)?;
        self.asked.remove(at).1
    }

    fn iso_figures(&self, uid: u32, asset: Asset) -> Option<IsoFigures> {
        let am = self.assets.get(&asset).filter(|a| a.known && !self.blind)?;
        let acct = self.known(uid)?;
        if self.funding || acct.mode == Mode::Portfolio {
            return None;
        }
        let p = acct.pos(asset).copied();
        let p = p.unwrap_or(self.default_pos(asset));
        let worth = mul(i128::from(p.s), i128::from(am.mark));
        let coll = self.collateral(am.dex)?;
        let unified = acct.mode == Mode::Unified;
        let shares = |d: u32| d == am.dex || (unified && self.collateral(d) == Some(coll));
        let there = acct.trk.iter().filter(|x| shares(self.asset(x.0).dex));
        let reserved = there.fold(0i128, |sum, x| sum.saturating_add(x.1.reserved));
        Some(IsoFigures {
            s: p.s,
            iso: p.iso,
            lev: p.lev.max(1),
            value: worth.saturating_abs(),
            equity: p.iu.saturating_add(worth),
            free: self.free_and_held(acct, am.dex, 0)?.0,
            reserved,
        })
    }

    /// Books one change.
    pub fn apply(&mut self, change: &Change) {
        match *change {
            Change::Traded(asset, px) => self.traded(asset, px),
            Change::Fill {
                uid,
                asset,
                buy,
                px,
                sz,
                fee,
            } => self.fill(uid, asset, buy, px, sz, fee),
            Change::Lose(uid) => self.unfollow(uid),
            Change::LoseShared(uid) => self.spot_moved(uid),
            Change::Leverage(uid, asset, lev, cross) => self.leverage(uid, asset, lev, cross),
            Change::Isolated(uid, asset, ntli) => self.isolated_margin(uid, asset, ntli),
            Change::Send(from, to, micro) => {
                if let Some((uid, purse)) = from {
                    self.pay(uid, purse, micro.saturating_neg());
                }
                if let Some((uid, purse)) = to {
                    self.pay(uid, purse, micro);
                }
            }
            Change::Create(uid, purse, micro) => {
                let all = micro.saturating_add(NEW_ACCOUNT);
                self.pay(uid, purse, all.saturating_neg());
            }
            Change::Netting(ref kids, ref assets) => {
                // Netting itself was never seen to change a position.
                let sign = |k: u32, a: Asset| self.position(k, a).map_or(0, |p| p.s.signum());
                let opposite = assets.iter().any(|&a| {
                    kids.iter().any(|&k| sign(k, a) > 0) && kids.iter().any(|&k| sign(k, a) < 0)
                });
                if opposite {
                    for &k in kids {
                        self.unfollow(k);
                    }
                }
            }
        }
    }

    /// The account did something we cannot book: no answer for it any more.
    pub fn unfollow(&mut self, uid: u32) {
        if let Some(a) = self.user_mut(uid) {
            a.followed = false;
        }
    }

    /// The account, if all that its margin depends on is known.
    fn known(&self, uid: u32) -> Option<&Acct> {
        let a = self.users.get(&uid)?;
        (a.followed && !a.spot_open).then_some(a)
    }

    /// The account's mode, while it is followed.
    #[must_use]
    pub fn mode(&self, uid: u32) -> Option<Mode> {
        self.users.get(&uid).filter(|a| a.followed).map(|a| a.mode)
    }

    /// The account's position, while it is followed.
    #[must_use]
    pub fn position(&self, uid: u32, asset: Asset) -> Option<Pos> {
        let a = self.users.get(&uid).filter(|a| a.followed)?;
        a.pos(asset).copied()
    }

    /// What is kept of a followed account, to compare with native's state:
    /// the balance of each dex, `(asset, position)` and `(asset, bid and
    /// ask notional, bid and ask lots, reserved)` of its open orders.
    #[must_use]
    pub fn view(&self, uid: u32) -> Option<AccountView> {
        let a = self.users.get(&uid).filter(|a| a.followed)?;
        let orders = |e: &Entry| (e.ntl, e.sz, e.reserved);
        Some(AccountView {
            cash: a.cash.clone(),
            positions: a.pos.clone(),
            orders: a.trk.iter().map(|(x, e)| (*x, orders(e))).collect(),
        })
    }

    /// The collateral token of a dex.
    #[must_use]
    pub fn collateral(&self, dex: u32) -> Option<u32> {
        self.coll.get(usize::try_from(dex).ok()?).copied()
    }

    /// The dex of a known perp asset.
    #[must_use]
    pub fn dex_of(&self, asset: Asset) -> Option<u32> {
        self.assets.get(&asset).map(|a| a.dex)
    }

    /// Funding was settled, which is not modelled: accounts with a position
    /// get no answer from here on.
    pub fn funding_settled(&mut self) {
        self.funding = true;
    }

    /// The state missed what a block did: no leg gets an answer from here on.
    pub fn lose_track(&mut self) {
        self.blind = true;
    }

    /// An asset's mark, unless a mark was missed.
    #[must_use]
    pub fn known_mark(&self, asset: Asset) -> Option<u64> {
        let a = self.assets.get(&asset).filter(|a| a.known && !self.blind)?;
        Some(a.mark).filter(|&m| m > 0)
    }

    /// An asset's mark, 0 when there is none.
    #[must_use]
    pub fn mark(&self, asset: Asset) -> u64 {
        self.asset(asset).mark
    }

    /// Loads the validators' votes: main-dex marks go by them from here on.
    pub fn set_votes(&mut self, votes: Votes) {
        self.votes = votes;
    }

    /// Whether an asset's mark goes by votes, so that it is native's.
    #[must_use]
    pub fn has_votes(&self, asset: Asset) -> bool {
        self.votes.has(asset)
    }

    /// Native sets main-dex prices now; [`Self::mark_from`] follows for each.
    pub fn prices_at(&mut self, now_ms: u64) {
        self.votes.prices_at(now_ms);
    }

    /// A vote of `voter`, with the book's best bid and ask at its place.
    pub fn vote(&mut self, voter: usize, v: &VoteInput, bid: Option<u64>, ask: Option<u64>) {
        let asset = self.assets.get(&v.asset);
        if let Some(book) = asset.and_then(|a| a.book_price(bid, ask)) {
            self.votes.vote(voter, v, book);
        }
    }

    /// After all of one validator's votes.
    pub fn voted(&mut self, now_ms: u64) {
        self.votes.renew(now_ms);
    }

    /// New prices for an asset's mark, with the book's best bid and ask of
    /// that moment. The book's own price (the middle of bid, ask and last
    /// trade; the last trade when a side is empty) is one more candidate.
    pub fn mark_from(&mut self, given: &MarkInput, bid: Option<u64>, ask: Option<u64>) {
        let Some(asset) = self.assets.get_mut(&given.asset) else {
            return;
        };
        let count = usize::from(given.n).min(given.cands.len());
        if count == 0 && given.main {
            return;
        }
        let local = asset.book_price(bid, ask);
        if let (Some(book), true) = (local, given.main) {
            let sent = [given.spot, given.cands[0]];
            let twice = bid.zip(ask);
            let twice = twice.map(|(b, a)| (u128::from(b) + u128::from(a)) * MARK_SCALE);
            if let Some(mark) = self.votes.mark(given.asset, sent, book, twice) {
                asset.mark = mark;
                return;
            }
        }
        let mut prices: Vec<u128> = given.cands[..count].to_vec();
        if given.main {
            prices.truncate(1);
            if let (Some(l), true) = (local, count >= 2) {
                prices.push(l);
                prices.push(given.cands[1]);
            }
        } else {
            prices.extend(local);
        }
        prices.sort_unstable();
        let len = prices.len();
        if len == 0 {
            return;
        }
        asset.mark = if len % 2 == 1 {
            half_even(prices[len / 2])
        } else {
            mean_half_even(prices[len / 2 - 1], prices[len / 2])
        };
    }

    /// The numbers the check decides from; `None` where there is no answer.
    /// `crosses`: the leg would match at once. Does not look at the order
    /// kind: the caller lets a post-only leg that crosses pass before.
    #[must_use]
    pub fn figures(
        &self,
        uid: u32,
        asset: Asset,
        side: Side,
        px: u64,
        sz: u64,
        one_lot: bool,
    ) -> Option<Figures> {
        if self.mode(uid)? == Mode::Portfolio {
            return None;
        }
        self.measure(uid, asset, side, px, sz, one_lot)
    }

    /// [`Self::figures`], a portfolio-margin account taken as unified.
    fn measure(
        &self,
        uid: u32,
        asset: Asset,
        side: Side,
        px: u64,
        sz: u64,
        one_lot: bool,
    ) -> Option<Figures> {
        let am = self.assets.get(&asset).filter(|a| a.known && !self.blind)?;
        let acct = self.known(uid)?;
        let open = acct.pos.iter().any(|x| x.1.s != 0);
        if self.funding && open {
            return None;
        }
        let buy = side == Side::Bid;
        let ask = usize::from(!buy);
        let mark = i128::from(am.mark);
        let px = i128::from(px);
        let measured = if one_lot { 1 } else { i128::from(sz) };
        let own = acct.pos(asset).copied();
        let own = own.unwrap_or(self.default_pos(asset));
        let (pos, lev) = (i128::from(own.s), i128::from(own.lev.max(1)));
        let none = Entry::default();
        let entry = acct.entry(asset).unwrap_or(&none);
        let before = if entry.sz == [0, 0] {
            0
        } else {
            fdiv(need(entry.ntl, entry.sz, pos, mark), lev)
        };
        let (mut ntl, mut lots) = (entry.ntl, entry.sz);
        ntl[ask] = ntl[ask].saturating_add(mul(px.min(mark), measured));
        lots[ask] = lots[ask].saturating_add(measured);
        let after = fdiv(needs(ntl, lots, pos, mark)[ask], lev);
        let (free, held) = self.free_and_held(acct, am.dex, entry.reserved)?;
        let free = free.saturating_sub(self.kept_elsewhere(acct, am.dex));
        let own_loss = loss(buy, px, mark, measured);
        let charge = if one_lot {
            0
        } else {
            let others = held.saturating_sub(entry.reserved);
            fdiv(mul(mul(loss(buy, px, mark, 1), lev), others), mark)
        };
        let resting = entry.orders.iter().filter(|r| r.buy == buy);
        let losses = resting.fold(own_loss, |sum, r| {
            sum.saturating_add(loss(buy, i128::from(r.px), mark, r.tracked))
        });
        Some(Figures {
            gate: after > 0,
            adds: after > before,
            room: free.saturating_sub(after).saturating_sub(losses),
            own_loss,
            charge,
        })
    }

    /// What would be free with a cross leverage of `lev` for `asset`, position
    /// and orders as they are. `None` where [`Self::figures`] has none, or
    /// the asset is isolated.
    #[must_use]
    pub fn room_at(&self, uid: u32, asset: Asset, lev: u32) -> Option<i128> {
        let am = self.assets.get(&asset).filter(|a| a.known && !self.blind)?;
        let acct = self.known(uid)?;
        let open = acct.pos.iter().any(|x| x.1.s != 0);
        if acct.mode == Mode::Portfolio || (self.funding && open) {
            return None;
        }
        let own = acct.pos(asset).copied();
        let own = own.unwrap_or(self.default_pos(asset));
        if own.iso {
            return None;
        }
        let none = Entry::default();
        let entry = acct.entry(asset).unwrap_or(&none);
        let (pos, mark) = (i128::from(own.s), i128::from(am.mark));
        let orders = need(entry.ntl, entry.sz, pos, mark);
        let value = mul(pos.abs(), mark);
        let (free, _) = self.free_and_held(acct, am.dex, entry.reserved)?;
        let back = fdiv(value, i128::from(own.lev.max(1)));
        let lev = i128::from(lev.max(1));
        let held = fdiv(value, lev).saturating_add(fdiv(orders, lev));
        Some(free.saturating_add(back).saturating_sub(held))
    }

    /// How far an order that matches at once is covered. Where
    /// [`Self::budget`] says nothing, one that passes the check at its full
    /// size is, its margin taken at the mark as [`Budget::take`] does; so is one
    /// that only reduces a position.
    #[must_use]
    pub fn cover(&self, uid: u32, asset: Asset, side: Side, px: u64, sz: u64) -> Cover {
        if !self.assets.contains_key(&asset) {
            return Cover::Whole;
        }
        if let Some(b) = self.budget(uid, asset, side) {
            return Cover::UpTo(b);
        }
        let Some(mut whole) = self.measure(uid, asset, side, px, sz, false) else {
            return Cover::Unknown;
        };
        // The figures take a price under the mark as it is.
        let mark = i128::from(self.asset(asset).mark);
        let under = mark.saturating_sub(i128::from(px)).max(0);
        if under > 0 {
            let lev = self.position(uid, asset).map(|p| p.lev);
            let lev = lev.unwrap_or(self.default_pos(asset).lev).max(1);
            let more = fdiv(mul(under, i128::from(sz)), i128::from(lev));
            whole.room = whole.room.saturating_sub(more).saturating_sub(1);
        }
        match whole.verdict() {
            Verdict::Pass => Cover::Whole,
            _ => Cover::Unknown,
        }
    }

    /// What the account can spend on an order that matches at once. `None`
    /// where the rule was not seen to hold: the order reduces a position, adds
    /// to an isolated one or adds no reservation, or there are no figures.
    #[must_use]
    pub fn budget(&self, uid: u32, asset: Asset, side: Side) -> Option<Budget> {
        let mark = self.assets.get(&asset)?.mark;
        let one = self.figures(uid, asset, side, mark, 1, true)?;
        let acct = self.users.get(&uid)?;
        let own = acct.pos(asset).copied();
        let own = own.unwrap_or(self.default_pos(asset));
        let buy = side == Side::Bid;
        let reduces = own.s != 0 && (own.s > 0) != buy;
        if !one.adds || reduces || (own.iso && own.s != 0) {
            return None;
        }
        let (mark, lev) = (i128::from(mark), i128::from(own.lev.max(1)));
        Some(Budget {
            free: one.room.saturating_add(fdiv(mark, lev)),
            buy,
            mark,
            lev,
            lots: 0,
        })
    }

    /// What the other dexes of a unified account have free but do not lend to
    /// `dex`: each keeps the margin its positions would need at
    /// [`lend_leverage`]. Recorded: an account with 36 dollars free in the main
    /// dex, all of it under that limit, was refused 141 orders elsewhere.
    /// Not for portfolio margin: such accounts went past it.
    fn kept_elsewhere(&self, acct: &Acct, dex: u32) -> i128 {
        if acct.mode != Mode::Unified {
            return 0;
        }
        let coll = self.collateral(dex);
        let dexes = u32::try_from(self.coll.len()).unwrap_or(u32::MAX);
        let others = (0..dexes).filter(|&d| d != dex && self.collateral(d) == coll);
        others.fold(0i128, |kept, d| {
            let (mut free, mut more) = (acct.cash(d), 0i128);
            let here = acct.pos.iter().filter(|x| x.1.s != 0 && !x.1.iso);
            for (asset, p) in here {
                let am = self.asset(*asset);
                if am.dex != d {
                    continue;
                }
                let worth = mul(i128::from(p.s), i128::from(am.mark));
                let value = worth.saturating_abs();
                let margin = fdiv(value, i128::from(p.lev.max(1)));
                free = free.saturating_add(worth).saturating_sub(margin);
                let lent = fdiv(value, lend_leverage(d)).saturating_sub(margin);
                more = more.saturating_add(lent.max(0));
            }
            if more == 0 {
                return kept;
            }
            let there = acct.trk.iter().filter(|x| self.asset(x.0).dex == d);
            let held = there.fold(0i128, |sum, x| sum.saturating_add(x.1.reserved));
            kept.saturating_add(more.min(free.saturating_sub(held)).max(0))
        })
    }

    /// Free margin of the dexes that share `dex`'s balance, with `back` (the
    /// leg's asset's own reservation) given back, and the sum of what the
    /// open orders there reserve.
    fn free_and_held(&self, acct: &Acct, dex: u32, back: i128) -> Option<(i128, i128)> {
        let coll = self.collateral(dex)?;
        let unified = acct.mode != Mode::Standard;
        let shares = |d: u32| d == dex || (unified && self.collateral(d) == Some(coll));
        let mut free = back;
        let mut held = 0i128;
        let dexes = self.coll.len().max(acct.cash.len());
        let dexes = u32::try_from(dexes).unwrap_or(u32::MAX);
        for d in (0..dexes).filter(|&d| shares(d)) {
            free = free.saturating_add(acct.cash(d));
        }
        for (asset, p) in acct.pos.iter().filter(|x| x.1.s != 0) {
            let am = self.asset(*asset);
            if !shares(am.dex) {
                continue;
            }
            let (lots, mark) = (i128::from(p.s), i128::from(am.mark));
            let value = mul(lots.abs(), mark);
            if !p.iso {
                free = free
                    .saturating_add(mul(lots, mark))
                    .saturating_sub(fdiv(value, i128::from(p.lev.max(1))));
            }
        }
        for (asset, entry) in &acct.trk {
            if shares(self.asset(*asset).dex) {
                held = held.saturating_add(entry.reserved);
            }
        }
        if unified {
            if let Some(spot) = acct.spot.iter().find(|x| x.0 == coll) {
                free = free.saturating_add(fdiv(spot.1.saturating_sub(spot.2), 100));
            }
        }
        Some((free.saturating_sub(held), held))
    }

    /// Free margin of a followed account in the dexes with collateral
    /// `token`, in micro-dollars.
    #[must_use]
    pub fn free_of(&self, uid: u32, token: u32) -> Option<i128> {
        let acct = self.known(uid)?;
        let dexes = 0..u32::try_from(self.coll.len()).unwrap_or(u32::MAX);
        let mut held = dexes.filter(|&d| self.collateral(d) == Some(token));
        Some(self.free_and_held(acct, held.next()?, 0)?.0)
    }

    /// [`Self::free_of`] in the middle of a block: with `spot` wei of the token
    /// that are not held, in the place of the balance at its start.
    #[must_use]
    pub fn free_with(&self, uid: u32, token: u32, spot: i128) -> Option<i128> {
        let acct = self.users.get(&uid).filter(|a| a.followed && !self.blind)?;
        if self.funding && acct.pos.iter().any(|x| x.1.s != 0) {
            return None;
        }
        let dexes = 0..u32::try_from(self.coll.len()).unwrap_or(u32::MAX);
        let mut held = dexes.filter(|&d| self.collateral(d) == Some(token));
        let (free, _) = self.free_and_held(acct, held.next()?, 0)?;
        if acct.mode == Mode::Standard {
            return Some(free);
        }
        let then = acct.spot.iter().find(|x| x.0 == token);
        let then = then.map_or(0, |x| fdiv(x.1.saturating_sub(x.2), 100));
        Some(free.saturating_sub(then).saturating_add(fdiv(spot, 100)))
    }

    /// Why [`Margin::check`] abstained.
    #[must_use]
    pub fn why(&self, uid: u32) -> &'static str {
        match self.users.get(&uid) {
            _ if self.blind => "margin: fills of a block were not given",
            None => "margin: account not in the state file",
            Some(a) if !a.followed => "margin: account not followed any more",
            Some(a) if a.spot_open => "margin: spot funds moved, balance not known",
            Some(a) if a.mode == Mode::Portfolio => "margin: portfolio margin",
            Some(a) if self.funding && a.pos.iter().any(|x| x.1.s != 0) => {
                "margin: funding was settled"
            }
            Some(_) => "margin: too near the limit, or a market we do not know",
        }
    }

    /// The margin check of one leg that is not a trigger order and not a
    /// post-only order that crosses. `crosses`: it would match at once; such
    /// a leg is measured as one lot.
    #[must_use]
    pub fn check(
        &self,
        uid: u32,
        asset: Asset,
        side: Side,
        px: u64,
        sz: u64,
        crosses: bool,
    ) -> Verdict {
        if !self.assets.contains_key(&asset) {
            // Not a perp: this rule says nothing.
            return Verdict::Pass;
        }
        let verdict = self
            .measure(uid, asset, side, px, sz, crosses)
            .map_or(Verdict::Abstain, |f| f.verdict());
        // Portfolio margin asks for no more than a unified account's rule: of
        // the orders that pass it in blocks 1232430001..=1232440000 none was
        // refused for margin (1,211); of 427 that do not, 11 were.
        if verdict == Verdict::Refuse && self.mode(uid) == Some(Mode::Portfolio) {
            return Verdict::Abstain;
        }
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BTC: Asset = 0;
    const ALT: Asset = 110_003;
    const U: u32 = 7;

    /// Dex 0 and 1 share collateral 0; BTC at mark 100, default leverage 20.
    fn state(mode: Mode, cash: i128) -> Margin {
        let mut m = Margin::new(vec![0, 0]);
        m.add_asset(BTC, 0);
        m.set_asset(BTC, 100, 100, 20, false);
        m.add_asset(ALT, 1);
        m.set_asset(ALT, 50, 50, 10, false);
        m.add_user(U, mode);
        m.set_cash(U, 0, cash);
        m
    }

    #[test]
    fn red_is_zero_while_the_side_only_reduces() {
        assert_eq!(red(1_000, 10, 10, 100), 0);
        assert_eq!(red(1_000, 10, 12, 100), 0);
    }

    #[test]
    fn red_takes_the_smaller_of_two_measures() {
        // 10 lots worth 1,000, 4 of them reduce at mark 100: 600 either way.
        assert_eq!(red(1_000, 10, 4, 100), 600);
        // Mark above the orders' price: notional less 4 marks is smaller.
        assert_eq!(red(1_000, 10, 4, 150), 400);
        // Mark below: the remaining lots at the average price are smaller.
        assert_eq!(red(1_000, 10, 4, 50), 600);
        assert_eq!(red(1_000, 10, 4, 300), 0);
    }

    #[test]
    fn need_is_the_larger_side() {
        // Flat: asks count whole, bids are reduced by nothing.
        assert_eq!(need([1_000, 700], [10, 7], 0, 100), 1_000);
        // Long 2: bids count whole, asks lose 4 lots.
        assert_eq!(need([300, 1_000], [3, 10], 2, 100), 600);
        // Short 2: asks count whole, bids lose 4 lots.
        assert_eq!(need([1_000, 300], [10, 3], -2, 100), 600);
        assert_eq!(need([0, 0], [0, 0], 5, 100), 0);
    }

    #[test]
    fn a_resting_order_reserves_its_notional_over_leverage() {
        let mut m = state(Mode::Standard, 1_000);
        m.rested(U, BTC, 1, Side::Bid, 100, 40);
        let e = m.users[&U].entry(BTC).cloned().unwrap_or_default();
        assert_eq!((e.ntl, e.sz, e.reserved), ([4_000, 0], [40, 0], 200));
        m.gone(1);
        assert!(m.users[&U].entry(BTC).is_none());
    }

    #[test]
    fn a_partial_fill_keeps_the_tracked_size() {
        let mut m = state(Mode::Standard, 1_000);
        m.rested(U, BTC, 1, Side::Bid, 100, 40);
        m.fill(U, BTC, true, 100, 10, 0);
        let e = m.users[&U].entry(BTC).cloned().unwrap_or_default();
        // Long 10 now: the bid counts whole, at its first size.
        assert_eq!((e.ntl[0], e.sz[0], e.reserved), (4_000, 40, 200));
        assert_eq!(m.users[&U].cash(0), 0);
        assert_eq!(m.position(U, BTC).map(|p| p.s), Some(10));
    }

    #[test]
    fn refuses_a_leg_the_balance_cannot_cover() {
        let m = state(Mode::Standard, 1_000);
        // 300 lots at 100 over 20 = 1,500 needed, 1,000 there.
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 300, false), Verdict::Refuse);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 200, false), Verdict::Pass);
    }

    #[test]
    fn earlier_orders_use_up_the_room() {
        let mut m = state(Mode::Standard, 1_000);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 120, false), Verdict::Pass);
        m.rested(U, BTC, 1, Side::Bid, 100, 120);
        // 600 reserved, 240 lots need 1,200: over the 1,000.
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 120, false), Verdict::Refuse);
        m.gone(1);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 120, false), Verdict::Pass);
    }

    #[test]
    fn a_leg_that_adds_no_reservation_is_never_refused() {
        let mut m = state(Mode::Standard, -1_000);
        m.set_position(
            U,
            BTC,
            Pos {
                s: 10,
                lev: 20,
                iso: false,
                iu: 0,
            },
        );
        // Free is -50. Selling up to twice the long reserves nothing.
        assert_eq!(m.check(U, BTC, Side::Ask, 100, 20, false), Verdict::Pass);
        assert_eq!(m.check(U, BTC, Side::Ask, 100, 21, false), Verdict::Refuse);
    }

    #[test]
    fn a_leg_that_matches_at_once_is_measured_as_one_lot() {
        let m = state(Mode::Standard, 1_000);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 300, true), Verdict::Pass);
    }

    #[test]
    fn a_price_past_the_mark_counts_its_loss() {
        let m = state(Mode::Standard, 1_000);
        // Reserves min(px, mark) * 100 / 20 = 500, loses (105 - 100) * 100.
        let f = m.figures(U, BTC, Side::Bid, 105, 100, false);
        assert_eq!(f.map(|f| (f.room, f.own_loss)), Some((0, 500)));
        assert_eq!(m.check(U, BTC, Side::Bid, 106, 100, false), Verdict::Refuse);
    }

    /// The main dex keeps a tenth of its positions' value for itself.
    #[test]
    fn a_unified_account_borrows_from_the_main_dex_only_what_that_can_lend() {
        let with = |mode, equity: i128| {
            // 1,000 BTC lots worth 100,000: 5,000 of margin at 20 times.
            let mut m = state(mode, equity - 100_000);
            let p = Pos {
                s: 1_000,
                lev: 20,
                iso: false,
                iu: 0,
            };
            m.set_position(U, BTC, p);
            m
        };
        let alt = |m: &Margin, sz| m.check(U, ALT, Side::Bid, 50, sz, false);
        // 2,000 more than the margin, but less than the tenth.
        let m = with(Mode::Unified, 7_000);
        assert_eq!(alt(&m, 1), Verdict::Refuse);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 1, false), Verdict::Pass);
        // 20 over the tenth: enough for 4 lots at 10 times.
        let m = with(Mode::Unified, 10_020);
        assert_eq!(alt(&m, 4), Verdict::Pass);
        assert_eq!(alt(&m, 5), Verdict::Refuse);
        // Less than its margin: what is missing counts in full.
        let mut m = with(Mode::Unified, 4_900);
        m.set_cash(U, 1, 110);
        assert_eq!(alt(&m, 2), Verdict::Pass);
        assert_eq!(alt(&m, 3), Verdict::Refuse);
        // Portfolio margin is not held to it.
        let m = with(Mode::Portfolio, 7_000);
        assert_eq!(alt(&m, 1), Verdict::Pass);
        // A builder dex lends all but its margin.
        let mut m = state(Mode::Unified, 0);
        let p = Pos {
            s: 100,
            lev: 20,
            iso: false,
            iu: 0,
        };
        m.set_position(U, ALT, p);
        m.set_cash(U, 1, 260 - 5_000);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 2, false), Verdict::Pass);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 3, false), Verdict::Refuse);
    }

    /// The other open orders weigh on a leg priced past the mark.
    #[test]
    fn a_price_past_the_mark_costs_on_what_other_orders_reserve() {
        let mut m = state(Mode::Unified, 1_000);
        m.rested(U, ALT, 1, Side::Bid, 50, 160);
        // Another dex's order reserves 800 of 1,000. One lot at 100 over 20
        // reserves 5; priced 1% past the mark it costs 1 more, and 20 times
        // 1% of the 800.
        let at = |px, crosses| m.figures(U, BTC, Side::Bid, px, 1, crosses);
        let f = |px, crosses| at(px, crosses).map(|f| (f.room, f.charge));
        assert_eq!(f(100, false), Some((195, 0)));
        assert_eq!(f(101, false), Some((194, 160)));
        assert_eq!(f(101, true), Some((194, 0)));
        assert_eq!(m.check(U, BTC, Side::Bid, 101, 1, false), Verdict::Pass);
        assert_eq!(m.check(U, BTC, Side::Bid, 102, 1, false), Verdict::Refuse);
        assert_eq!(m.check(U, BTC, Side::Bid, 102, 1, true), Verdict::Pass);
    }

    /// A leg is measured against its own side, not the larger other one.
    #[test]
    fn a_leg_on_the_smaller_side_is_refused_for_its_own_side() {
        let mut m = state(Mode::Standard, 1_000);
        // Bids for 200 reserve all 1,000; asks reserve nothing more.
        m.rested(U, BTC, 1, Side::Bid, 100, 200);
        assert_eq!(m.check(U, BTC, Side::Ask, 100, 200, false), Verdict::Pass);
        // With 600 left for the asset, asks for 120 fit.
        m.set_cash(U, 0, 600);
        assert_eq!(m.check(U, BTC, Side::Ask, 100, 120, false), Verdict::Pass);
        let more = m.check(U, BTC, Side::Ask, 100, 121, false);
        assert_eq!(more, Verdict::Refuse);
    }

    #[test]
    fn abstains_when_a_leg_past_the_mark_comes_near_the_limit() {
        let f = |room, charge| Figures {
            gate: true,
            adds: true,
            room,
            own_loss: 1,
            charge,
        };
        assert_eq!(f(1_050, 1_000).verdict(), Verdict::Abstain);
        assert_eq!(f(1_051, 1_000).verdict(), Verdict::Pass);
        assert_eq!(f(950, 1_000).verdict(), Verdict::Abstain);
        assert_eq!(f(949, 1_000).verdict(), Verdict::Refuse);
        assert_eq!(f(0, 0).verdict(), Verdict::Pass);
        assert_eq!(f(-1, 0).verdict(), Verdict::Refuse);
        assert_eq!(f(-1, 10).verdict(), Verdict::Refuse);
    }

    #[test]
    fn no_answer_for_accounts_and_assets_we_do_not_follow() {
        let mut m = state(Mode::Portfolio, 1_000);
        // What a unified account could not pay, portfolio margin may allow.
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 1, false), Verdict::Pass);
        let much = m.check(U, BTC, Side::Bid, 100, 1_000_000, false);
        assert_eq!(much, Verdict::Abstain);
        assert!(m.figures(U, BTC, Side::Bid, 100, 1, false).is_none());
        assert_eq!(m.check(8, BTC, Side::Bid, 100, 1, false), Verdict::Abstain);
        let mut s = state(Mode::Standard, 1_000);
        s.unfollow(U);
        assert_eq!(s.check(U, BTC, Side::Bid, 100, 1, false), Verdict::Abstain);
        m.add_asset(5, 0);
        m.add_user(9, Mode::Standard);
        assert_eq!(m.check(9, 5, Side::Bid, 100, 1, false), Verdict::Abstain);
        // A spot pair: not this rule's.
        assert_eq!(m.check(9, 10_107, Side::Bid, 100, 1, false), Verdict::Pass);
    }

    #[test]
    fn spot_activity_stops_a_unified_account_until_its_balance_is_given() {
        const SPOT: Asset = 10_107;
        let mut m = state(Mode::Unified, 1_000);
        m.add_user(8, Mode::Standard);
        m.add_user(9, Mode::Unified);
        m.seed_spot_order(9, SPOT, 77);
        m.rested(8, SPOT, 1, Side::Bid, 5, 5);
        m.fill(8, SPOT, true, 5, 5, 0);
        assert_eq!(m.open_spot(), [0u32; 0]);
        let ask = |m: &Margin| m.check(U, BTC, Side::Bid, 100, 1, false);
        assert_eq!(ask(&m), Verdict::Pass);
        m.rested(U, SPOT, 2, Side::Bid, 5, 5);
        m.fill(U, SPOT, false, 5, 5, 0);
        m.gone(77);
        assert_eq!(m.open_spot(), [U, 9]);
        assert_eq!(ask(&m), Verdict::Abstain);
        assert!(m.figures(U, BTC, Side::Bid, 100, 1, false).is_none());
        // What the account has now is what is given, not what it had.
        m.settle_spot(U, vec![(0, 70_000, 10_000)]);
        assert_eq!(m.open_spot(), [9]);
        assert_eq!(ask(&m), Verdict::Pass);
        let f = m.figures(U, BTC, Side::Bid, 100, 1, false);
        let mut fresh = state(Mode::Unified, 1_000);
        fresh.set_spot(U, 0, 70_000, 10_000);
        assert_eq!(f, fresh.figures(U, BTC, Side::Bid, 100, 1, false));
        // Nothing is open, so nothing is taken.
        m.settle_spot(U, vec![(0, 0, 0)]);
        assert_eq!(f, m.figures(U, BTC, Side::Bid, 100, 1, false));
    }

    #[test]
    fn funding_ends_the_answers_of_accounts_with_a_position() {
        let mut m = state(Mode::Standard, 1_000);
        m.fill(U, BTC, true, 100, 1, 0);
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 1, false), Verdict::Pass);
        m.funding_settled();
        assert_eq!(m.check(U, BTC, Side::Bid, 100, 1, false), Verdict::Abstain);
    }

    #[test]
    fn a_unified_account_counts_spot_and_every_dex_of_the_collateral() {
        let mut m = state(Mode::Unified, 100);
        m.set_cash(U, 1, 200);
        m.set_spot(U, 0, 70_000, 10_000);
        // 100 + 200 + 600 = 900 free; 100 lots of ALT at 50 over 10 = 500.
        let f = m.figures(U, ALT, Side::Bid, 50, 100, false);
        assert_eq!(f.map(|f| f.room), Some(900 - 500));
        let mut s = state(Mode::Standard, 100);
        s.set_cash(U, 1, 200);
        let f = s.figures(U, ALT, Side::Bid, 50, 100, false);
        assert_eq!(f.map(|f| f.room), Some(200 - 500));
    }

    #[test]
    fn a_cross_fill_moves_cash_and_position() {
        let mut m = state(Mode::Standard, 1_000);
        m.fill(U, BTC, false, 100, 3, 2);
        assert_eq!(m.users[&U].cash(0), 1_298);
        assert_eq!(m.position(U, BTC).map(|p| p.s), Some(-3));
    }

    #[test]
    fn an_isolated_fill_moves_margin_between_position_and_balance() {
        let mut m = state(Mode::Standard, 1_000);
        m.leverage(U, BTC, 10, false);
        m.fill(U, BTC, true, 100, 10, 1);
        // Pays 1,001, puts 100 + 1 in: the position holds -1,001 + 101.
        let p = m.position(U, BTC);
        assert_eq!(p.map(|p| (p.s, p.iu)), Some((10, -900)));
        assert_eq!(m.users[&U].cash(0), 1_000 - 101);
        // Closing all at 110 hands the whole margin back.
        m.fill(U, BTC, false, 110, 10, 1);
        assert_eq!(m.position(U, BTC).map(|p| (p.s, p.iu)), Some((0, 0)));
        assert_eq!(m.users[&U].cash(0), 1_000 - 101 + 199);
    }

    #[test]
    fn leverage_changes_what_orders_reserve() {
        let mut m = state(Mode::Standard, 1_000);
        m.rested(U, BTC, 1, Side::Bid, 100, 40);
        m.leverage(U, BTC, 5, true);
        assert_eq!(m.users[&U].entry(BTC).map(|e| e.reserved), Some(800));
        assert!(m.follows(U));
        // Turning a position isolated was not recorded.
        m.fill(U, BTC, true, 100, 1, 0);
        m.leverage(U, BTC, 5, false);
        assert!(!m.follows(U));
    }

    #[test]
    fn undo_puts_the_block_back_and_keeps_the_mark() {
        let mut m = state(Mode::Standard, 1_000);
        m.rested(U, BTC, 1, Side::Bid, 100, 40);
        let before = m.users[&U].clone();
        m.begin();
        m.gone(1);
        m.rested(U, BTC, 2, Side::Ask, 101, 5);
        m.fill(U, BTC, true, 100, 10, 1);
        m.pay(U, Purse::Dex(0), -5);
        m.unfollow(U);
        m.traded(BTC, 99);
        m.traded(BTC, 98);
        let new_mark = MarkInput {
            asset: BTC,
            cands: [97 * MARK_SCALE; 8],
            n: 1,
            main: true,
            spot: 0,
        };
        m.mark_from(&new_mark, None, None);
        m.undo();
        let mut after = m.users[&U].clone();
        after.stamp = before.stamp;
        assert_eq!(after, before);
        assert_eq!(m.orders.len(), 1);
        // A trade of ours that native did not have is no last trade.
        assert_eq!((m.asset(BTC).last, m.mark(BTC)), (100, 97));
        // A second run of the same block undoes again.
        m.gone(1);
        m.undo();
        assert_eq!(m.orders.len(), 1);
        assert_eq!(m.users[&U].entry(BTC).map(|e| e.reserved), Some(200));
    }

    #[test]
    fn the_mark_is_the_middle_of_the_given_prices_and_the_book() {
        let mut m = state(Mode::Standard, 0);
        let s = MARK_SCALE;
        let mut c = [0u128; 8];
        (c[0], c[1]) = (104 * s, 110 * s);
        let main = MarkInput {
            asset: BTC,
            cands: c,
            n: 2,
            main: true,
            spot: 0,
        };
        // Book 101 / 103, last 100: its price is 101; middle of 104, 101, 110.
        m.mark_from(&main, Some(101), Some(103));
        assert_eq!(m.mark(BTC), 104);
        // One price only: it is the mark.
        m.mark_from(&MarkInput { n: 1, ..main }, Some(101), Some(103));
        assert_eq!(m.mark(BTC), 104);
        // A builder dex: all given prices and the book's; an even count
        // takes the mean, half to even.
        (c[0], c[1], c[2]) = (51 * s, 52 * s + s / 2, 60 * s);
        let dex = MarkInput {
            asset: ALT,
            cands: c,
            n: 3,
            main: false,
            spot: 0,
        };
        m.mark_from(&dex, None, Some(49));
        // Last 50 joins: 50, 51, 52.5, 60 -> 51.75 -> 52.
        assert_eq!(m.mark(ALT), 52);
        (c[0], c[1]) = (51 * s, 52 * s);
        m.traded(ALT, 70);
        m.mark_from(
            &MarkInput {
                cands: c,
                n: 2,
                ..dex
            },
            None,
            None,
        );
        // 51, 52, 70 -> 52; then 51 and 52 alone with no last and no mark.
        assert_eq!(m.mark(ALT), 52);
        assert_eq!(half_even(51 * s + s / 2), 52);
        assert_eq!(half_even(52 * s + s / 2), 52);
    }
}
