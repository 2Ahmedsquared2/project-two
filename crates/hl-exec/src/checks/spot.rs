//! "Insufficient spot balance".
//!
//! Per account and token native keeps a total and a hold, in the token's
//! wei. A resting buy holds `price * size` of the quote token, a resting
//! sell its remaining size of the base token; an outcome market is the same
//! with the outcome token as base and USDC as quote. At the state file of
//! 1232430000 the stored hold equals the sum over the resting orders in
//! every cell (1,925 cells), and rolled over 10,000 blocks every hold is
//! equal at the end file.
//!
//! The check, for the token the order would hold, `free = total - hold`,
//! `need` the hold of the whole order, the old order of a modify taken off:
//!
//! - post-only and GTC: refused when `free < need` (7,040 of 7,147
//!   refusals predicted in the test blocks, none wrongly). Equality passes.
//! - IOC with enough free: passes. Short of it native first takes the
//!   account's resting orders of that token off the book; the leg is refused
//!   here only when the total does not pay one lot and nothing is held (so
//!   there is nothing to take off). Otherwise native cuts the size, by a
//!   rule 16 legs do not establish: no answer.
//!
//! The refusal spends two order ids. A post-only order that would cross is
//! refused for that first.
//!
//! What we hold of a balance is a range. `total` is the least the account
//! may have, and is mostly exact. It may have more after a move we know only
//! a bound of ([`SpotBalances::may_have_lost`]), after a credit no action
//! shows ([`SpotBalances::may_have_gained`]), and when a trade or a hold of
//! native's took more than we had. An order that the least amount covers
//! passes; one that the most amount does not cover is refused.
//!
//! What the free balance covers also passes for a portfolio-margin account
//! (322 orders, none refused for the balance) and for a unified account whose
//! perp positions use the token as collateral (933, none refused); there the
//! hook asks the margin too.
//!
//! No answer (abstention): an order between the two; one that the balance of
//! those two kinds of account does not cover, as they can borrow or use
//! margin; an account after an action that moves funds and is not applied here, after an
//! EVM transaction or after a fill of ours whose fee is not known; a market
//! whose tokens the state file does not hold; a short IOC on an outcome market.

use std::collections::HashMap;

use super::{ix, Journaled, Verdict};
use crate::account::UserId;
use crate::engine::Fx;
use crate::hook::StateLeg;
use crate::types::{Fill, Oid, Px, RejectReason, Side, Sz, Tif};

/// What a book trades.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Market {
    /// A perp: no spot balance is held.
    #[default]
    Perp,
    /// A spot pair or outcome market whose tokens are not known.
    Unknown,
    /// A spot pair or an outcome market. One tick times one lot is one wei
    /// of the quote token.
    Pair {
        /// Base token.
        base: u16,
        /// Quote token.
        quote: u16,
        /// Wei of the base token in one lot.
        base_wei: u64,
        /// An outcome market.
        outcome: bool,
    },
}

/// How an account keeps its collateral, as far as this rule asks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Spot and perp balances apart.
    #[default]
    Standard,
    /// Unified account.
    Unified,
    /// Portfolio margin.
    Portfolio,
}

/// One account's balance of one token, in wei.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cell {
    /// The balance, or the least it may be.
    pub total: i128,
    /// Held by resting orders.
    pub hold: i128,
    /// The most that native's fees for fills of ours may take off `total`.
    pub owed: i128,
    /// The most that its rebates may add.
    pub rebate: i128,
}

/// What does not change with a block's undo.
#[allow(clippy::struct_excessive_bools)] // Four separate facts, not a state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Facts {
    /// `Some`: the state file was read for this account, and no cell means
    /// no balance.
    mode: Option<Mode>,
    /// An action moved its funds in a way not applied here.
    moved: bool,
    /// It sent an EVM transaction.
    evm: bool,
    /// It has, or had, a perp position, perp cash or a perp fill.
    perp: bool,
    /// It may have been credited unseen.
    gained: bool,
}

/// Block state of one account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flags {
    /// A fill took more than we knew of: there was a credit we did not see.
    short: bool,
    /// A number did not fit.
    broken: bool,
}

/// What a resting order holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    uid: UserId,
    token: u16,
    /// Wei per lot.
    per_lot: u128,
    lots: u64,
}

type CellKey = (u32, u16);

/// A fee is at most one part in this many of what the side got.
const FEE_PART: i128 = 50;
/// A rebate is at most one part in this many of the fill.
const REBATE_PART: i128 = 1_000;

/// The rule's state.
#[derive(Clone, Debug, Default)]
pub struct SpotBalances {
    on: bool,
    /// Fills were lost: no balance is known any more.
    lost: bool,
    markets: Vec<Market>,
    collateral: Vec<u16>,
    facts: Vec<Facts>,
    flags: Journaled<Flags>,
    cells: HashMap<CellKey, Cell, Fx>,
    /// How much more than its cell an account may have of a token.
    above: HashMap<CellKey, i128, Fx>,
    cell_journal: Vec<(CellKey, Option<Cell>)>,
    held: HashMap<Oid, Held, Fx>,
    held_journal: Vec<(Oid, Option<Held>)>,
    journaling: bool,
    /// Accounts marked as moved since [`SpotBalances::start_marks`].
    fresh: Vec<UserId>,
}

fn amount(per_lot: u128, lots: u64) -> Option<i128> {
    i128::try_from(per_lot.checked_mul(u128::from(lots))?).ok()
}

impl SpotBalances {
    /// Turns the rule on.
    pub fn enable(&mut self) {
        self.on = true;
    }

    /// Whether the rule is on.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Says what `book` trades.
    pub fn set_market(&mut self, book: u32, market: Market) {
        let at = ix(book);
        if at >= self.markets.len() {
            self.markets.resize(at.saturating_add(1), Market::Perp);
        }
        if let Some(m) = self.markets.get_mut(at) {
            *m = market;
        }
    }

    /// What `book` trades.
    #[must_use]
    pub fn market(&self, book: u32) -> Market {
        self.markets.get(ix(book)).copied().unwrap_or_default()
    }

    /// `token` is the collateral of a perp dex.
    pub fn set_collateral(&mut self, token: u16) {
        if !self.collateral.contains(&token) {
            self.collateral.push(token);
        }
    }

    fn facts_mut(&mut self, uid: UserId) -> Option<&mut Facts> {
        let at = ix(uid.0);
        if uid == UserId::NONE {
            return None;
        }
        if at >= self.facts.len() {
            self.facts.resize(at.saturating_add(1), Facts::default());
        }
        self.facts.get_mut(at)
    }

    fn facts(&self, uid: UserId) -> Facts {
        self.facts.get(ix(uid.0)).copied().unwrap_or_default()
    }

    /// The state file holds this account, in this mode.
    pub fn track(&mut self, uid: UserId, mode: Mode) {
        if let Some(f) = self.facts_mut(uid) {
            f.mode = Some(mode);
        }
    }

    /// The account has a perp position, perp cash or a perp fill.
    pub fn mark_perp(&mut self, uid: UserId) {
        if let Some(f) = self.facts_mut(uid) {
            f.perp = true;
        }
    }

    /// The account sent an EVM transaction.
    pub fn mark_evm(&mut self, uid: UserId) {
        if let Some(f) = self.facts_mut(uid) {
            f.evm = true;
        }
    }

    /// An action moved the account's funds in a way not applied here.
    pub fn mark_moved(&mut self, uid: UserId) {
        if !self.on {
            return;
        }
        if let Some(f) = self.facts_mut(uid) {
            if !f.moved {
                f.moved = true;
                self.fresh.push(uid);
            }
        }
    }

    /// Before a block's actions are read: forget which marks are new.
    pub fn start_marks(&mut self) {
        self.fresh.clear();
    }

    /// Takes back the marks made since [`SpotBalances::start_marks`]: native's
    /// block says which of the actions went through, and the caller marks
    /// those again.
    pub fn undo_marks(&mut self) {
        while let Some(uid) = self.fresh.pop() {
            if let Some(f) = self.facts_mut(uid) {
                f.moved = false;
            }
        }
    }

    /// The account's mode, if the state file was read for it.
    #[must_use]
    pub fn mode(&self, uid: UserId) -> Option<Mode> {
        self.facts(uid).mode
    }

    /// Whether what the account has will not be known again.
    #[must_use]
    pub fn is_lost(&self, uid: UserId) -> bool {
        self.may_have_less(uid) || self.facts(uid).gained
    }

    /// Whether the account may have less than its cells say.
    #[must_use]
    pub fn may_have_less(&self, uid: UserId) -> bool {
        let f = self.facts(uid);
        let account = f.mode.is_none() || f.moved || f.evm;
        !self.on || self.lost || account || self.flags.get(uid.0).broken
    }

    /// `(total, held)` of a token, where both are known to the last wei.
    #[must_use]
    pub fn exact(&self, uid: UserId, token: u16) -> Option<(i128, i128)> {
        let c = self.cell(uid, token);
        let open = c.owed != 0 || c.rebate != 0 || self.above.contains_key(&(uid.0, token));
        let known = !self.is_lost(uid) && !open && c.hold >= 0 && c.total >= c.hold;
        known.then_some((c.total, c.hold))
    }

    /// Whether the account's funds may have moved unseen.
    #[must_use]
    pub fn is_moved(&self, uid: UserId) -> bool {
        self.facts(uid).moved
    }

    /// The account's balance of `token` at the load. The hold is counted
    /// from the resting orders ([`super::load_orders`]).
    pub fn set_total(&mut self, uid: UserId, token: u16, total: u64) {
        let mut c = self.cell(uid, token);
        c.total = i128::from(total);
        self.put(uid, token, c);
    }

    /// Funds the account got (`wei` above 0) or gave away. Between blocks
    /// only: a block's undo does not take it back.
    pub fn moved_by(&mut self, uid: UserId, token: u16, wei: i128) {
        self.add(uid, token, wei);
    }

    /// The account may have lost up to `wei` of `token`. As
    /// [`SpotBalances::moved_by`].
    pub fn may_have_lost(&mut self, uid: UserId, token: u16, wei: i128) {
        // Not below zero: only so much of it is a doubt.
        let lost = wei.min(self.cell(uid, token).total);
        self.add(uid, token, -lost);
        let a = self.above.entry((uid.0, token)).or_default();
        *a = a.saturating_add(lost);
    }

    /// The account may have been credited, now or later, with no action that
    /// shows it.
    pub fn may_have_gained(&mut self, uid: UserId) {
        if let Some(f) = self.facts_mut(uid) {
            f.gained = true;
        }
    }

    /// Whether the state file was read for this account.
    #[must_use]
    pub fn is_tracked(&self, uid: UserId) -> bool {
        self.facts(uid).mode.is_some()
    }

    /// Adds `wei` to a total. Native lets no balance fall below zero, so a
    /// sum that does shows a credit we did not see.
    fn add(&mut self, uid: UserId, token: u16, wei: i128) {
        let mut c = self.cell(uid, token);
        let Some(t) = c.total.checked_add(wei) else {
            self.flag(uid, |f| f.broken = true);
            return;
        };
        c.total = t.max(0);
        self.put(uid, token, c);
        if t < 0 {
            self.flag(uid, |f| f.short = true);
        }
    }

    /// The account's cell of `token`; all zero without one.
    #[must_use]
    pub fn cell(&self, uid: UserId, token: u16) -> Cell {
        let c = self.cells.get(&(uid.0, token));
        c.copied().unwrap_or_default()
    }

    fn put(&mut self, uid: UserId, token: u16, c: Cell) {
        let old = self.cells.insert((uid.0, token), c);
        if self.journaling {
            self.cell_journal.push(((uid.0, token), old));
        }
    }

    fn put_held(&mut self, oid: Oid, h: Option<Held>) {
        let old = match h {
            Some(h) => self.held.insert(oid, h),
            None => self.held.remove(&oid),
        };
        if self.journaling {
            self.held_journal.push((oid, old));
        }
    }

    fn flag(&mut self, uid: UserId, set: impl FnOnce(&mut Flags)) {
        if uid == UserId::NONE {
            return;
        }
        let mut f = self.flags.get(uid.0);
        set(&mut f);
        self.flags.set(uid.0, f);
    }

    pub(crate) fn begin(&mut self) {
        self.cell_journal.clear();
        self.held_journal.clear();
        self.flags.begin();
        self.journaling = true;
    }

    pub(crate) fn undo(&mut self) {
        while let Some((k, old)) = self.cell_journal.pop() {
            match old {
                Some(c) => self.cells.insert(k, c),
                None => self.cells.remove(&k),
            };
        }
        while let Some((oid, old)) = self.held_journal.pop() {
            match old {
                Some(h) => self.held.insert(oid, h),
                None => self.held.remove(&oid),
            };
        }
        self.flags.undo();
    }

    pub(crate) fn lose(&mut self) {
        self.lost = self.on;
    }

    /// The token an order on `book` holds and its wei per lot.
    fn holds(&self, book: u32, side: Side, px: Px) -> Option<(u16, u128)> {
        match (self.market(book), side) {
            (Market::Pair { quote, .. }, Side::Bid) => Some((quote, u128::from(px.0))),
            (Market::Pair { base, base_wei, .. }, Side::Ask) => Some((base, u128::from(base_wei))),
            _ => None,
        }
    }

    /// Whether the account surely has more of the coin of `book` free than the
    /// `sz` it sells.
    pub(crate) fn keeps_some(&self, uid: UserId, book: u32, sz: Sz) -> bool {
        let Market::Pair { base, base_wei, .. } = self.market(book) else {
            return false;
        };
        let c = self.cell(uid, base);
        let least = c.total.saturating_sub(c.hold).saturating_sub(c.owed);
        let more = amount(u128::from(base_wei), sz.0.saturating_add(1));
        !self.may_have_less(uid) && more.is_some_and(|m| m <= least)
    }

    /// Adds `lots` (taken off when `release`) of an order's hold to its cell.
    fn move_hold(&mut self, h: &Held, lots: u64, release: bool) {
        let Some(wei) = amount(h.per_lot, lots) else {
            self.flag(h.uid, |f| f.broken = true);
            return;
        };
        let mut c = self.cell(h.uid, h.token);
        let new = if release {
            c.hold.checked_sub(wei)
        } else {
            c.hold.checked_add(wei)
        };
        match new {
            Some(n) => {
                c.hold = n;
                self.put(h.uid, h.token, c);
            }
            None => self.flag(h.uid, |f| f.broken = true),
        }
    }

    pub(crate) fn rested(&mut self, book: u32, uid: UserId, oid: Oid, side: Side, px: Px, sz: Sz) {
        if !self.on || uid == UserId::NONE {
            return;
        }
        let Some((token, per_lot)) = self.holds(book, side, px) else {
            if self.market(book) == Market::Unknown {
                self.mark_moved(uid);
            }
            return;
        };
        let h = Held {
            uid,
            token,
            per_lot,
            lots: sz.0,
        };
        self.put_held(oid, Some(h));
        self.move_hold(&h, sz.0, false);
    }

    pub(crate) fn unrested(&mut self, oid: Oid) {
        if !self.on {
            return;
        }
        if let Some(h) = self.held.get(&oid).copied() {
            self.put_held(oid, None);
            self.move_hold(&h, h.lots, true);
        }
    }

    pub(crate) fn resized(&mut self, oid: Oid, new: Sz) {
        let Some(h) = self.held.get(&oid).copied() else {
            return;
        };
        self.put_held(oid, Some(Held { lots: new.0, ..h }));
        if new.0 <= h.lots {
            self.move_hold(&h, h.lots - new.0, true);
        } else {
            self.move_hold(&h, new.0 - h.lots, false);
        }
    }

    /// Moves the two tokens of one side of a fill. `paid`: in the quote
    /// token's wei.
    /// What native's fee for a fill of ours may be, until its block says. In
    /// the 9,384 sides filled in blocks 1232430001..=1232440000 it was at
    /// most 0.86% of what the side got, in the token it got (on an outcome
    /// market always in the quote token). Only makers got rebates (361),
    /// all of 0.003%.
    fn owe_fee(
        &mut self,
        uid: UserId,
        market: Market,
        side: Side,
        (paid, sz): (u128, Sz),
        maker: bool,
    ) {
        let Market::Pair {
            base,
            quote,
            base_wei,
            outcome,
        } = market
        else {
            return;
        };
        let lots = amount(u128::from(base_wei), sz.0);
        let (Ok(paid), Some(lots)) = (i128::try_from(paid), lots) else {
            self.flag(uid, |f| f.broken = true);
            return;
        };
        let (token, got) = match side {
            Side::Bid if !outcome => (base, lots),
            _ => (quote, paid),
        };
        let mut c = self.cell(uid, token);
        c.owed = c.owed.saturating_add(got / FEE_PART + 1);
        self.put(uid, token, c);
        if maker {
            for (token, all) in [(base, lots), (quote, paid)] {
                let mut c = self.cell(uid, token);
                c.rebate = c.rebate.saturating_add(all / REBATE_PART + 1);
                self.put(uid, token, c);
            }
        }
    }

    fn trade(&mut self, uid: UserId, market: Market, side: Side, paid: u128, lots: u64) {
        let Market::Pair {
            base,
            quote,
            base_wei,
            ..
        } = market
        else {
            return;
        };
        let got = amount(u128::from(base_wei), lots);
        let (Ok(paid), Some(got)) = (i128::try_from(paid), got) else {
            self.flag(uid, |f| f.broken = true);
            return;
        };
        let (paid, got) = match side {
            Side::Bid => (-paid, got),
            Side::Ask => (paid, -got),
        };
        self.add(uid, quote, paid);
        self.add(uid, base, got);
    }

    /// A fill of the engine's own: both sides trade, the maker's hold goes
    /// with what filled, and native's fee is owed by both. Each side trades
    /// on its own book at its own price: on an outcome market the maker may
    /// rest on the partner book.
    pub(crate) fn own_fill(
        &mut self,
        (book, maker_book): (Option<u32>, Option<u32>),
        f: &Fill,
        taker: Option<UserId>,
        maker: Option<UserId>,
    ) {
        if !self.on {
            return;
        }
        let sides = [
            (taker, book, f.taker_side, f.px),
            (maker, maker_book, f.maker_side(), f.maker_px),
        ];
        for (i, (uid, book, side, px)) in sides.into_iter().enumerate() {
            let Some(uid) = uid else { continue };
            let market = book.map_or(Market::Unknown, |b| self.market(b));
            match market {
                Market::Perp => self.mark_perp(uid),
                Market::Unknown => self.mark_moved(uid),
                Market::Pair { .. } => {
                    let paid = u128::from(px.0) * u128::from(f.sz.0);
                    self.trade(uid, market, side, paid, f.sz.0);
                    self.owe_fee(uid, market, side, (paid, f.sz), i == 1);
                }
            }
        }
        if let Some(h) = self.held.get(&f.maker).copied() {
            let left = h.lots.saturating_sub(f.sz.0);
            self.put_held(f.maker, Some(Held { lots: left, ..h }));
            self.move_hold(&h, h.lots - left, true);
        }
    }

    /// One side of a fill as native recorded it. Holds are not touched:
    /// native's book diffs carry them. `paid`: price times size in the quote
    /// token's wei, cut to a whole one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn native_fill(
        &mut self,
        uid: UserId,
        book: Option<u32>,
        side: Side,
        paid: u128,
        lots: u64,
        fee: Option<(u16, i128)>,
        liquidation: bool,
    ) {
        if !self.on || uid == UserId::NONE {
            return;
        }
        if liquidation {
            self.mark_moved(uid);
        }
        let market = book.map_or(Market::Unknown, |b| self.market(b));
        match market {
            Market::Perp => self.mark_perp(uid),
            Market::Unknown => self.mark_moved(uid),
            Market::Pair { .. } => {
                self.trade(uid, market, side, paid, lots);
                self.native_fee(uid, book, fee);
            }
        }
    }

    /// Native's fee for one side of a fill of ours.
    pub(crate) fn native_fee(&mut self, uid: UserId, book: Option<u32>, fee: Option<(u16, i128)>) {
        let Some(Market::Pair { base, quote, .. }) = book.map(|b| self.market(b)) else {
            return;
        };
        let Some((token, wei)) = fee.filter(|f| f.0 == base || f.0 == quote) else {
            self.mark_moved(uid);
            // Not a mark of the block's actions: it is not taken back.
            self.fresh.retain(|u| *u != uid);
            return;
        };
        match wei.checked_neg() {
            Some(w) => self.add(uid, token, w),
            None => self.flag(uid, |f| f.broken = true),
        }
    }

    /// Every fill of ours in this block was native's too and has had its
    /// fee ([`super::Checks::native_fee`]): nothing is owed any more.
    pub fn fees_paid(&mut self) {
        for i in 0..self.cell_journal.len() {
            let Some(&((uid, token), _)) = self.cell_journal.get(i) else {
                break;
            };
            let c = self.cell(UserId(uid), token);
            if (c.owed, c.rebate) != (0, 0) {
                self.put(
                    UserId(uid),
                    token,
                    Cell {
                        owed: 0,
                        rebate: 0,
                        ..c
                    },
                );
            }
        }
    }

    /// The rule for one leg.
    #[must_use]
    pub fn check(&self, leg: &StateLeg<'_>) -> Verdict {
        self.judge(leg).unwrap_or(Verdict::Abstain)
    }

    /// The token is collateral of a unified account's perp positions.
    fn exposed(&self, uid: UserId, token: u16) -> bool {
        let f = self.facts(uid);
        f.mode == Some(Mode::Unified) && f.perp && self.collateral.contains(&token)
    }

    /// The token and the wei of it an order holds, when they are also
    /// collateral of its unified account's perp positions.
    pub(crate) fn holds_collateral(&self, leg: &StateLeg<'_>) -> Option<(u16, i128)> {
        let o = leg.order;
        let (token, per_lot) = self.holds(leg.book, o.side, o.px)?;
        let need = amount(per_lot, o.sz.0)?;
        self.exposed(leg.uid, token).then_some((token, need))
    }

    /// [`SpotBalances::check`], with the reason of an abstention.
    ///
    /// # Errors
    /// Why the rule has no answer.
    pub fn judge(&self, leg: &StateLeg<'_>) -> Result<Verdict, &'static str> {
        let o = leg.order;
        if !self.on {
            return Ok(Verdict::Pass);
        }
        let outcome = match self.market(leg.book) {
            Market::Perp => return Ok(Verdict::Pass),
            Market::Unknown => return Err("spot: tokens of the market not known"),
            Market::Pair { outcome, .. } => outcome,
        };
        // Native's refusal for crossing comes first (39 legs).
        if o.tif == Tif::Alo && leg.crossing.is_some() {
            return Ok(Verdict::Pass);
        }
        let facts = self.facts(leg.uid);
        let flags = self.flags.get(leg.uid.0);
        if !matches!(o.tif, Tif::Alo | Tif::Gtc | Tif::Ioc) || o.reduce_only {
            return Err("spot: reduce-only or another kind of order");
        }
        if self.lost {
            return Err("spot: fills of a corrected block were not given");
        }
        let Some(mode) = facts.mode else {
            return Err("spot: account not in the state file");
        };
        if facts.moved {
            return Err("spot: funds moved by an action that is not applied");
        }
        if facts.evm {
            return Err("spot: account sent an EVM transaction");
        }
        let (token, per_lot) = self
            .holds(leg.book, o.side, o.px)
            .ok_or("spot: tokens of the market not known")?;
        let need = amount(per_lot, o.sz.0).ok_or("spot: amount does not fit")?;
        let c = self.cell(leg.uid, token);
        if flags.broken || c.hold < 0 {
            return Err("spot: an amount did not fit");
        }
        // Native holds no more than there is: a hold above our total shows a
        // credit we did not see.
        if c.total.max(c.hold) - c.hold - c.owed >= need {
            return Ok(Verdict::Pass);
        }
        if mode == Mode::Portfolio {
            return Err("spot: portfolio margin");
        }
        if self.exposed(leg.uid, token) {
            return Err("spot: unified account with perp exposure, collateral token");
        }
        let above = self.above.get(&(leg.uid.0, token)).copied();
        let most = c.total.saturating_add(above.unwrap_or(0));
        let most = most.saturating_add(c.rebate);
        let open = facts.gained || flags.short || c.hold > c.total;
        if open || most - c.hold >= need {
            return Err("spot: only the least balance is known, and it is too small");
        }
        let refused = Ok(Verdict::Refuse(RejectReason::InsufficientSpotBalance));
        if o.tif != Tif::Ioc {
            return refused;
        }
        if outcome {
            return Err("spot: short taker on an outcome market");
        }
        let one_lot = i128::try_from(per_lot).unwrap_or(i128::MAX);
        if c.hold == 0 && most < one_lot {
            return refused;
        }
        Err("spot: short taker that native would cut, or with orders to take off")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OrderReq;

    const U: UserId = UserId(1);
    const M: UserId = UserId(2);
    /// Book 0: token 5 against token 0, 100 wei of token 5 in a lot.
    const PAIR: Market = Market::Pair {
        base: 5,
        quote: 0,
        base_wei: 100,
        outcome: false,
    };
    const REFUSED: Verdict = Verdict::Refuse(RejectReason::InsufficientSpotBalance);

    fn rule() -> SpotBalances {
        let mut r = SpotBalances::default();
        r.enable();
        r.set_market(0, PAIR);
        r.set_market(1, Market::Unknown);
        r.set_market(
            2,
            Market::Pair {
                base: 9,
                quote: 0,
                base_wei: 1,
                outcome: true,
            },
        );
        r.set_collateral(0);
        r.track(U, Mode::Standard);
        r.track(M, Mode::Standard);
        r
    }

    fn order(side: Side, px: u64, sz: u64, tif: Tif) -> OrderReq {
        OrderReq {
            asset: 10_000,
            side,
            px: Px(px),
            sz: Sz(sz),
            reduce_only: false,
            tif,
            cloid: None,
            priority: 0,
            pre_reject: None,
            oid_hint: None,
        }
    }

    fn verdict_on(r: &SpotBalances, book: u32, o: &OrderReq, crossing: Option<u64>) -> Verdict {
        r.check(&StateLeg {
            uid: U,
            book,
            order: o,
            crossing: crossing.map(Px),
            positions_known: false,
            own_order: false,
        })
    }

    fn verdict(r: &SpotBalances, o: &OrderReq) -> Verdict {
        verdict_on(r, 0, o, None)
    }

    #[test]
    fn a_buy_needs_price_times_size_of_the_quote_token_free() {
        let mut r = rule();
        r.set_total(U, 0, 1000);
        // Another buy of the account holds 7 * 100.
        r.rested(0, U, Oid(1), Side::Bid, Px(7), Sz(100));
        assert_eq!(
            r.cell(U, 0),
            Cell {
                total: 1000,
                hold: 700,
                ..Cell::default()
            }
        );
        for tif in [Tif::Alo, Tif::Gtc] {
            assert_eq!(verdict(&r, &order(Side::Bid, 3, 100, tif)), Verdict::Pass);
            assert_eq!(verdict(&r, &order(Side::Bid, 3, 101, tif)), REFUSED);
        }
    }

    #[test]
    fn a_sell_needs_its_size_of_the_base_token_free() {
        let mut r = rule();
        r.set_total(U, 5, 1000);
        r.rested(0, U, Oid(1), Side::Ask, Px(7), Sz(4));
        assert_eq!(
            r.cell(U, 5),
            Cell {
                total: 1000,
                hold: 400,
                ..Cell::default()
            }
        );
        assert_eq!(
            verdict(&r, &order(Side::Ask, 9, 6, Tif::Gtc)),
            Verdict::Pass
        );
        assert_eq!(verdict(&r, &order(Side::Ask, 9, 7, Tif::Gtc)), REFUSED);
    }

    #[test]
    fn an_account_with_no_cell_has_nothing() {
        let r = rule();
        assert_eq!(verdict(&r, &order(Side::Bid, 3, 1, Tif::Alo)), REFUSED);
    }

    #[test]
    fn off_or_on_a_perp_it_passes() {
        let mut off = SpotBalances::default();
        off.set_market(0, PAIR);
        assert_eq!(
            verdict(&off, &order(Side::Bid, 3, 1, Tif::Alo)),
            Verdict::Pass
        );
        let r = rule();
        let o = order(Side::Bid, 3, 1, Tif::Alo);
        assert_eq!(verdict_on(&r, 7, &o, None), Verdict::Pass);
    }

    #[test]
    fn a_post_only_order_that_would_cross_is_left_to_that_refusal() {
        let r = rule();
        let o = order(Side::Bid, 3, 1, Tif::Alo);
        assert_eq!(verdict_on(&r, 0, &o, Some(3)), Verdict::Pass);
        let gtc = order(Side::Bid, 3, 1, Tif::Gtc);
        assert_eq!(verdict_on(&r, 0, &gtc, Some(3)), REFUSED);
    }

    #[test]
    fn a_short_taker_is_refused_only_with_less_than_a_lot_and_nothing_held() {
        let mut r = rule();
        r.set_total(U, 5, 99);
        let sell = order(Side::Ask, 9, 3, Tif::Ioc);
        assert_eq!(verdict(&r, &sell), REFUSED);
        // A lot or more: native cuts the size, by a rule not established.
        r.set_total(U, 5, 100);
        assert_eq!(verdict(&r, &sell), Verdict::Abstain);
        r.set_total(U, 5, 300);
        assert_eq!(verdict(&r, &sell), Verdict::Pass);
        // Short of free balance with orders to take off the book first.
        r.set_total(U, 0, 5);
        r.rested(0, U, Oid(1), Side::Bid, Px(1), Sz(5));
        assert_eq!(
            verdict(&r, &order(Side::Bid, 9, 3, Tif::Ioc)),
            Verdict::Abstain
        );
    }

    #[test]
    fn a_short_taker_on_an_outcome_market_has_no_answer() {
        let r = rule();
        let sell = order(Side::Ask, 9, 3, Tif::Ioc);
        assert_eq!(verdict_on(&r, 2, &sell, None), Verdict::Abstain);
        let rest = order(Side::Ask, 9, 3, Tif::Gtc);
        assert_eq!(verdict_on(&r, 2, &rest, None), REFUSED);
    }

    #[test]
    fn what_the_state_does_not_cover_has_no_answer() {
        let o = order(Side::Bid, 3, 1, Tif::Alo);
        assert_eq!(verdict_on(&rule(), 1, &o, None), Verdict::Abstain);
        let mut r = rule();
        r.track(U, Mode::Portfolio);
        assert_eq!(verdict(&r, &o), Verdict::Abstain);
        // It can borrow what it lacks, but what it has always pays.
        r.set_total(U, 0, 1_000_000_000);
        assert_eq!(verdict(&r, &o), Verdict::Pass);
        let mut r = rule();
        r.mark_evm(U);
        assert_eq!(verdict(&r, &o), Verdict::Abstain);
        let mut r = rule();
        r.mark_moved(U);
        assert_eq!(verdict(&r, &o), Verdict::Abstain);
        let mut r = rule();
        r.lose();
        assert_eq!(verdict(&r, &o), Verdict::Abstain);
        let mut untracked = SpotBalances::default();
        untracked.enable();
        untracked.set_market(0, PAIR);
        assert_eq!(verdict(&untracked, &o), Verdict::Abstain);
        let reduce_only = OrderReq {
            reduce_only: true,
            ..o
        };
        assert_eq!(verdict(&rule(), &reduce_only), Verdict::Abstain);
    }

    #[test]
    fn a_unified_account_with_perp_exposure_has_no_answer_on_collateral() {
        let mut r = rule();
        r.track(U, Mode::Unified);
        let buy = order(Side::Bid, 3, 1, Tif::Alo);
        assert_eq!(verdict(&r, &buy), REFUSED);
        r.mark_perp(U);
        assert_eq!(verdict(&r, &buy), Verdict::Abstain);
        r.set_total(U, 0, 1_000_000_000);
        assert_eq!(verdict(&r, &buy), Verdict::Pass);
        r.set_total(U, 0, 0);
        // Token 5 is no collateral.
        assert_eq!(verdict(&r, &order(Side::Ask, 3, 1, Tif::Alo)), REFUSED);
    }

    #[test]
    fn a_move_of_funds_that_native_refused_is_taken_back() {
        let mut r = rule();
        r.mark_moved(M);
        r.start_marks();
        r.mark_moved(U);
        r.mark_moved(M);
        r.undo_marks();
        assert!(!r.is_moved(U));
        assert!(r.is_moved(M), "marked before this block");
    }

    fn fill(sz: u64) -> Fill {
        Fill {
            asset: 10_000,
            taker: Oid(9),
            taker_user: crate::types::User([1; 20]),
            taker_side: Side::Bid,
            maker: Oid(1),
            maker_user: crate::types::User([2; 20]),
            px: Px(7),
            sz: Sz(sz),
            maker_asset: 10_000,
            maker_px: Px(7),
        }
    }

    #[test]
    fn a_fill_of_ours_moves_both_tokens_and_the_maker_s_hold_and_owes_the_fee() {
        let mut r = rule();
        r.set_total(U, 0, 100);
        r.set_total(M, 5, 1000);
        r.rested(0, M, Oid(1), Side::Ask, Px(7), Sz(10));
        r.begin();
        r.own_fill((Some(0), Some(0)), &fill(4), Some(U), Some(M));
        assert_eq!(
            r.cell(U, 0),
            Cell {
                total: 72,
                hold: 0,
                ..Cell::default()
            }
        );
        assert_eq!(
            r.cell(U, 5),
            Cell {
                total: 400,
                hold: 0,
                owed: 9,
                ..Cell::default()
            }
        );
        assert_eq!(
            r.cell(M, 5),
            Cell {
                total: 600,
                hold: 600,
                rebate: 1,
                ..Cell::default()
            }
        );
        assert_eq!(
            r.cell(M, 0),
            Cell {
                total: 28,
                hold: 0,
                owed: 1,
                rebate: 1,
            }
        );
        // The fee native took is not known: no answer for all of it.
        assert_eq!(
            verdict(&r, &order(Side::Ask, 9, 4, Tif::Gtc)),
            Verdict::Abstain
        );
        // The rest of the maker's order leaves: only what is left is released.
        r.unrested(Oid(1));
        assert_eq!(
            r.cell(M, 5),
            Cell {
                total: 600,
                hold: 0,
                rebate: 1,
                ..Cell::default()
            }
        );
        r.undo();
        assert_eq!(
            r.cell(U, 0),
            Cell {
                total: 100,
                hold: 0,
                ..Cell::default()
            }
        );
        assert_eq!(
            r.cell(M, 5),
            Cell {
                total: 1000,
                hold: 1000,
                ..Cell::default()
            }
        );
        assert_eq!(verdict(&r, &order(Side::Ask, 9, 1, Tif::Gtc)), REFUSED);
        r.unrested(Oid(1));
        assert_eq!(
            r.cell(M, 5).hold,
            0,
            "the order is held again after the undo"
        );
    }

    #[test]
    fn after_an_equal_block_native_s_fees_settle_what_our_fills_owe() {
        let mut r = rule();
        r.set_total(U, 0, 100);
        r.set_total(M, 5, 1000);
        r.rested(0, M, Oid(1), Side::Ask, Px(7), Sz(10));
        r.begin();
        r.own_fill((Some(0), Some(0)), &fill(4), Some(U), Some(M));
        r.native_fee(U, Some(0), Some((5, 3)));
        r.native_fee(M, Some(0), Some((0, 1)));
        r.fees_paid();
        assert_eq!(r.cell(U, 5).total, 397);
        assert_eq!(r.cell(M, 0).total, 27);
        assert_eq!(
            verdict(&r, &order(Side::Ask, 9, 3, Tif::Gtc)),
            Verdict::Pass
        );
        assert_eq!(verdict(&r, &order(Side::Ask, 9, 4, Tif::Gtc)), REFUSED);
        // A fee that cannot be read: the balance is not known.
        r.begin();
        r.own_fill((Some(0), Some(0)), &fill(1), Some(U), Some(M));
        r.native_fee(U, Some(0), None);
        r.fees_paid();
        assert_eq!(
            verdict(&r, &order(Side::Ask, 9, 1, Tif::Gtc)),
            Verdict::Abstain
        );
    }

    /// Within the block the fee is a bound: a buyer of 400 owes up to 9 of
    /// them, a maker who got 28 of the quote up to 1 and may get 1 back.
    #[test]
    fn a_fee_not_known_yet_leaves_only_what_it_may_be_open() {
        let mut r = rule();
        r.set_total(M, 5, 1000);
        r.set_total(U, 0, 100);
        r.rested(0, M, Oid(1), Side::Ask, Px(7), Sz(10));
        r.begin();
        r.own_fill((Some(0), Some(0)), &fill(4), Some(U), Some(M));
        let owes = |c: Cell| (c.total, c.owed, c.rebate);
        assert_eq!(owes(r.cell(U, 5)), (400, 9, 0));
        assert_eq!(owes(r.cell(U, 0)), (72, 0, 0));
        assert_eq!(owes(r.cell(M, 0)), (28, 1, 1));
        let sell = |n| order(Side::Ask, 9, n, Tif::Gtc);
        assert_eq!(verdict(&r, &sell(3)), Verdict::Pass);
        assert_eq!(verdict(&r, &sell(4)), Verdict::Abstain);
        assert_eq!(verdict(&r, &sell(5)), REFUSED);
        r.undo();
        assert_eq!(owes(r.cell(U, 5)), (0, 0, 0));
    }

    #[test]
    fn native_s_fill_moves_the_tokens_and_takes_its_fee() {
        let mut r = rule();
        r.set_total(U, 0, 100);
        r.native_fill(U, Some(0), Side::Bid, 28, 4, Some((5, 3)), false);
        assert_eq!(r.cell(U, 0).total, 72);
        assert_eq!(r.cell(U, 5).total, 397);
        assert_eq!(
            verdict(&r, &order(Side::Ask, 9, 3, Tif::Gtc)),
            Verdict::Pass
        );
        assert_eq!(verdict(&r, &order(Side::Ask, 9, 4, Tif::Gtc)), REFUSED);
        // A fee in a token of another market, or none: the balance is not known.
        r.native_fill(U, Some(0), Side::Bid, 1, 1, None, false);
        assert_eq!(
            verdict(&r, &order(Side::Ask, 9, 3, Tif::Gtc)),
            Verdict::Abstain
        );
    }

    #[test]
    fn after_a_fill_that_takes_more_than_there_is_only_the_least_is_known() {
        let mut r = rule();
        r.native_fill(U, Some(0), Side::Ask, 28, 4, Some((0, 0)), false);
        assert_eq!(r.cell(U, 5).total, 0);
        // It got 28 for what it sold.
        assert_eq!(
            verdict(&r, &order(Side::Bid, 1, 28, Tif::Gtc)),
            Verdict::Pass
        );
        assert_eq!(
            verdict(&r, &order(Side::Bid, 1, 29, Tif::Gtc)),
            Verdict::Abstain
        );
    }

    #[test]
    fn a_transfer_between_blocks_moves_the_balance() {
        let mut r = rule();
        r.set_total(U, 0, 100);
        r.moved_by(U, 0, 50);
        r.moved_by(U, 0, -30);
        let buy = |n| order(Side::Bid, 1, n, Tif::Gtc);
        assert_eq!(verdict(&r, &buy(120)), Verdict::Pass);
        assert_eq!(verdict(&r, &buy(121)), REFUSED);
        // It gave more than we knew of: there was a credit we did not see.
        r.moved_by(U, 0, -130);
        assert_eq!(verdict(&r, &buy(1)), Verdict::Abstain);
    }

    #[test]
    fn a_move_known_within_bounds_leaves_only_what_lies_between_open() {
        let mut r = rule();
        r.set_total(U, 0, 100);
        r.may_have_lost(U, 0, 10);
        let buy = |n| order(Side::Bid, 1, n, Tif::Gtc);
        assert_eq!(verdict(&r, &buy(90)), Verdict::Pass);
        assert_eq!(verdict(&r, &buy(91)), Verdict::Abstain);
        assert_eq!(verdict(&r, &buy(100)), Verdict::Abstain);
        assert_eq!(verdict(&r, &buy(101)), REFUSED);
        r.may_have_lost(U, 0, 1000);
        assert_eq!(verdict(&r, &buy(1)), Verdict::Abstain);
        assert_eq!(verdict(&r, &buy(101)), REFUSED);
        r.may_have_gained(U);
        assert_eq!(verdict(&r, &buy(101)), Verdict::Abstain);
    }

    #[test]
    fn a_hold_above_the_total_shows_an_unseen_credit() {
        let mut r = rule();
        r.set_total(U, 0, 100);
        r.rested(0, U, Oid(1), Side::Bid, Px(1), Sz(150));
        assert_eq!(
            verdict(&r, &order(Side::Bid, 1, 1, Tif::Gtc)),
            Verdict::Abstain
        );
    }

    #[test]
    fn a_resting_order_cut_by_native_holds_what_is_left() {
        let mut r = rule();
        r.set_total(U, 0, 1000);
        r.rested(0, U, Oid(1), Side::Bid, Px(7), Sz(100));
        r.resized(Oid(1), Sz(40));
        assert_eq!(r.cell(U, 0).hold, 280);
        r.unrested(Oid(1));
        assert_eq!(r.cell(U, 0).hold, 0);
    }

    #[test]
    fn a_perp_fill_is_perp_exposure_and_an_unknown_market_moves_funds() {
        let mut r = rule();
        r.track(U, Mode::Unified);
        r.native_fill(U, Some(7), Side::Bid, 7, 4, None, false);
        assert_eq!(
            verdict(&r, &order(Side::Bid, 3, 1, Tif::Alo)),
            Verdict::Abstain
        );
        let mut r = rule();
        r.own_fill((Some(1), Some(1)), &fill(1), Some(U), None);
        assert!(r.is_moved(U));
    }
}
