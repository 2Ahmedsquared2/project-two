//! Adapter: lane 1's `hl-exec` behind the replay driver's [`Engine`] contract.
//!
//! Translates decoded block actions into `hl-exec`'s typed legs, and its
//! outcome back into native's response JSON and raw book diff schema.
//!
//! Modelled: `order` (limit Gtc/Alo/Ioc, not reduce-only, `grouping` `"na"`
//! or `{"p": N}`, no builder), `modify`, `batchModify`, `cancel`,
//! `cancelByCloid`, `noop`. Everything else, and any action with a leg the
//! engine rejected for a reason whose native text is not recorded, is
//! [`ActionResult::Unsupported`]: no rejection string is guessed, so such a
//! block never counts as reproduced. Texts and shapes come from recorded
//! blocks 1256340001.. (counts are in the tests and the PR).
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
//! Known gaps (each makes blocks Unsupported or divergent, never falsely
//! reproduced): no seed book (callers resync from native diffs), no signer
//! recovery (native's `user` is used), and translation allocates per block
//! (timing here is not a speed claim).
//!
//! Two more gaps after a resync, because `Engine::resync` gets only native's
//! raw book diffs, which carry neither fact:
//! - No cloids: an order that native's diffs add is not found by a later
//!   `cancelByCloid`, so that block is Unsupported.
//! - The oid counter is one past the largest oid that came to rest. Oids
//!   native spent on later legs that did not rest (IOC, rejects) are missing
//!   from it, so later oids can be too low and their blocks diverge.
//!
//! Closing them needs the block's order statuses or responses in the contract.

use hl_exec::{
    Asset, CancelReq, Capacity, Cloid, DiffKind as XDiff, EngineConfig, ModifyReq, Oid, OrderRef,
    OrderReq, OrderStatus, Px, RejectReason, Side, Sz, Tif, User,
};
use hl_node_convert::node::{BookDiff, DiffKind, NodeSide};
use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::engine::{ActionResult, BlockOutcome, Engine, UserAction};

/// Static price and size grid of one asset (from the public `meta`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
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
    /// A resync added orders without their cloids: a refused `cancelByCloid`
    /// may only mean "cloid unknown", so its text is not produced.
    cloids_lossy: bool,
}

enum Plan {
    Order(User, Vec<OrderReq>),
    Cancel(User, Vec<CancelReq>, &'static str),
    /// `modify` (`false`) or `batchModify` (`true`).
    Modify(User, Vec<ModifyReq>, bool),
    Noop,
    Unsupported,
}

impl HlExecEngine {
    /// An empty engine over `grids`.
    #[must_use]
    pub fn new(grids: &[AssetGrid]) -> Self {
        let assets: Vec<Asset> = grids.iter().map(|g| g.asset).collect();
        Self {
            inner: hl_exec::Engine::new(&assets, Capacity::default(), EngineConfig::default()),
            grids: grids.to_vec(),
            resync_errors: 0,
            cloids_lossy: false,
        }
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

    fn plan(&self, a: &UserAction<'_>) -> Plan {
        let Some(user) = Self::owner(a) else {
            return Plan::Unsupported;
        };
        let v = a.action;
        match a.action_type {
            "noop" => Plan::Noop,
            "order" => {
                // A builder fee is not modelled (only fees; not confirmed).
                if v.get("builder").is_some() {
                    return Plan::Unsupported;
                }
                let Some(priority) = priority_of(v.get("grouping")) else {
                    return Plan::Unsupported;
                };
                let Some(legs) = v.get("orders").and_then(Value::as_array) else {
                    return Plan::Unsupported;
                };
                let mut out = Vec::with_capacity(legs.len());
                for o in legs {
                    match self.leg(o, priority) {
                        Some(l) => out.push(l),
                        None => return Plan::Unsupported,
                    }
                }
                Plan::Order(user, out)
            }
            "modify" => match self.modify_leg(v) {
                Some(m) => Plan::Modify(user, vec![m], false),
                None => Plan::Unsupported,
            },
            "batchModify" => {
                let Some(ms) = v.get("modifies").and_then(Value::as_array) else {
                    return Plan::Unsupported;
                };
                let mut out = Vec::with_capacity(ms.len());
                for m in ms {
                    match self.modify_leg(m) {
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
                    let asset = c
                        .get(if by_cloid { "asset" } else { "a" })
                        .and_then(Value::as_u64);
                    let target = if by_cloid {
                        c.get("cloid")
                            .and_then(Value::as_str)
                            .and_then(parse_cloid)
                            .map(OrderRef::Cloid)
                    } else {
                        c.get("o")
                            .and_then(Value::as_u64)
                            .map(|o| OrderRef::Oid(Oid(o)))
                    };
                    match (asset.and_then(|x| u32::try_from(x).ok()), target) {
                        (Some(asset), Some(target)) if self.grid(asset).is_some() => {
                            out.push(CancelReq { asset, target });
                        }
                        _ => return Plan::Unsupported,
                    }
                }
                Plan::Cancel(user, out, "cancel")
            }
            _ => Plan::Unsupported,
        }
    }

    /// One leg; a success is `default` whatever it placed (2,068 of 2,087
    /// recorded), a refusal is an action-level error.
    fn single_modify_json(&self, legs: &[ModifyReq], st: &[OrderStatus]) -> Option<Value> {
        match (legs.first(), st.first()) {
            (Some(_), Some(OrderStatus::Placed { .. })) if legs.len() == 1 => {
                Some(json!({"status": "ok", "response": {"type": "default"}}))
            }
            (Some(l), Some(OrderStatus::Rejected(r)))
                if legs.len() == 1 && !self.cloid_target_lost(&l.target) =>
            {
                self.grid(l.order.asset)
                    .and_then(|g| modify_refusal(g, *r))
                    .map(|e| json!({"status": "err", "response": e}))
            }
            _ => None,
        }
    }

    /// After a resync the cloids of orders native's diffs added are unknown,
    /// so a refusal of a cloid target may only mean "cloid unknown".
    fn cloid_target_lost(&self, target: &OrderRef) -> bool {
        self.cloids_lossy && matches!(target, OrderRef::Cloid(_))
    }

    /// `{"oid": <number or cloid string>, "order": <leg>}`; a modify carries
    /// no grouping, so no priority fee.
    fn modify_leg(&self, m: &Value) -> Option<ModifyReq> {
        let target = match m.get("oid")? {
            Value::Number(n) => OrderRef::Oid(Oid(n.as_u64()?)),
            Value::String(c) => OrderRef::Cloid(parse_cloid(c)?),
            _ => return None,
        };
        Some(ModifyReq {
            target,
            order: self.leg(m.get("order")?, 0)?,
        })
    }

    fn leg(&self, o: &Value, priority: u64) -> Option<OrderReq> {
        let asset = u32::try_from(o.get("a")?.as_u64()?).ok()?;
        let g = self.grid(asset)?;
        if o.get("r")?.as_bool()? {
            return None;
        }
        let tif = match o.get("t")?.get("limit")?.get("tif")?.as_str()? {
            "Gtc" => Tif::Gtc,
            "Alo" => Tif::Alo,
            "Ioc" => Tif::Ioc,
            _ => return None,
        };
        let px = parse_fixed(o.get("p")?.as_str()?, g.px_decimals)?;
        let sz = parse_fixed(o.get("s")?.as_str()?, g.sz_decimals)?;
        if px == 0 || sz == 0 {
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
            reduce_only: false,
            tif,
            cloid,
            priority,
            pre_reject: None,
            oid_hint: None,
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
            (Ctx::Cancel, OrderStatus::Cancelled) => Some(json!("success")),
            (Ctx::Order, OrderStatus::Rejected(RejectReason::AloWouldCross { bid, ask })) => {
                let t = bbo_text(g, bid, ask)?;
                Some(
                    json!({"error": format!("Post only order would have immediately matched, bbo was {t}. asset={asset}")}),
                )
            }
            (Ctx::Order, OrderStatus::Rejected(RejectReason::IocNoMatch)) => Some(json!({"error":
                format!("Order could not immediately match against any resting orders. asset={asset}")})),
            (Ctx::Cancel, OrderStatus::Rejected(RejectReason::UnknownOrder)) => {
                Some(json!({"error":
                format!("Order was never placed, already canceled, or filled. asset={asset}")}))
            }
            (Ctx::BatchModify, OrderStatus::Rejected(r)) => {
                modify_refusal(g, r).map(|e| json!({"error": e}))
            }
            _ => None,
        }
    }

    fn diff_json(&self, d: &hl_exec::BookDiff) -> Option<BookDiff> {
        let g = self.grid(d.asset)?;
        let sz = |s: Sz| fmt_fixed(s.0, g.sz_decimals, false);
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
        self.resync_diffs(native_diffs);
    }

    fn resync_errors(&self) -> u64 {
        self.resync_errors
    }
}

impl HlExecEngine {
    /// `bundle_lens`: `None` runs the actions in the order given; `Some`
    /// runs native's three passes inside each bundle.
    fn run_block(
        &mut self,
        block_time_ns: u64,
        actions: &[UserAction<'_>],
        bundle_lens: Option<&[u32]>,
    ) -> BlockOutcome {
        let plans: Vec<Plan> = actions.iter().map(|a| self.plan(a)).collect();
        let typed: Vec<hl_exec::UserAction<'_>> = plans
            .iter()
            .map(|p| match p {
                Plan::Order(u, l) => hl_exec::UserAction::Order {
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
                Plan::Noop => hl_exec::UserAction::Noop,
                Plan::Unsupported => hl_exec::UserAction::Unsupported("unsupported"),
            })
            .collect();
        let expiry: Vec<Option<u64>> = actions.iter().map(|a| a.expires_after).collect();
        let ms = block_time_ns / 1_000_000;
        let out = match bundle_lens {
            None => self.inner.execute_block_with_expiry(ms, &typed, &expiry),
            Some(l) => self.inner.execute_block_bundled(ms, &typed, &expiry, l),
        }
        .clone();
        let mut results = Vec::with_capacity(actions.len());
        for (i, p) in plans.iter().enumerate() {
            let r = out.responses.get(i).copied().unwrap_or_default();
            let st = out.statuses_of(i);
            let legs_n = match p {
                Plan::Order(_, l) => l.len(),
                Plan::Cancel(_, l, _) => l.len(),
                Plan::Modify(_, l, _) => l.len(),
                _ => st.len(),
            };
            let res = match p {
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
                Plan::Noop => Some(json!({"status": "ok", "response": {"type": "default"}})),
                Plan::Unsupported => None,
                Plan::Order(_, legs) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| self.leg_json(Some(l), l.asset, *s, Ctx::Order))
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": "order", "data": {"statuses": s}}})),
                Plan::Cancel(_, legs, ty) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| {
                        if self.cloid_target_lost(&l.target) && matches!(s, OrderStatus::Rejected(_)) {
                            return None;
                        }
                        self.leg_json(None, l.asset, *s, Ctx::Cancel)
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": ty, "data": {"statuses": s}}})),
                Plan::Modify(_, legs, false) => self.single_modify_json(legs, st),
                Plan::Modify(_, legs, true) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| {
                        if self.cloid_target_lost(&l.target) && matches!(s, OrderStatus::Rejected(_)) {
                            return None;
                        }
                        self.leg_json(Some(&l.order), l.order.asset, *s, Ctx::BatchModify)
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": "order", "data": {"statuses": s}}})),
            };
            results.push(res.map_or(ActionResult::Unsupported, ActionResult::Response));
        }
        let book_diffs = out.diffs.iter().filter_map(|d| self.diff_json(d)).collect();
        BlockOutcome {
            results,
            book_diffs,
        }
    }

    fn resync_diffs(&mut self, native_diffs: &[BookDiff]) {
        let mut conv = Vec::with_capacity(native_diffs.len());
        for d in native_diffs {
            let Some(g) = self.grid_by_coin(&d.coin) else {
                self.resync_errors += 1;
                return;
            };
            let sz = |s: &str| parse_fixed(s, g.sz_decimals).map(Sz);
            let kind = match &d.raw_book_diff {
                DiffKind::New {
                    sz: s,
                    insert_before,
                } => sz(s).map(|s| XDiff::New {
                    sz: s,
                    insert_before: insert_before.map(Oid),
                }),
                DiffKind::Update { orig_sz, new_sz } => sz(orig_sz)
                    .zip(sz(new_sz))
                    .map(|(o, n)| XDiff::Update { orig: o, new: n }),
                DiffKind::Remove => Some(XDiff::Remove),
            };
            let (Some(kind), Some(px), Some(user), Some(side)) = (
                kind,
                parse_fixed(&d.px, g.px_decimals),
                parse_user(&d.user),
                d.side,
            ) else {
                self.resync_errors += 1;
                return;
            };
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
                cloid: None,
            });
        }
        if conv.iter().any(|d| matches!(d.kind, XDiff::New { .. })) {
            self.cloids_lossy = true;
        }
        if self.inner.resync(&conv).is_err() {
            self.resync_errors += 1;
        }
    }
}

/// Which action a leg belongs to: the same engine status prints differently.
#[derive(Clone, Copy)]
enum Ctx {
    Order,
    Cancel,
    BatchModify,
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
        RejectReason::AloWouldCross { bid, ask } => Some(format!(
            "Error placing new order during modify: Post only order would have immediately matched, bbo was {}.",
            bbo_text(g, bid, ask)?
        )),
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
    let dec = usize::try_from(dec).ok()?;
    let (w, f) = s.split_once('.').unwrap_or((s, ""));
    let f = f.trim_end_matches('0');
    if w.is_empty() && f.is_empty()
        || f.len() > dec
        || !w.bytes().chain(f.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut frac = f.to_owned();
    frac.extend(std::iter::repeat_n('0', dec - f.len()));
    format!("{}{frac}", if w.is_empty() { "0" } else { w })
        .parse()
        .ok()
}

/// Inverse of [`parse_fixed`], trailing zeros trimmed; `whole_dot0` prints a
/// whole number as `"100.0"` (native's price form).
fn fmt_fixed(v: u64, dec: u32, whole_dot0: bool) -> String {
    let p = 10u64.pow(dec);
    let (w, f) = (v / p, v % p);
    let f = format!("{f:0width$}", width = usize::try_from(dec).unwrap_or(0));
    let f = f.trim_end_matches('0');
    if !f.is_empty() {
        format!("{w}.{f}")
    } else if whole_dot0 {
        format!("{w}.0")
    } else {
        w.to_string()
    }
}

fn parse_user(s: &str) -> Option<User> {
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
