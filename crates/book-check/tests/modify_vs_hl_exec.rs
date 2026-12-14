//! The same modify through the reference replay (`Replayer` on `hl-book-ref`)
//! and the execution engine (`hl-exec`) gives the same book and the same next
//! oid, refused or not. Every combination of a small grid is run: both sides,
//! prices that rest, cross or break the tick rule, sizes that are valid, zero
//! or break the lot rule, and every time in force.
#![allow(clippy::unwrap_used)]

use book_check::replay::{ReplayConfig, Replayer};
use hl_dataset::{AssetMeta, Block, RawJson, Tx};
use hl_exec::{
    Asset, Capacity, Cloid, Engine, EngineConfig, ModifyReq, Oid, OrderRef, OrderReq, Px,
    RejectReason, Side, Sz, Tif, User, UserAction,
};

const ME: &str = "0xa";
const OTHER: &str = "0xb";
const CLOID: &str = "0x01";

/// One order as both engines get it.
#[derive(Clone, Copy, Debug)]
struct Leg {
    buy: bool,
    px: &'static str,
    sz: &'static str,
    tif: &'static str,
    cloid: bool,
}

impl Leg {
    fn json(self) -> String {
        let Self {
            buy, px, sz, tif, ..
        } = self;
        let c = if self.cloid {
            format!(r#","c":"{CLOID}""#)
        } else {
            String::new()
        };
        format!(
            r#"{{"a":0,"b":{buy},"p":"{px}","s":"{sz}","r":false,"t":{{"limit":{{"tif":"{tif}"}}}}{c}}}"#
        )
    }

    /// Ticks and lots as a driver converts them: a string that does not
    /// convert is a `pre_reject`.
    fn req(self, meta: &AssetMeta) -> OrderReq {
        let (px, sz) = (meta.order_px_ticks(self.px), meta.sz_lots(self.sz));
        let pre_reject = if px.is_err() {
            Some(RejectReason::TickSize)
        } else if sz.is_err() {
            Some(RejectReason::LotSize)
        } else {
            None
        };
        OrderReq {
            asset: 0,
            side: if self.buy { Side::Bid } else { Side::Ask },
            px: Px(px.unwrap_or(0)),
            sz: Sz(sz.unwrap_or(0)),
            reduce_only: false,
            tif: match self.tif {
                "Alo" => Tif::Alo,
                "Gtc" => Tif::Gtc,
                _ => Tif::Ioc,
            },
            cloid: self.cloid.then_some(Cloid(1)),
            priority: 0,
            pre_reject,
            oid_hint: None,
        }
    }
}

fn user(name: &str) -> User {
    User([if name == ME { 1 } else { 2 }; 20])
}

struct Pair {
    meta: AssetMeta,
    replay: Replayer,
    engine: Engine,
}

impl Pair {
    fn new() -> Self {
        let meta = AssetMeta::new(0, "GOLD", 5, false).unwrap();
        let assets: [Asset; 1] = [0];
        let cap = Capacity {
            orders: 64,
            levels_per_side: 16,
            actions_per_block: 4,
            events_per_block: 64,
        };
        Self {
            replay: Replayer::new(std::slice::from_ref(&meta), ReplayConfig::default()),
            engine: Engine::from_l4_snapshot(
                &assets,
                [],
                Some(Oid(1)),
                cap,
                EngineConfig::default(),
            )
            .unwrap(),
            meta,
        }
    }

    fn replay_tx(&mut self, name: &str, action: String) {
        self.replay.apply_block(&Block {
            height: 1,
            time_ms: None,
            hash: None,
            proposer: None,
            txs: vec![Tx {
                time_ms: None,
                user: name.to_owned(),
                hash: "0x".to_owned(),
                error: None,
                action: RawJson::from_string(action).unwrap(),
            }],
            ops: vec![],
        });
    }

    fn order(&mut self, name: &str, leg: Leg) {
        let j = leg.json();
        self.replay_tx(
            name,
            format!(r#"{{"type":"order","orders":[{j}],"grouping":"na"}}"#),
        );
        let orders = [leg.req(&self.meta)];
        self.engine.execute_block(
            0,
            &[UserAction::Order {
                user: user(name),
                orders: &orders,
            }],
        );
    }

    /// Modify the order that carries [`CLOID`].
    fn modify(&mut self, leg: Leg) {
        let j = leg.json();
        self.replay_tx(
            ME,
            format!(r#"{{"type":"modify","oid":"{CLOID}","order":{j}}}"#),
        );
        let modifies = [ModifyReq {
            target: OrderRef::Cloid(Cloid(1)),
            order: leg.req(&self.meta),
        }];
        self.engine.execute_block(
            0,
            &[UserAction::Modify {
                user: user(ME),
                modifies: &modifies,
            }],
        );
    }

    fn assert_same_book(&self, what: &str) {
        type Levels = Vec<(u64, Vec<(u64, u64)>)>;
        let theirs = self.replay.book(0).unwrap().snapshot();
        let levels = |v: &[hl_book_ref::Level]| -> Levels {
            v.iter()
                .map(|l| (l.px.0, l.orders.iter().map(|(o, s)| (o.0, s.0)).collect()))
                .collect()
        };
        let b = self.engine.book(0).unwrap();
        let ours = |s: Side| -> Levels {
            b.levels(s)
                .map(|px| (px.0, b.queue(s, px).map(|n| (n.oid.0, n.sz.0)).collect()))
                .collect()
        };
        assert_eq!(ours(Side::Bid), levels(&theirs.bids), "bids, {what}");
        assert_eq!(ours(Side::Ask), levels(&theirs.asks), "asks, {what}");
    }
}

#[test]
fn the_same_modify_gives_the_same_book_in_both_engines() {
    let base = Leg {
        buy: true,
        px: "99",
        sz: "1",
        tif: "Gtc",
        cloid: false,
    };
    for buy in [true, false] {
        // "99.12345" has too many decimals and significant figures; "0" is
        // price zero, which the engine refuses statically.
        for px in ["98", "99", "100", "101", "99.12345", "0"] {
            // "0.000001" is below one lot (1e-5).
            for sz in ["1", "2", "0", "0.000001"] {
                for tif in ["Alo", "Gtc", "Ioc"] {
                    let new = Leg {
                        buy,
                        px,
                        sz,
                        tif,
                        cloid: true,
                    };
                    let what = format!("modify into {new:?}");
                    let mut p = Pair::new();
                    // The order to modify is first in its queue, so losing
                    // its place shows too.
                    p.order(
                        ME,
                        Leg {
                            cloid: true,
                            ..base
                        },
                    );
                    p.order(OTHER, base);
                    p.order(
                        OTHER,
                        Leg {
                            buy: false,
                            px: "101",
                            ..base
                        },
                    );
                    p.assert_same_book("before");
                    p.modify(new);
                    p.assert_same_book(&what);
                    // The next order shows that both counters agree.
                    p.order(OTHER, Leg { px: "90", ..base });
                    p.assert_same_book(&format!("after the next order, {what}"));
                }
            }
        }
    }
}
