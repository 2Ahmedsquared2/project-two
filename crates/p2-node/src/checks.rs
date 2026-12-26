//! The driver's side of `hl_exec::checks`: the facts of native's state at the
//! snapshot, the actions that move funds unseen, and native's fills after a
//! correction.
//!
//! Native's block is read only after our answer to it: in
//! `Driver::settle` and `Driver::learn`, both part of the correction.
//! Before the answer, every action that may move funds marks its accounts as
//! moved, whether or not native then lets it through.

use std::collections::HashMap;

use hl_exec::account::UserId;
use hl_exec::checks::{load_orders, Market, Mode};
use hl_exec::{Asset, Side, User};
use serde::Deserialize;
use serde_json::Value;

use crate::engine::UserAction;
use crate::hl_exec_engine::AssetGrid;

/// What the three refusal rules need of native's state at one height.
/// A rule whose part is missing stays off.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ChecksSeed {
    /// The accounts the state was read for: one of them that is in no list
    /// below has no volume, no balance and the standard mode.
    pub users: Vec<String>,
    /// Too many open orders.
    #[serde(default)]
    pub open_orders: Option<OpenOrdersSeed>,
    /// Open interest at its cap.
    #[serde(default)]
    pub oi_cap: Option<OiCapSeed>,
    /// Spot balance.
    #[serde(default)]
    pub spot: Option<SpotSeed>,
}

/// See [`ChecksSeed::open_orders`].
#[derive(Clone, Debug, Default, Deserialize)]
pub struct OpenOrdersSeed {
    /// `(user, scaled volume in cents)`: `S.s` over every clearinghouse and spot.
    pub scaled_volume: Vec<(String, u64)>,
    /// `(user, trigger orders that wait)`.
    pub triggers: Vec<(String, u32)>,
}

/// See [`ChecksSeed::oi_cap`].
#[derive(Clone, Debug, Default, Deserialize)]
pub struct OiCapSeed {
    /// Coins at their cap.
    pub coins: Vec<String>,
}

/// See [`ChecksSeed::spot`].
#[derive(Clone, Debug, Default, Deserialize)]
pub struct SpotSeed {
    /// `(index, name, wei decimals)` of every token of `markets`.
    pub tokens: Vec<(u16, String, u32)>,
    /// Collateral tokens of the perp dexes.
    pub collateral: Vec<u16>,
    /// `(coin, base token, quote token, wei of the base in one lot, outcome
    /// market)`. One tick times one lot must be one wei of the quote token.
    pub markets: Vec<(String, u16, u16, u64, bool)>,
    /// `(user, token, total, hold)` in wei.
    pub balances: Vec<(String, u16, u64, u64)>,
    /// `(user, "u" or "p")`: unified accounts and portfolio margin.
    pub modes: Vec<(String, String)>,
    /// Users with a perp position or perp cash.
    pub perp_exposed: Vec<String>,
    /// `(user, token, wei)`: what portfolio-margin accounts have in the
    /// lending pool, below zero when they borrowed it. They pay from there:
    /// their spot balance of it is zero.
    #[serde(default)]
    pub supplied: Vec<(String, u16, i64)>,
}

/// The parts of one side of a fill in native's fills file that move balances.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillAmounts {
    /// The account.
    #[serde(skip)]
    pub user: String,
    /// Coin.
    pub coin: String,
    /// `B` or `A`.
    pub side: String,
    /// Price.
    pub px: String,
    /// Size.
    pub sz: String,
    /// Fee, in `fee_token`; negative for a rebate.
    #[serde(default)]
    pub fee: String,
    /// Name of the token the fee is taken in.
    #[serde(default)]
    pub fee_token: String,
    /// Present when the fill is a liquidation.
    #[serde(default)]
    pub liquidation: Option<Value>,
}

/// Actions that change no balance and no order (the node applies their
/// effect, or they have none on spot funds).
const HARMLESS: [&str; 28] = [
    "updateLeverage",
    "updateIsolatedMargin",
    "topUpIsolatedOnlyMargin",
    "approveBuilderFee",
    "setReferrer",
    "registerReferrer",
    "evmUserModify",
    "scheduleCancel",
    "SetGlobalAction",
    "perpDeploy",
    "setDisplayName",
    "approveAgent",
    "CValidatorAction",
    "CSignerAction",
    "ValidatorSignWithdrawalAction",
    "VoteEthFinalizedWithdrawalAction",
    "VoteEthDepositAction",
    "VoteEthFinalizedValidatorSetUpdateAction",
    "validatorL1Vote",
    "validatorL1Stream",
    "VoteGlobalAction",
    "validatorL1UpdateReferenceOracle",
    "validatorL1Status",
    "trailingStop",
    "voteL1Hash",
    "voteAbciDigest",
    // Its slices are orders, their fills are native's.
    "twapOrder",
    "twapCancel",
];

/// Whether an action moves no funds.
pub(crate) fn is_harmless(ty: &str) -> bool {
    HARMLESS.contains(&ty)
}

/// Native's own addresses: funds sent there leave for the `HyperEVM`.
const SYSTEM: u8 = 0x20;
/// Decimals a price is read with; native prints at most 8.
const PX_DECIMALS: u32 = 12;

/// What an action native let through does to spot balances. Read from the
/// state files at both ends of blocks 1232430001..=1232440000: with these, the
/// balances of the accounts that sent to and got from others, merged and
/// split come out as native's, to under 1,000 wei where a merge of a question
/// pays a cut price.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    /// Token and wei.
    Got(User, u16, i128),
    /// Token and wei.
    Gave(User, u16, i128),
    /// It may have lost up to so much: a fee, or a move that took the funds
    /// from the perp side or from here.
    MayHaveLost(User, u16, i128),
    /// Funds may reach it that no action shows.
    MayGain(User),
}

/// Actions the engine applies itself, or that do nothing.
const APPLIED: [&str; 8] = [
    "order",
    "modify",
    "batchModify",
    "cancel",
    "cancelByCloid",
    "noop",
    "voteAbciDigest",
    "voteL1Hash",
];

/// What the driver keeps for the rules.
#[derive(Debug, Default)]
pub(crate) struct Driver {
    on: bool,
    /// Index and wei decimals by token name.
    tokens: HashMap<String, (u16, u32)>,
    /// Of the corrected block, until its fills are given.
    effects: Vec<Effect>,
}

fn address(s: &str) -> Option<User> {
    let h = s.strip_prefix("0x")?;
    let mut b = [0u8; 20];
    if h.len() != 40 || !h.is_ascii() {
        return None;
    }
    for (i, out) in b.iter_mut().enumerate() {
        *out = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(User(b))
}

/// Every `0x` followed by 40 hex digits in `text`, left to right without
/// overlap.
fn addresses(text: &str) -> Vec<User> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 42 <= b.len() {
        let hex = b[i + 2..i + 42].iter().all(u8::is_ascii_hexdigit);
        if b[i] == b'0' && b[i + 1] == b'x' && hex {
            out.extend(text.get(i..i + 42).and_then(address));
            i += 42;
        } else {
            i += 1;
        }
    }
    out
}

/// Every address in an action's body.
fn named(body: &Value) -> Vec<User> {
    let to = body["destination"].as_str().and_then(destination);
    let mut all = addresses(&body.to_string());
    all.extend(to);
    all
}

/// Whether the action names `user`.
pub(crate) fn names(a: &UserAction<'_>, user: User) -> bool {
    !APPLIED.contains(&a.action_type) && named(a.action).contains(&user)
}

/// Every account whose funds the action may move.
pub(crate) fn who_may_move(a: &UserAction<'_>) -> Vec<User> {
    let (who, ty, body) = unwrapped(a);
    if APPLIED.contains(&a.action_type) || HARMLESS.contains(&ty) {
        return Vec::new();
    }
    let signer = a.user.and_then(address);
    let vault = a.vault_address.and_then(address);
    let some = [who, signer, vault].into_iter().flatten();
    let mut all: Vec<User> = some.chain(named(body)).collect();
    all.sort_unstable_by_key(|u| u.0);
    all.dedup();
    all
}

/// A decimal number as an integer of `dec` decimals, cut toward zero.
fn scaled(s: &str, dec: u32) -> Option<i128> {
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (w, f) = s.split_once('.').unwrap_or((s, ""));
    let digits = |t: &str| t.bytes().all(|c| c.is_ascii_digit());
    if w.is_empty() && f.is_empty() || !digits(w) || !digits(f) {
        return None;
    }
    let keep = f.len().min(usize::try_from(dec).ok()?);
    let mut v: i128 = 0;
    for c in w.bytes().chain(f.bytes().take(keep)) {
        v = v.checked_mul(10)?.checked_add(i128::from(c - b'0'))?;
    }
    let missing = dec.checked_sub(u32::try_from(keep).ok()?)?;
    v = v.checked_mul(10i128.checked_pow(missing)?)?;
    Some(if neg { -v } else { v })
}

/// [`scaled`] for a number that must be on its grid and not negative.
fn exact(s: &str, dec: u32) -> Option<u64> {
    let (_, f) = s.split_once('.').unwrap_or((s, ""));
    let on_grid = f.trim_end_matches('0').len() <= usize::try_from(dec).ok()?;
    scaled(s, dec)
        .filter(|_| on_grid)
        .and_then(|v| u64::try_from(v).ok())
}

/// Price times size in ticks times lots, cut to a whole one: the price of a
/// merge of a question need not be on the grid.
fn paid(px: &str, lots: u64, px_decimals: u32) -> Option<u128> {
    let px = u128::from(exact(px, PX_DECIMALS)?);
    let per_tick = 10u128.checked_pow(PX_DECIMALS.checked_sub(px_decimals)?)?;
    Some(px.checked_mul(u128::from(lots))? / per_tick)
}

/// The address funds go to; some senders leave out the `0x`.
pub(crate) fn destination(s: &str) -> Option<User> {
    if s.starts_with("0x") {
        return address(s);
    }
    address(&format!("0x{s}"))
}

/// Who an action acts for, its type and its body: a `multiSig` is the action
/// it carries, for the account it names.
fn unwrapped<'a>(a: &UserAction<'a>) -> (Option<User>, &'a str, &'a Value) {
    let own = a.vault_address.or(a.user).and_then(address);
    if a.action_type != "multiSig" {
        return (own, a.action_type, a.action);
    }
    let payload = &a.action["payload"];
    let inner = &payload["action"];
    let of = payload["multiSigUser"].as_str().and_then(address);
    (of, inner["type"].as_str().unwrap_or_default(), inner)
}

/// Whether the action sets an account's mode to the one it has: in blocks
/// 1232430001..=1232440000 431 of 454 accepted ones did.
fn keeps_mode(engine: &mut Exec, ty: &str, x: &Value, who: Option<User>) -> bool {
    if !matches!(ty, "userSetAbstraction" | "agentSetAbstraction") {
        return false;
    }
    let named = x["user"].as_str().and_then(address).or(who);
    let uid = named.and_then(|u| engine.accounts().lookup(&u));
    let has = uid.and_then(|u| engine.accounts().checks().spot.mode(u));
    let to = match x["abstraction"].as_str() {
        Some("i") => Mode::Standard,
        Some("u") => Mode::Unified,
        Some("p") => Mode::Portfolio,
        _ => return false,
    };
    has == Some(to)
}

/// The legs of an order or modify action that are trigger orders.
fn trigger_legs(body: &Value) -> u32 {
    let list = |k: &str| body.get(k).and_then(Value::as_array);
    let legs: Vec<&Value> = match (list("orders"), list("modifies")) {
        (Some(l), _) => l.iter().collect(),
        (None, Some(l)) => l.iter().map(|m| &m["order"]).collect(),
        (None, None) => body.get("order").into_iter().collect(),
    };
    let waits = legs.iter().filter(|o| o["t"].get("trigger").is_some());
    u32::try_from(waits.count()).unwrap_or(u32::MAX)
}

type Exec = hl_exec::Engine;

fn uid(engine: &mut Exec, s: &str) -> Result<UserId, String> {
    let user = address(s).ok_or("checks: an address does not parse")?;
    let id = engine.accounts_mut().user_id(user);
    id.map_err(|e| format!("checks: {e:?}"))
}

impl Driver {
    fn seed_open(
        engine: &mut Exec,
        grids: &[AssetGrid],
        books: &HashMap<Asset, u32>,
        users: &[String],
        o: &OpenOrdersSeed,
    ) -> Result<(), String> {
        let volume: HashMap<&str, u64> = o
            .scaled_volume
            .iter()
            .map(|(u, v)| (u.as_str(), *v))
            .collect();
        for u in users {
            let id = uid(engine, u)?;
            let cents = volume.get(u.as_str()).copied().unwrap_or(0);
            engine.accounts_mut().checks_mut().open.track(id, cents);
        }
        for (u, n) in &o.triggers {
            let id = uid(engine, u)?;
            engine.accounts_mut().checks_mut().open.add_triggers(id, *n);
        }
        let open = &mut engine.accounts_mut().checks_mut().open;
        for g in grids {
            // Ticks times lots are dollars at this many decimals.
            let cents = (g.px_decimals + g.sz_decimals).checked_sub(2);
            let per_cent = cents.and_then(|d| 10u128.checked_pow(d));
            if let (Some(p), Some(&b)) = (per_cent, books.get(&g.asset)) {
                open.set_per_cent(b, p);
            }
        }
        open.enable();
        Ok(())
    }

    fn seed_balances(engine: &mut Exec, users: &[String], s: &SpotSeed) -> Result<(), String> {
        let modes: HashMap<&str, &str> = s
            .modes
            .iter()
            .map(|(u, m)| (u.as_str(), m.as_str()))
            .collect();
        for u in users {
            let id = uid(engine, u)?;
            let mode = match modes.get(u.as_str()) {
                Some(&"u") => Mode::Unified,
                Some(&"p") => Mode::Portfolio,
                Some(m) => return Err(format!("checks: unknown mode {m}")),
                None => Mode::Standard,
            };
            engine.accounts_mut().checks_mut().spot.track(id, mode);
        }
        for u in &s.perp_exposed {
            let id = uid(engine, u)?;
            engine.accounts_mut().checks_mut().spot.mark_perp(id);
        }
        for (u, token, total, _) in &s.balances {
            let id = uid(engine, u)?;
            let spot = &mut engine.accounts_mut().checks_mut().spot;
            spot.set_total(id, *token, *total);
        }
        Ok(())
    }

    /// Loads `seed` into `engine` and turns on the rules it has facts for.
    /// Returns what was loaded, as text.
    ///
    /// # Errors
    /// An address that does not parse, a coin with no grid or no room for a
    /// user; then part of `seed` may have been taken.
    pub(crate) fn seed(
        engine: &mut Exec,
        grids: &[AssetGrid],
        seed: &ChecksSeed,
    ) -> Result<Self, String> {
        let books: HashMap<Asset, u32> = engine
            .books()
            .enumerate()
            .filter_map(|(i, b)| Some((b.asset(), u32::try_from(i).ok()?)))
            .collect();
        let book_of = |coin: &str| {
            let g = grids.iter().find(|g| g.coin == coin);
            let b = g.and_then(|g| books.get(&g.asset)).copied();
            b.ok_or_else(|| format!("checks: no book for {coin}"))
        };
        let mut driver = Self {
            on: true,
            tokens: HashMap::new(),
            effects: Vec::new(),
        };
        if let Some(o) = &seed.open_orders {
            Self::seed_open(engine, grids, &books, &seed.users, o)?;
        }
        if let Some(c) = &seed.oi_cap {
            for coin in &c.coins {
                let b = book_of(coin)?;
                engine.accounts_mut().checks_mut().cap.set(b, true);
            }
        }
        if let Some(s) = &seed.spot {
            driver.tokens = s
                .tokens
                .iter()
                .map(|(i, name, wei)| (name.clone(), (*i, *wei)))
                .collect();
            Self::seed_balances(engine, &seed.users, s)?;
            let spot = &mut engine.accounts_mut().checks_mut().spot;
            for g in grids
                .iter()
                .filter(|g| g.asset >= 10_000 && g.asset < 100_000 || g.asset >= 100_000_000)
            {
                if let Some(&b) = books.get(&g.asset) {
                    spot.set_market(b, Market::Unknown);
                }
            }
            for (coin, base, quote, base_wei, outcome) in &s.markets {
                let market = Market::Pair {
                    base: *base,
                    quote: *quote,
                    base_wei: *base_wei,
                    outcome: *outcome,
                };
                spot.set_market(book_of(coin)?, market);
            }
            s.collateral.iter().for_each(|&t| spot.set_collateral(t));
            spot.enable();
        }
        load_orders(engine);
        if let Some(s) = &seed.spot {
            // The hold native stored must be the one its resting orders give.
            for (u, token, _, hold) in &s.balances {
                let id = uid(engine, u)?;
                let spot = &mut engine.accounts_mut().checks_mut().spot;
                if spot.cell(id, *token).hold != i128::from(*hold) {
                    spot.mark_moved(id);
                }
            }
        }
        for (u, token, wei) in seed.spot.iter().flat_map(|s| &s.supplied) {
            let id = uid(engine, u)?;
            let checks = engine.accounts_mut().checks_mut();
            let before = checks.spot.cell(id, *token);
            checks.spot.moved_by(id, *token, i128::from(*wei));
            // A debt has collateral behind it that we do not know: counting the
            // debt alone left 43 blocks without the answer they had.
            if let (Some(m), true) = (engine.hook_mut().margin_mut(), *wei > 0) {
                let total = before.total.saturating_add(i128::from(*wei));
                m.set_spot(id.0, u32::from(*token), total, before.hold);
            }
        }
        engine.accounts_mut().checks_mut().open.mark_over();
        Ok(driver)
    }

    /// Before a block runs: what its actions may do that the engine does
    /// not follow. `went_through`: says of action `i` whether it did, once
    /// native's answers are known; before that every action may have.
    fn mark(engine: &mut Exec, actions: &[UserAction<'_>], went_through: impl Fn(usize) -> bool) {
        for a in actions {
            if APPLIED.contains(&a.action_type) {
                let own = a.vault_address.or(a.user).and_then(address);
                Self::count_triggers(engine, own, a.action);
                continue;
            }
            let (who, ty, body) = unwrapped(a);
            let signer = a.user.and_then(address);
            if ty == "evmRawTx" {
                for user in [who, signer].into_iter().flatten() {
                    if let Ok(id) = engine.accounts_mut().user_id(user) {
                        engine.accounts_mut().checks_mut().spot.mark_evm(id);
                    }
                }
                continue;
            }
            if a.action_type == "multiSig" {
                Self::count_triggers(engine, who, body);
            }
        }
        Self::mark_moves(engine, actions, went_through);
    }

    fn count_triggers(engine: &mut Exec, owner: Option<User>, body: &Value) {
        let n = trigger_legs(body);
        if let (Some(user), true) = (owner, n > 0) {
            if let Ok(id) = engine.accounts_mut().user_id(user) {
                engine.accounts_mut().checks_mut().open.add_triggers(id, n);
            }
        }
    }

    /// Before a block: marks every account whose funds an action of the
    /// block may move, and counts the trigger orders it may add.
    pub(crate) fn note(&self, engine: &mut Exec, actions: &[UserAction<'_>]) {
        if !self.on {
            return;
        }
        engine.accounts_mut().checks_mut().spot.start_marks();
        Self::mark(engine, actions, |_| true);
    }

    /// In a correction, before native's book is applied: of the marks of
    /// this block only those of actions native let through stay.
    /// Those whose effect is known leave no mark: the effect is applied with
    /// the block's fills.
    pub(crate) fn settle(
        &mut self,
        engine: &mut Exec,
        actions: &[UserAction<'_>],
        native: &[Value],
    ) {
        if !self.on {
            return;
        }
        engine.accounts_mut().checks_mut().spot.undo_marks();
        let mut effects = Vec::new();
        let known: Vec<bool> = actions
            .iter()
            .zip(native)
            .map(|(a, r)| {
                let ok = r["status"] == "ok";
                let e = if ok { self.effects_of(engine, a) } else { None };
                effects.extend(e.iter().flatten().copied());
                e.is_some()
            })
            .collect();
        self.effects = effects;
        let unknown = |i: usize| {
            let ok = native.get(i).is_none_or(|r| r["status"] == "ok");
            ok && known.get(i) != Some(&true)
        };
        Self::mark_moves(engine, actions, unknown);
    }

    /// What `a` did to spot balances, native having let it through; `None`
    /// when that is not established.
    fn effects_of(&self, engine: &mut Exec, a: &UserAction<'_>) -> Option<Vec<Effect>> {
        let (who, ty, x) = unwrapped(a);
        let who = who?;
        let dollars = |cents: i128| {
            let &(token, wei) = self.tokens.get("USDC")?;
            Some((token, 10i128.checked_pow(wei)?.checked_mul(cents)? / 100))
        };
        let (from, into) = match ty {
            "claimRewards" => return Some(vec![Effect::MayGain(who)]),
            // Its legs are fills of native's. The price of a question's may be
            // cut: 961 wei is the most seen at the end, over several actions.
            "userOutcome" => {
                let (usdc, _) = dollars(0)?;
                return Some(vec![Effect::MayHaveLost(who, usdc, 1_000)]);
            }
            // $0.0005 a request (Hyperliquid docs, rate limits), from the perp
            // side or from here.
            "reserveRequestWeight" => {
                let cents = x["weight"].as_u64()?.div_ceil(20);
                let (usdc, wei) = dollars(i128::from(cents))?;
                return Some(vec![Effect::MayHaveLost(who, usdc, wei)]);
            }
            "spotSend" => ("spot", "spot"),
            "sendAsset" | "agentSendAsset" => {
                (x["sourceDex"].as_str()?, x["destinationDex"].as_str()?)
            }
            _ => return None,
        };
        let source = match x.get("fromSubAccount").and_then(Value::as_str) {
            None | Some("") => who,
            Some(sub) => address(sub)?,
        };
        let to = destination(x["destination"].as_str()?)?;
        let name = x["token"].as_str()?.split(':').next()?;
        let amount = x["amount"].as_str()?;
        // A token of no market we answer for moves nothing we look at.
        let moved = match self.tokens.get(name) {
            Some(&(token, wei)) => Some((token, scaled(amount, wei).filter(|w| *w >= 0)?)),
            None => None,
        };
        let mut out = Vec::new();
        if let Some((token, wei)) = moved {
            out.push(match from {
                "spot" => Effect::Gave(source, token, wei),
                // A unified account pays it from here.
                _ => Effect::MayHaveLost(source, token, wei),
            });
        }
        if to.0[0] == SYSTEM && to.0[1..12].iter().all(|b| *b == 0) {
            // It has an account on the EVM side, from where funds come back
            // unseen. Gas is paid in HYPE: 0.001 for 40 sends, 0.1 is left out.
            out.push(Effect::MayGain(source));
            if let Some(&(hype, wei)) = self.tokens.get("HYPE") {
                let tenth = 10i128.checked_pow(wei.checked_sub(1)?)?;
                out.push(Effect::MayHaveLost(source, hype, tenth));
            }
            return Some(out);
        }
        let uid = engine.accounts_mut().user_id(to).ok()?;
        if !engine.accounts_mut().checks_mut().spot.is_tracked(uid) {
            // Perhaps a new account, which costs the sender a dollar.
            let (usdc, wei) = dollars(100)?;
            out.push(Effect::MayHaveLost(source, usdc, wei));
        }
        match (into, moved) {
            ("spot", Some((token, wei))) => out.push(Effect::Got(to, token, wei)),
            ("spot", None) => {}
            // A unified account gets it here.
            _ => out.push(Effect::MayGain(to)),
        }
        Some(out)
    }

    /// Index and decimals of the token `name`.
    pub(crate) fn token(&self, name: &str) -> Option<(u16, u32)> {
        self.tokens.get(name).copied()
    }

    /// Applies the block's credits (`true`) or its debits.
    fn apply(&self, engine: &mut Exec, credits: bool) {
        for e in &self.effects {
            let (Effect::Got(user, ..)
            | Effect::Gave(user, ..)
            | Effect::MayHaveLost(user, ..)
            | Effect::MayGain(user)) = *e;
            let Ok(uid) = engine.accounts_mut().user_id(user) else {
                continue;
            };
            let spot = &mut engine.accounts_mut().checks_mut().spot;
            match *e {
                Effect::Got(_, token, wei) if credits => spot.moved_by(uid, token, wei),
                Effect::MayGain(_) if credits => spot.may_have_gained(uid),
                Effect::Gave(_, token, wei) if !credits => spot.moved_by(uid, token, -wei),
                Effect::MayHaveLost(_, token, wei) if !credits => {
                    spot.may_have_lost(uid, token, wei);
                }
                _ => {}
            }
        }
    }

    /// After a block equal to native's, whose fills are the engine's own: what
    /// its actions moved. A block that was not equal gets
    /// [`Driver::settle`] and [`Driver::learn`].
    pub(crate) fn settle_equal(
        &mut self,
        engine: &mut Exec,
        actions: &[UserAction<'_>],
        native: &[Value],
    ) {
        self.settle(engine, actions, native);
        self.apply(engine, true);
        self.apply(engine, false);
        self.effects.clear();
    }

    /// [`Driver::mark`] without counting trigger orders.
    fn mark_moves(
        engine: &mut Exec,
        actions: &[UserAction<'_>],
        went_through: impl Fn(usize) -> bool,
    ) {
        for (i, a) in actions.iter().enumerate() {
            let (who, ty, body) = unwrapped(a);
            let applied = APPLIED.contains(&a.action_type);
            if applied || ty == "evmRawTx" || HARMLESS.contains(&ty) || !went_through(i) {
                continue;
            }
            if keeps_mode(engine, ty, body, who) {
                continue;
            }
            let signer = a.user.and_then(address);
            let vault = a.vault_address.and_then(address);
            let named = addresses(&body.to_string());
            let to = body["destination"].as_str().and_then(destination);
            for user in [who, signer, vault, to].into_iter().flatten().chain(named) {
                if let Ok(id) = engine.accounts_mut().user_id(user) {
                    engine.accounts_mut().checks_mut().spot.mark_moved(id);
                }
            }
        }
    }

    /// After a block that came out equal to native's: native's fees for the
    /// fills, which were ours too when `same_fills`.
    pub(crate) fn learn_fees(
        &self,
        engine: &mut Exec,
        grids: &[AssetGrid],
        fills: &[FillAmounts],
        same_fills: bool,
    ) {
        if !self.on || !same_fills {
            return;
        }
        for f in fills {
            let user = address(&f.user);
            let Some(Ok(uid)) = user.map(|u| engine.accounts_mut().user_id(u)) else {
                return;
            };
            let Some(g) = grids.iter().find(|g| g.coin == f.coin) else {
                return;
            };
            let fee = self
                .tokens
                .get(&f.fee_token)
                .and_then(|&(token, wei)| Some((token, scaled(&f.fee, wei)?)));
            let checks = engine.accounts_mut().checks_mut();
            checks.native_fee(uid, g.asset, fee);
        }
        engine.accounts_mut().checks_mut().spot.fees_paid();
    }

    /// Native's fills of the corrected block, every side of every fill.
    /// Credits go first and debits last, so that no total falls below zero
    /// only because we do not know where in the block they stood.
    pub(crate) fn learn(&mut self, engine: &mut Exec, grids: &[AssetGrid], fills: &[FillAmounts]) {
        if !self.on {
            return;
        }
        self.apply(engine, true);
        for f in fills {
            let Some(user) = address(&f.user) else {
                // Whose balance moved is not known: the fills stay owed.
                return;
            };
            let Ok(uid) = engine.accounts_mut().user_id(user) else {
                return;
            };
            let read = grids.iter().find(|g| g.coin == f.coin).and_then(|g| {
                let lots = exact(&f.sz, g.sz_decimals)?;
                Some((g.asset, paid(&f.px, lots, g.px_decimals)?, lots))
            });
            // A fill that cannot be read is one on an unknown market.
            let (asset, paid, lots) = read.unwrap_or((Asset::MAX, 0, 0));
            let side = if f.side == "B" { Side::Bid } else { Side::Ask };
            let fee = self
                .tokens
                .get(&f.fee_token)
                .and_then(|&(token, wei)| Some((token, scaled(&f.fee, wei)?)));
            let liquidation = f.liquidation.is_some();
            let checks = engine.accounts_mut().checks_mut();
            checks.native_fill(uid, asset, side, paid, lots, fee, liquidation);
        }
        self.apply(engine, false);
        self.effects.clear();
        engine.accounts_mut().checks_mut().fills_learned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decimal_is_cut_toward_zero_at_the_token_s_decimals() {
        assert_eq!(scaled("1.5", 2), Some(150));
        assert_eq!(scaled("0.00012345", 6), Some(123));
        assert_eq!(scaled("-0.00012345", 6), Some(-123));
        assert_eq!(scaled("7", 0), Some(7));
        assert_eq!(scaled("", 2), None);
        assert_eq!(scaled("1e5", 2), None);
        assert_eq!(exact("1.50", 1), Some(15));
        assert_eq!(exact("1.55", 1), None);
        assert_eq!(exact("-1", 1), None);
    }

    #[test]
    fn every_address_in_an_action_is_found() {
        let a = format!(
            "{{\"to\":\"0x{}\",\"x\":\"0x{}ff\"}}",
            "ab".repeat(20),
            "CD".repeat(20)
        );
        let found = addresses(&a);
        assert_eq!(found, [User([0xab; 20]), User([0xcd; 20])]);
        assert_eq!(addresses("0x1234").len(), 0);
    }

    #[test]
    fn trigger_legs_are_counted_in_every_kind_of_order_action() {
        let t = serde_json::json!({"trigger": {}});
        let l = serde_json::json!({"limit": {"tif": "Gtc"}});
        let orders = serde_json::json!({"orders": [{"t": t}, {"t": l}, {"t": t}]});
        assert_eq!(trigger_legs(&orders), 2);
        let batch = serde_json::json!({"modifies": [{"order": {"t": t}}]});
        assert_eq!(trigger_legs(&batch), 1);
        let one = serde_json::json!({"oid": 1, "order": {"t": t}});
        assert_eq!(trigger_legs(&one), 1);
        assert_eq!(trigger_legs(&serde_json::json!({"cancels": []})), 0);
    }
}
