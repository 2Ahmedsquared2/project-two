//! What the trigger orders that wait do when they fire ([`hl_exec::Fire`]):
//! from the seed for those of the snapshot, and from native's blocks for
//! those sent since.

use hl_exec::{Fire, Oid, Px, Side, Sz};
use serde_json::Value;

use super::{
    lots_of, order_legs, parse_fixed, parse_user, placed_oid, priority_of, statuses, HlExecEngine,
    Placed,
};
use crate::accounts::{TriggerSeed, TriggersSeed};
use crate::replay::ReplayBlock;

/// Whether an order fires when the mark rises to its price: a stop that buys,
/// a take-profit that sells. `None`: neither kind.
fn fires_upwards(tpsl: &str, buy: bool) -> Option<bool> {
    match tpsl {
        "sl" => Some(buy),
        "tp" => Some(!buy),
        _ => None,
    }
}

fn fire_of(t: &TriggerSeed) -> Option<Fire> {
    Some(Fire {
        px: Px(t.px),
        up: fires_upwards(&t.tpsl, t.buy)?,
        side: if t.buy { Side::Bid } else { Side::Ask },
        limit: Px(t.limit),
        sz: t.sz.map(Sz),
        reduce_only: t.reduce_only,
        rests: t.rests,
        parent: t.parent.map(Oid),
        pair: t.pair.map(Oid),
    })
}

impl HlExecEngine {
    pub(super) fn seed_triggers(&mut self, seed: &TriggersSeed) -> Result<(), String> {
        self.seed_positions(&seed.positions)?;
        for user in &seed.users {
            let user = parse_user(user).ok_or("a trigger owner's address does not parse")?;
            self.inner.set_positions_known(user, true);
        }
        for t in &seed.orders {
            let fire = fire_of(t).ok_or_else(|| format!("trigger order {}: its kind", t.oid))?;
            if !self.inner.set_fire(Oid(t.oid), fire) {
                return Err(format!("trigger order {}: not in the snapshot", t.oid));
            }
        }
        self.triggers = true;
        Ok(())
    }

    /// After a block and its correction, if it needed one: what the trigger
    /// orders are and do that wait since this block. One we cannot read never
    /// fires.
    pub(super) fn learn_triggers(&mut self, b: &ReplayBlock) {
        if self.waits.is_empty() {
            return;
        }
        for (i, (a, native)) in b
            .user_actions()
            .iter()
            .zip(b.native_responses())
            .enumerate()
        {
            let signed = a.action.pointer("/payload/action");
            let action = signed
                .filter(|_| a.action_type == "multiSig")
                .unwrap_or(a.action);
            let legs = order_legs(action);
            let oid = |l: usize| self.waits.get(&(i, l)).copied().map(Oid);
            // What rests when one fires. A correction has noted it already.
            let prio = match action["type"].as_str() {
                Some("order") => priority_of(action.get("grouping")),
                _ => Some(0),
            };
            for (l, leg) in legs.iter().enumerate() {
                if let Some(oid) = oid(l) {
                    let of = Placed::of(leg, prio);
                    self.unheld.known.entry(oid.0).or_insert(of);
                }
            }
            if !self.triggers {
                continue;
            }
            let grouped = matches!(
                action.get("grouping").and_then(Value::as_str),
                Some("normalTpsl" | "positionTpsl")
            );
            let of_pair: Vec<usize> = (0..legs.len()).filter(|&l| oid(l).is_some()).collect();
            let mut found = Vec::new();
            for &l in &of_pair {
                let pair = match of_pair[..] {
                    [x, y] if grouped => oid(if l == x { y } else { x }),
                    _ => None,
                };
                let waits_for_fill = statuses(native)
                    .nth(l)
                    .is_some_and(|s| s == "waitingForFill");
                let parent = statuses(native).next().and_then(placed_oid).map(Oid);
                let parent = parent.filter(|_| waits_for_fill);
                let fire = self.fire_of_leg(legs[l]);
                let fire = fire.map(|f| Fire { parent, pair, ..f });
                found.extend(oid(l).zip(fire));
            }
            for (oid, fire) in found {
                self.inner.set_fire(oid, fire);
            }
        }
    }

    fn fire_of_leg(&self, leg: &Value) -> Option<Fire> {
        let g = self.grid(u32::try_from(leg["a"].as_u64()?).ok()?)?;
        let t = leg.pointer("/t/trigger")?;
        let px = |v: &Value| parse_fixed(v.as_str()?, g.px_decimals).map(Px);
        let buy = leg["b"].as_bool()?;
        let sz = lots_of(leg["s"].as_str()?, g)?;
        Some(Fire {
            px: px(&t["triggerPx"])?,
            up: fires_upwards(t["tpsl"].as_str()?, buy)?,
            side: if buy { Side::Bid } else { Side::Ask },
            limit: px(&leg["p"])?,
            // Size 0 stands for the whole position.
            sz: Some(Sz(sz)).filter(|s| s.0 > 0),
            reduce_only: leg["r"].as_bool()?,
            rests: !t["isMarket"].as_bool()?,
            parent: None,
            pair: None,
        })
    }
}
