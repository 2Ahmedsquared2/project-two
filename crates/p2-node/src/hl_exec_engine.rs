//! Adapter: lane 1's `hl-exec` behind the replay driver's [`Engine`] contract.
//!
//! Translates decoded block actions into `hl-exec`'s typed legs, and its
//! outcome back into native's response JSON and raw book diff schema.
//!
//! Modelled: `order` (limit Gtc/Alo/Ioc, not reduce-only, `grouping: "na"`),
//! `cancel`, `cancelByCloid`, `noop`. Everything else, and any action with
//! a leg the engine rejected or could not model, is [`ActionResult::Unsupported`]:
//! no rejection string is guessed, so such a block never counts as reproduced.
//!
//! Blocks run in native's in-block order: [`Engine::execute_block_bundled`]
//! gets the bundle lengths and the engine runs three passes per bundle (ALO
//! and modify, then cancel, then GTC/IOC). [`Engine::execute_block`] keeps the
//! order given.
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
    Asset, CancelReq, Capacity, Cloid, DiffKind as XDiff, EngineConfig, Oid, OrderRef, OrderReq,
    OrderStatus, Px, Side, Sz, Tif, User,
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
}

enum Plan {
    Order(User, Vec<OrderReq>),
    Cancel(User, Vec<CancelReq>, &'static str),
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

    fn plan(&self, a: &UserAction<'_>) -> Plan {
        let Some(user) = a.user.and_then(parse_user) else {
            return Plan::Unsupported;
        };
        if a.vault_address.is_some() {
            return Plan::Unsupported; // vault accounting is not modelled.
        }
        let v = a.action;
        match a.action_type {
            "noop" => Plan::Noop,
            "order" => {
                if v.get("grouping").and_then(Value::as_str) != Some("na") {
                    return Plan::Unsupported;
                }
                let Some(legs) = v.get("orders").and_then(Value::as_array) else {
                    return Plan::Unsupported;
                };
                let mut out = Vec::with_capacity(legs.len());
                for o in legs {
                    match self.leg(o) {
                        Some(l) => out.push(l),
                        None => return Plan::Unsupported,
                    }
                }
                Plan::Order(user, out)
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

    fn leg(&self, o: &Value) -> Option<OrderReq> {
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
            priority: 0,
            pre_reject: None,
            oid_hint: None,
        })
    }

    fn leg_json(&self, leg: Option<&OrderReq>, asset: Asset, s: OrderStatus) -> Option<Value> {
        let g = self.grid(asset)?;
        let cloid = leg.and_then(|l| l.cloid);
        let mut v = match s {
            OrderStatus::Placed {
                oid,
                filled,
                notional,
                rested,
            } => {
                if filled.0 == 0 {
                    (rested.0 > 0).then(|| json!({"resting": {"oid": oid.0}}))
                } else if rested.0 > 0 {
                    None // partial fill + rest: native's shape not yet confirmed.
                } else {
                    let avg = u64::try_from(notional / u128::from(filled.0)).ok()?;
                    Some(json!({"filled": {
                        "totalSz": fmt_fixed(filled.0, g.sz_decimals, true),
                        "avgPx": fmt_fixed(avg, g.px_decimals, true),
                        "oid": oid.0}}))
                }
            }
            OrderStatus::Cancelled => Some(json!("success")),
            OrderStatus::Rejected(_) | OrderStatus::Unsupported => None,
        }?;
        if let (Some(c), Some(inner)) =
            (cloid, v.as_object_mut().and_then(|m| m.values_mut().next()))
        {
            inner["cloid"] = json!(format!("0x{:032x}", c.0));
        }
        Some(v)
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
                _ => st.len(),
            };
            let res = match p {
                _ if r.expired => Some(json!({"status": "err", "response": "Action already expired"})),
                _ if r.unsupported => None,
                _ if st.len() != legs_n => None,
                Plan::Noop => Some(json!({"status": "ok", "response": {"type": "default"}})),
                Plan::Unsupported => None,
                Plan::Order(_, legs) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| self.leg_json(Some(l), l.asset, *s))
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": "order", "data": {"statuses": s}}})),
                Plan::Cancel(_, legs, ty) => legs
                    .iter()
                    .zip(st)
                    .map(|(l, s)| self.leg_json(None, l.asset, *s))
                    .collect::<Option<Vec<_>>>()
                    .map(|s| json!({"status": "ok", "response": {"type": ty, "data": {"statuses": s}}})),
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
        if self.inner.resync(&conv).is_err() {
            self.resync_errors += 1;
        }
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
