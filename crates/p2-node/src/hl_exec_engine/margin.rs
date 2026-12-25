//! The driver's side of the margin rule ([`hl_exec::margin`]): loading the
//! margin facts of native's state, the prices marks are made of, and what
//! native's block says happened to the accounts.
//!
//! Our own answers stay in the margin state while a block runs. After it,
//! [`HlExecEngine::learn_block`] puts native's in their place: its resting
//! orders, its fills with their fees, and the transfers and leverage changes
//! it accepted. Nothing of native's block is read before our answer to it.
//! An account whose balance moved in a way that is not modelled is not
//! followed any more, and its legs get no answer.

use std::collections::HashMap;

use hl_exec::account::UserId;
use hl_exec::hook::Rules;
use hl_exec::margin::{Change, Margin, MarkInput, Mode, Pos, Purse};
use hl_exec::votes::{VoteInput, VoteSeed, Votes};
use hl_exec::{Asset, Side};
use serde_json::Value;

use super::moves::Account;
use super::{lots_of, parse_fixed, parse_user, AssetGrid, HlExecEngine};
use crate::accounts::{MarginSeed, NativeFill, VotesSeed};
use crate::checks::destination;
use crate::engine::UserAction;
use crate::replay::ReplayBlock;

/// Decimals of a dollar amount in millionths.
pub(super) const MICRO: u32 = 6;
/// Decimals a mark candidate keeps below the price grid
/// ([`hl_exec::margin::MARK_SCALE`]).
const BELOW_GRID: u32 = 6;
const HOUR_MS: u64 = 3_600_000;
/// The USDC token.
const USDC: u32 = 0;

/// Actions that move spot balances only: nothing to a standard account.
const SPOT_ONLY: [&str; 7] = [
    "borrowLend",
    "spotSend",
    "claimRewards",
    "cDeposit",
    "cWithdraw",
    "subAccountSpotTransfer",
    "userOutcome",
];
/// Actions that move money in ways that are not modelled.
const NOT_MODELLED: [&str; 2] = ["vaultTransfer", "withdraw3"];
/// Transfers that are modelled, unless a multi-sig sends them.
const MODELLED: [&str; 6] = [
    "sendAsset",
    "agentSendAsset",
    "usdSend",
    "usdClassTransfer",
    "subAccountTransfer",
    "NetChildVaultPositionsAction",
];
/// Bridge and paid actions: the tested model ignored them (about 250 in
/// 7,000 blocks); until their effect is tested, whoever they name is not
/// followed any more.
const NAMED_LOSE: [&str; 9] = [
    "l1ValidatorVoteBridgeDeposit",
    "VoteEthDepositAction",
    "VoteEthFinalizedWithdrawalAction",
    "ValidatorSignWithdrawalAction",
    "sendToEvmWithData",
    "gossipPriorityBid",
    "reserveRequestWeight",
    "priorityBid",
    "topUpIsolatedOnlyMargin",
];
/// Orders: native's fills and book changes say what they do. And votes of
/// validators, which move nothing.
const NO_MONEY: [&str; 8] = [
    "voteL1Hash",
    "voteAbciDigest",
    "order",
    "cancel",
    "cancelByCloid",
    "modify",
    "batchModify",
    "noop",
];

/// What the driver keeps for the margin rule.
#[derive(Debug, Default)]
pub(super) struct Driver {
    /// Dex index by the name coins carry before the colon.
    dexes: HashMap<String, u32>,
    /// The last block was followed by [`HlExecEngine::learn_block`].
    learned: bool,
    /// A block ran.
    ran: bool,
    /// The hour of the last block's time.
    hour: Option<u64>,
    /// Who votes on prices, by address in small letters.
    voters: HashMap<String, usize>,
    /// What they vote on: coin, asset, price decimals.
    voted: Vec<(String, Asset, u32)>,
}

/// The dex of a perp asset index.
fn dex_of(asset: Asset) -> Option<u32> {
    match asset {
        0..=9_999 => Some(0),
        100_000..=99_999_999 => Some((asset - 100_000) / 10_000),
        _ => None,
    }
}

/// A plain decimal times `10^dec`; digits past that are dropped.
pub(super) fn scaled(s: &str, dec: u32) -> Option<i128> {
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let plain = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !plain(int) || !plain(frac) {
        return None;
    }
    let dec = usize::try_from(dec).ok()?;
    let zeros = std::iter::repeat(b'0');
    let mut v: i128 = 0;
    for b in int.bytes().chain(frac.bytes().chain(zeros).take(dec)) {
        v = v.checked_mul(10)?.checked_add(i128::from(b - b'0'))?;
    }
    Some(if neg { -v } else { v })
}

fn mode_of(s: &str) -> Option<Mode> {
    match s {
        "i" => Some(Mode::Standard),
        "u" => Some(Mode::Unified),
        "p" => Some(Mode::Portfolio),
        _ => None,
    }
}

pub(super) fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The value `name` has in a list of `[name, value]` pairs.
fn named<'a>(pairs: &'a Value, name: &str) -> Option<&'a str> {
    let hit = |p: &&Value| p.get(0).and_then(Value::as_str) == Some(name);
    let pair = pairs.as_array()?.iter().find(hit)?;
    pair.get(1)?.as_str()
}

/// The `[name, price]` pairs under `key`, by name.
fn prices<'a>(v: &'a Value, key: &str) -> HashMap<&'a str, &'a str> {
    let list = v.get(key).and_then(Value::as_array);
    let pair = |p: &'a Value| Some((p.get(0)?.as_str()?, p.get(1)?.as_str()?));
    list.into_iter().flatten().filter_map(pair).collect()
}

impl HlExecEngine {
    fn perp_by_coin(&self, coin: &str) -> Option<&AssetGrid> {
        self.grid_by_coin(coin).filter(|g| g.is_perp())
    }

    pub(super) fn uid(&self, addr: &str) -> Option<u32> {
        let user = destination(addr)?;
        self.inner.accounts().lookup(&user).map(|u| u.0)
    }

    /// Loads the margin facts of native's state at the snapshot's height;
    /// from here on perp legs are checked for margin. Call it after the
    /// snapshot's orders are in the books.
    ///
    /// # Errors
    /// An address that does not parse or a mode that is not known.
    pub(super) fn seed_margin(&mut self, seed: &MarginSeed) -> Result<(), String> {
        let mut m = Margin::new(seed.dexes.clone());
        let mut dexes = HashMap::new();
        for g in self.grids.iter().filter(|g| g.is_perp()) {
            let Some(dex) = dex_of(g.asset) else {
                continue;
            };
            m.add_asset(g.asset, dex);
            if let Some((name, _)) = g.coin.split_once(':') {
                dexes.insert(name.to_owned(), dex);
            }
        }
        for (coin, mark, last, lev, iso_only) in &seed.assets {
            if let Some(g) = self.perp_by_coin(coin) {
                m.set_asset(g.asset, *mark, *last, *lev, *iso_only);
            }
        }
        let mut ids = HashMap::new();
        for (user, mode) in &seed.users {
            let addr = parse_user(user).ok_or("a margin user's address does not parse")?;
            let mode = mode_of(mode).ok_or_else(|| format!("unknown account mode {mode}"))?;
            let uid = self.inner.accounts_mut().user_id(addr);
            let uid = uid.map_err(|_| "no room for a user")?.0;
            m.add_user(uid, mode);
            ids.insert(user.as_str(), uid);
        }
        for (user, dex, micro) in &seed.cash {
            if let Some(&uid) = ids.get(user.as_str()) {
                m.set_cash(uid, *dex, i128::from(*micro));
            }
        }
        for (user, token, total, hold) in &seed.spot {
            if let Some(&uid) = ids.get(user.as_str()) {
                m.set_spot(uid, *token, i128::from(*total), i128::from(*hold));
            }
        }
        for (user, coin, s, lev, iso, iu) in &seed.positions {
            let Some(&uid) = ids.get(user.as_str()) else {
                continue;
            };
            // A position on an asset we have no grid for: its value is unknown.
            let Some(g) = self.perp_by_coin(coin) else {
                m.unfollow(uid);
                continue;
            };
            let p = Pos {
                s: *s,
                lev: (*lev).max(1),
                iso: *iso,
                iu: i128::from(*iu),
            };
            m.set_position(uid, g.asset, p);
        }
        for (user, coin, bid_ntl, ask_ntl, bid_sz, ask_sz, reserved) in &seed.tracker {
            let Some(&uid) = ids.get(user.as_str()) else {
                continue;
            };
            let Some(g) = self.perp_by_coin(coin) else {
                m.unfollow(uid);
                continue;
            };
            let ntl = [i128::from(*bid_ntl), i128::from(*ask_ntl)];
            let sz = [i128::from(*bid_sz), i128::from(*ask_sz)];
            m.set_entry(uid, g.asset, ntl, sz, i128::from(*reserved));
        }
        let tracked: HashMap<u64, i64> = seed.tracked.iter().copied().collect();
        for book in self.inner.books() {
            let perp = dex_of(book.asset()).is_some();
            for side in [Side::Bid, Side::Ask] {
                for px in book.levels(side) {
                    for n in book.queue(side, px) {
                        let Some(uid) = self.inner.accounts().lookup(&n.user) else {
                            continue;
                        };
                        if !perp {
                            m.seed_spot_order(uid.0, book.asset(), n.oid.0);
                            continue;
                        }
                        let rests = i64::try_from(n.sz.0).unwrap_or(i64::MAX);
                        let lots = tracked.get(&n.oid.0).copied().unwrap_or(rests);
                        m.seed_order(uid.0, book.asset(), n.oid.0, side, px.0, i128::from(lots));
                    }
                }
            }
        }
        let mut driver = Driver {
            dexes,
            ..Driver::default()
        };
        if let Some(votes) = &seed.votes {
            m.set_votes(self.read_votes(votes, &mut driver)?);
        }
        *self.inner.hook_mut() = Rules::with_margin(m);
        self.margin = driver;
        Ok(())
    }

    fn read_votes(&self, seed: &VotesSeed, driver: &mut Driver) -> Result<Votes, String> {
        let mut votes = Votes::new(seed.last_ms);
        for (i, v) in seed.voters.iter().enumerate() {
            parse_user(v).ok_or("a voter's address does not parse")?;
            driver.voters.insert(v.to_ascii_lowercase(), i);
        }
        for a in &seed.assets {
            if a.votes.len() != seed.voters.len() {
                return Err(format!("votes on {}: not one for each voter", a.coin));
            }
            let Some(g) = self.perp_by_coin(&a.coin) else {
                continue;
            };
            let of = VoteSeed {
                sum: i128::from(a.sum) * 1_000,
                weight: i128::from(a.weight),
                taken: a.taken,
                votes: a.votes.clone(),
            };
            votes.seed(g.asset, of);
            driver.voted.push((a.coin.clone(), g.asset, g.px_decimals));
        }
        Ok(votes)
    }

    /// The prices of a `validatorL1UpdateReferenceOracle`. `None`: not a
    /// voter we know, or no votes were loaded.
    pub(super) fn price_votes(&self, a: &UserAction<'_>) -> Option<(usize, Vec<VoteInput>)> {
        let who = a.user?.to_ascii_lowercase();
        let voter = *self.margin.voters.get(&who)?;
        let (spot, perp) = (
            prices(a.action, "oraclePxs"),
            prices(a.action, "externalPerpPxs"),
        );
        let given = self.margin.voted.iter().map(|(coin, asset, dec)| {
            let px = |l: &HashMap<&str, &str>| {
                let v = scaled(l.get(coin.as_str())?, dec.checked_add(BELOW_GRID)?)?;
                u128::try_from(v).ok().filter(|v| *v > 0)
            };
            VoteInput {
                asset: *asset,
                spot: px(&spot),
                perp: px(&perp),
            }
        });
        Some((voter, given.collect()))
    }

    /// Before a block runs. A block that was not followed by
    /// [`HlExecEngine::learn_block`] left our own answers in the state, and a
    /// new hour settled funding: both end the answers they touch.
    pub(super) fn margin_begin(&mut self, ms: u64) {
        let hour = ms / HOUR_MS;
        let lost = self.margin.ran && !self.margin.learned;
        let funded = self.margin.hour.is_some_and(|h| h != hour);
        self.margin.hour = Some(hour);
        self.margin.ran = true;
        self.margin.learned = false;
        if let Some(m) = self.inner.hook_mut().margin_mut() {
            if lost {
                m.lose_track();
            }
            if funded {
                m.funding_settled();
            }
        }
    }

    fn mark_input<'a>(
        g: &AssetGrid,
        texts: impl Iterator<Item = &'a str>,
        main: bool,
    ) -> Option<MarkInput> {
        let mut cands = [0u128; 8];
        let mut n = 0u8;
        for t in texts {
            let v = scaled(t, g.px_decimals.checked_add(BELOW_GRID)?)?;
            *cands.get_mut(usize::from(n))? = u128::try_from(v).ok()?;
            n += 1;
        }
        Some(MarkInput {
            asset: g.asset,
            cands,
            n,
            main,
            spot: 0,
        })
    }

    /// The prices a `SetGlobalAction` gives for main-dex marks: the second
    /// of each pair in `pxs`, and the asset's `externalPerpPxs` if it has one.
    pub(super) fn global_marks(&self, v: &Value) -> Vec<MarkInput> {
        if self.inner.hook().margin().is_none() {
            return Vec::new();
        }
        let ext = v.get("externalPerpPxs");
        let perps = self.grids.iter().filter(|g| g.asset < 10_000);
        let one = |g: &AssetGrid| {
            let pair = v.get("pxs")?.get(usize::try_from(g.asset).ok()?)?;
            let first = pair.get(1)?.as_str()?;
            let more = ext.and_then(|e| named(e, &g.coin));
            let marks = Self::mark_input(g, std::iter::once(first).chain(more), true)?;
            let spot = pair.get(0).and_then(Value::as_str);
            let spot = spot.and_then(|s| scaled(s, g.px_decimals.checked_add(BELOW_GRID)?));
            let spot = spot.and_then(|v| u128::try_from(v).ok()).unwrap_or(0);
            Some(MarkInput { spot, ..marks })
        };
        perps.filter_map(one).collect()
    }

    /// The prices a `perpDeploy` `setOracle` gives for a builder dex's marks:
    /// for each coin in `oraclePxs` its value in every list of `markPxs`.
    /// `None`: the action sets no oracle.
    pub(super) fn oracle_marks(&self, v: &Value) -> Option<Vec<MarkInput>> {
        let set = v.get("setOracle")?;
        self.inner.hook().margin()?;
        let lists = set.get("markPxs").and_then(Value::as_array);
        let coins = set.get("oraclePxs").and_then(Value::as_array);
        let one = |pair: &Value| {
            let coin = pair.get(0)?.as_str()?;
            let g = self.perp_by_coin(coin)?;
            let given = lists.into_iter().flatten().filter_map(|l| named(l, coin));
            Self::mark_input(g, given, false)
        };
        Some(coins.into_iter().flatten().filter_map(one).collect())
    }

    /// What an action does to the accounts if native accepts it, for the
    /// legs after it in its block.
    pub(super) fn margin_changes(&self, a: &UserAction<'_>) -> Vec<Change> {
        let mut out = Vec::new();
        if self.inner.hook().margin().is_none() {
            return out;
        }
        let who = a.vault_address.or(a.user);
        let mine = |u| self.owns_what_it_moves(a.action, u);
        let mine = Self::owner(a).is_none_or(mine);
        if mine {
            self.action_ops(a.action_type, a.action, who, false, &mut out);
        }
        // Whether it goes through is not known, or not to the last digit.
        if !mine || super::moves::is_inexact(a) {
            out.extend(self.parties(a.action, who).into_iter().map(Change::Lose));
        }
        out
    }

    /// After a block and its correction, if it needed one (`corrected`):
    /// puts what native's block did in the place of our own answers.
    /// `fills`: native's, in order; without them nothing can be answered
    /// from here on.
    pub fn learn_block(&mut self, b: &ReplayBlock, fills: Option<&[NativeFill]>, corrected: bool) {
        if !corrected {
            self.learn_approvals(b);
            self.learn_rights(b, false);
            self.learn_triggers(b);
            self.checks
                .settle_equal(&mut self.inner, &b.user_actions(), b.native_responses());
        }
        if self.inner.hook().margin().is_none() {
            return;
        }
        self.margin.learned = true;
        // Then our own answers are still in the state.
        let unread = corrected && self.last_resync_error.is_some();
        if !corrected {
            self.inner.replay_hook();
        }
        let mut ops = Vec::new();
        for f in fills.unwrap_or(&[]) {
            self.fill_ops(f, &mut ops);
        }
        let acts = b.user_actions();
        // Now it is known which transfer to a new account was the first.
        self.rights.twice.clear();
        for (a, res) in acts.iter().zip(b.native_responses()) {
            if res.get("status").and_then(Value::as_str) == Some("ok") {
                let who = a.vault_address.or(a.user);
                self.action_ops(a.action_type, a.action, who, false, &mut ops);
                // From now on it is there: only the first transfer pays.
                if super::moves::handles(a.action_type) {
                    let to = text(a.action, "destination").and_then(destination);
                    self.rights.made.extend(to);
                }
            }
        }
        let Some(m) = self.inner.hook_mut().margin_mut() else {
            return;
        };
        if fills.is_none() || unread {
            m.lose_track();
        }
        for op in &ops {
            m.apply(op);
        }
        self.settle_spot();
    }

    /// Gives the margin state the spot balances that the block changed, from
    /// the state of the spot rule, which books them to the wei.
    fn settle_spot(&mut self) {
        let Some(m) = self.inner.hook().margin() else {
            return;
        };
        let spot = &self.inner.accounts().checks().spot;
        let mut tokens = m.collaterals().to_vec();
        tokens.sort_unstable();
        tokens.dedup();
        let balances = |uid: u32| -> Option<Vec<(u32, i128, i128)>> {
            let one = |&t: &u32| {
                let (total, held) = spot.exact(UserId(uid), u16::try_from(t).ok()?)?;
                Some((t, total, held))
            };
            tokens.iter().map(one).collect()
        };
        let open = m.open_spot().iter();
        let known: Vec<_> = open
            .map(|&u| (u, balances(u), spot.is_lost(UserId(u))))
            .collect();
        let Some(m) = self.inner.hook_mut().margin_mut() else {
            return;
        };
        for (uid, spot, lost) in known {
            match spot {
                Some(s) => m.settle_spot(uid, s),
                None if lost => {
                    m.unfollow(uid);
                    m.settle_spot(uid, Vec::new());
                }
                None => {}
            }
        }
    }

    /// Whether an accepted change of an account's mode is to the one it has.
    pub(super) fn keeps_mode(&self, x: &Value, me: Option<u32>) -> bool {
        let named = text(x, "user").map_or(me, |a| self.uid(a));
        let margin = self.inner.hook().margin();
        let has = named.and_then(|u| margin?.mode(u));
        has.is_some() && has == text(x, "abstraction").and_then(mode_of)
    }

    /// The margin state of every followed account in `users`, one line of
    /// JSON each, and a first line with every asset's mark: for comparing
    /// with native's state at the same height.
    #[must_use]
    pub fn margin_dump(&self, users: &[String]) -> Vec<String> {
        let Some(m) = self.inner.hook().margin() else {
            return Vec::new();
        };
        let coin = |a: Asset| self.grid(a).map_or("", |g| g.coin.as_str());
        let perps = self.grids.iter().filter(|g| g.is_perp());
        let marks: Vec<_> = perps.map(|g| (g.coin.as_str(), m.mark(g.asset))).collect();
        let mut out = vec![serde_json::json!({ "marks": marks }).to_string()];
        for user in users {
            let Some(v) = self.uid(user).and_then(|u| m.view(u)) else {
                continue;
            };
            let text = |n: i128| n.to_string();
            let cash: Vec<String> = v.cash.iter().map(|c| text(*c)).collect();
            let pos = v.positions.iter();
            let pos: Vec<_> = pos
                .map(|(a, p)| (coin(*a), p.s, p.lev, p.iso, text(p.iu)))
                .collect();
            let orders = v.orders.iter();
            let orders: Vec<_> = orders
                .map(|(a, (n, s, r))| (coin(*a), n.map(text), s.map(text), text(*r)))
                .collect();
            let line =
                serde_json::json!({"user": user, "cash": cash, "positions": pos, "orders": orders});
            out.push(line.to_string());
        }
        out
    }

    /// One side of one of native's fills. The fee is native's own.
    fn fill_ops(&self, f: &NativeFill, ops: &mut Vec<Change>) {
        let Some(g) = self.grid_by_coin(&f.coin) else {
            ops.extend(self.uid(&f.user).map(Change::Lose));
            return;
        };
        let uid = self.uid(&f.user);
        if !g.is_perp() {
            // A spot trade moves the balance a unified account margins with.
            ops.extend(uid.map(Change::LoseShared));
            return;
        }
        let read = parse_fixed(&f.px, g.px_decimals)
            .zip(lots_of(&f.sz, g))
            .zip(f.fee.as_deref().and_then(|t| scaled(t, MICRO)));
        let Some(((px, sz), fee)) = read else {
            ops.extend(uid.map(Change::Lose));
            return;
        };
        ops.push(Change::Traded(g.asset, px));
        if let Some(uid) = uid {
            ops.push(Change::Fill {
                uid,
                asset: g.asset,
                buy: f.side == "B",
                px,
                sz,
                fee,
            });
        }
        if let Some(l) = &f.liquidation {
            // What a liquidation does to the account is not modelled.
            let hit = text(l, "liquidatedUser").and_then(|u| self.uid(u));
            ops.extend(hit.or(uid).map(Change::Lose));
        }
    }

    /// Everyone an action names as a party.
    fn parties(&self, x: &Value, who: Option<&str>) -> Vec<u32> {
        let named = [
            "destination",
            "subAccountUser",
            "vaultAddress",
            "fromSubAccount",
        ];
        let named = named.iter().filter_map(|k| text(x, k));
        let kids = x.get("childVaultAddresses").and_then(Value::as_array);
        let kids = kids.into_iter().flatten().filter_map(Value::as_str);
        let all = who.into_iter().chain(named).chain(kids);
        all.filter_map(|a| self.uid(a)).collect()
    }

    /// Every account whose address is anywhere in `x`.
    fn mentioned(&self, x: &Value, out: &mut Vec<u32>) {
        match x {
            // `usdClassTransfer`: "<amount> subaccount:<address>".
            Value::String(s) => {
                out.extend(self.uid(s.rsplit_once(':').map_or(s.as_str(), |(_, a)| a)));
            }
            Value::Array(l) => l.iter().for_each(|v| self.mentioned(v, out)),
            Value::Object(o) => o.values().for_each(|v| self.mentioned(v, out)),
            _ => {}
        }
    }

    fn purse(&self, name: &str) -> Option<Purse> {
        let margin = self.inner.hook().margin()?;
        let dex = match name {
            "spot" => return Some(Purse::Spot(USDC)),
            "" => 0,
            _ => *self.margin.dexes.get(name)?,
        };
        (margin.collateral(dex) == Some(USDC)).then_some(Purse::Dex(dex))
    }

    /// The ops of a transfer whose effect is modelled; `None` when it does
    /// not read as one.
    pub(super) fn transfer(&self, ty: &str, x: &Value, who: u32) -> Option<Vec<Change>> {
        let amount = || scaled(x.get("amount")?.as_str()?, MICRO).filter(|a| *a >= 0);
        let to = |key: &str| text(x, key).and_then(|a| self.uid(a));
        let main = Purse::Dex(0);
        // A new account costs its sender a dollar, out of the same purse: to
        // the micro-dollar for the 11 that one account paid from its perp
        // funds in blocks 1232430001..=1232440000. From a shared balance it
        // was not measured, and an account that may be there costs nothing.
        let there = text(x, "destination").map_or(Account::There, |d| self.account(d));
        let send = |from: Option<(u32, Purse)>, dst, amt: i128| match from {
            Some((u, purse)) if there != Account::There => {
                let sure = there == Account::New && matches!(purse, Purse::Dex(_));
                let lost = (!sure).then_some(Change::Lose(u));
                let all = Change::Create(u, purse, amt);
                std::iter::once(all).chain(lost).collect()
            }
            _ => vec![Change::Send(from, dst, amt)],
        };
        Some(match ty {
            "sendAsset" | "agentSendAsset" => {
                let from = text(x, "fromSubAccount").map_or(Some(who), |a| self.uid(a));
                let dst = to("destination");
                let token = x.get("token")?.as_str()?.split(':').next()?;
                if token != "USDC" {
                    let both = from.into_iter().chain(dst);
                    return Some(both.map(Change::LoseShared).collect());
                }
                let src = self.purse(x.get("sourceDex")?.as_str()?)?;
                let into = self.purse(x.get("destinationDex")?.as_str()?)?;
                let amt = amount()?;
                let dst = dst.map(|u| (u, into));
                send(from.map(|u| (u, src)), dst, amt)
            }
            "usdSend" => {
                let dst = to("destination").map(|u| (u, main));
                send(Some((who, main)), dst, amount()?)
            }
            "usdClassTransfer" => {
                let (perp, spot) = (Some((who, main)), Some((who, Purse::Spot(USDC))));
                vec![if x.get("toPerp")?.as_bool()? {
                    Change::Send(spot, perp, amount()?)
                } else {
                    Change::Send(perp, spot, amount()?)
                }]
            }
            "subAccountTransfer" => {
                let amt = i128::from(x.get("usd")?.as_u64()?);
                let me = Some((who, main));
                let sub = to("subAccountUser").map(|u| (u, main));
                vec![if x.get("isDeposit")?.as_bool()? {
                    Change::Send(me, sub, amt)
                } else {
                    Change::Send(sub, me, amt)
                }]
            }
            "NetChildVaultPositionsAction" => {
                let kids = x.get("childVaultAddresses")?.as_array()?;
                let kids = kids.iter().filter_map(Value::as_str);
                let assets = x.get("assets")?.as_array()?.iter();
                let assets = assets.filter_map(|a| u32::try_from(a.as_u64()?).ok());
                vec![Change::Netting(
                    kids.filter_map(|k| self.uid(k)).collect(),
                    assets.collect(),
                )]
            }
            _ => return None,
        })
    }

    /// What an action native accepted does to the accounts. `multi`: a
    /// multi-sig sent it, for which no transfer is modelled.
    fn action_ops(
        &self,
        ty: &str,
        x: &Value,
        who: Option<&str>,
        multi: bool,
        ops: &mut Vec<Change>,
    ) {
        let me = who.and_then(|w| self.uid(w));
        let lose = |ops: &mut Vec<Change>| {
            let mut all = self.parties(x, who);
            self.mentioned(x, &mut all);
            ops.extend(all.into_iter().map(Change::Lose));
        };
        let perp = || {
            let a = u32::try_from(x.get("asset")?.as_u64()?).ok()?;
            self.grid(a).filter(|g| g.is_perp()).map(|g| g.asset)
        };
        match ty {
            "multiSig" if !multi => {
                let p = &x["payload"];
                let inner = &p["action"];
                let ty = inner.get("type").and_then(Value::as_str).unwrap_or("");
                self.action_ops(ty, inner, text(p, "multiSigUser"), true, ops);
            }
            "updateLeverage" => {
                let lev = x.get("leverage").and_then(Value::as_u64);
                let lev = lev.and_then(|l| u32::try_from(l).ok());
                let cross = x.get("isCross").and_then(Value::as_bool);
                match (me, perp(), lev, cross) {
                    (Some(uid), Some(asset), Some(lev), Some(cross)) => {
                        ops.push(Change::Leverage(uid, asset, lev, cross));
                    }
                    _ => ops.extend(me.map(Change::Lose)),
                }
            }
            "updateIsolatedMargin" => {
                let ntli = x.get("ntli").and_then(Value::as_i64);
                match (me, perp(), ntli) {
                    (Some(uid), Some(asset), Some(n)) => {
                        ops.push(Change::Isolated(uid, asset, i128::from(n)));
                    }
                    _ => ops.extend(me.map(Change::Lose)),
                }
            }
            "userSetAbstraction" | "agentSetAbstraction" if self.keeps_mode(x, me) => {}
            "userSetAbstraction" | "agentSetAbstraction" => ops.extend(me.map(Change::Lose)),
            _ if MODELLED.contains(&ty) && !multi => {
                match me.and_then(|u| self.transfer(ty, x, u)) {
                    Some(mut moves) => ops.append(&mut moves),
                    None => lose(ops),
                }
            }
            _ if SPOT_ONLY.contains(&ty) && !multi => {
                let named = ["destination", "subAccountUser"];
                let named = named.iter().filter_map(|k| text(x, k));
                let all = who.into_iter().chain(named);
                ops.extend(all.filter_map(|a| self.uid(a)).map(Change::LoseShared));
            }
            _ if NOT_MODELLED.contains(&ty)
                || SPOT_ONLY.contains(&ty)
                || MODELLED.contains(&ty) =>
            {
                lose(ops);
            }
            _ if NAMED_LOSE.contains(&ty) => {
                let mut all: Vec<u32> = me.into_iter().collect();
                self.mentioned(x, &mut all);
                ops.extend(all.into_iter().map(Change::Lose));
            }
            // Its sender got or gave spot funds, if anyone did.
            "evmRawTx" => ops.extend(me.map(Change::LoseShared)),
            _ if NO_MONEY.contains(&ty) || crate::checks::is_harmless(ty) => {}
            _ => lose(ops),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_scale_exactly_and_drop_what_is_below() {
        assert_eq!(scaled("1.5", 6), Some(1_500_000));
        assert_eq!(scaled("-0.0000019", 6), Some(-1));
        assert_eq!(scaled("12", 0), Some(12));
        assert_eq!(scaled(".5", 1), Some(5));
        assert_eq!(scaled("1e3", 6), None);
        assert_eq!(scaled("", 6), None);
        assert_eq!(scaled("-", 6), None);
    }

    #[test]
    fn perp_assets_name_their_dex() {
        assert_eq!(dex_of(3), Some(0));
        assert_eq!(dex_of(110_004), Some(1));
        assert_eq!(dex_of(230_000), Some(13));
        assert_eq!(dex_of(10_107), None);
        assert_eq!(dex_of(100_000_005), None);
    }
}
