//! What a refused modify does to the old order, one test per native refusal
//! the engine can express.
//!
//! Native checks the new order on its own first; a failure there changes
//! nothing. Past that it cancels the old order and then places the new one, so
//! a failure to place leaves the old order cancelled. Source: mainnet blocks
//! 1256340000..=1256359999, 1,196,164 modify legs of which 532,496 were
//! refused; "kept" / "gone" count the old orders seen alive / dead afterwards.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    Asset, BlockOutcome, CancelReq, Capacity, Cloid, DiffKind, Engine, EngineConfig, ModifyReq,
    Oid, OrderRef, OrderReq, OrderStatus, Px, RejectReason, RestingOrder, Side, Sz, Tif, User,
    UserAction,
};
use proptest::prelude::*;

const A: Asset = 0;
/// The order every test modifies: a bid of 5 at 99, first in its queue.
const OLD: Oid = Oid(1);
const OLD_CLOID: Cloid = Cloid(77);
const NEXT: Oid = Oid(10);
const ME: User = User([1; 20]);
const OTHER: User = User([2; 20]);

fn resting(oid: u64, user: User, side: Side, px: u64, cloid: Option<Cloid>) -> RestingOrder {
    RestingOrder {
        asset: A,
        user,
        oid: Oid(oid),
        side,
        px: Px(px),
        sz: Sz(5),
        cloid,
        t_ms: 0,
        prio: None,
        reduce_only: false,
    }
}

/// Bids at 99: [`OLD`], then another user's. Ask at 101: another user's.
fn engine() -> Engine {
    let cap = Capacity {
        orders: 64,
        levels_per_side: 16,
        actions_per_block: 16,
        events_per_block: 64,
    };
    Engine::from_l4_snapshot(
        &[A],
        [
            resting(OLD.0, ME, Side::Bid, 99, Some(OLD_CLOID)),
            resting(2, OTHER, Side::Bid, 99, None),
            resting(3, OTHER, Side::Ask, 101, None),
        ],
        Some(NEXT),
        cap,
        EngineConfig::default(),
    )
    .unwrap()
}

/// A valid replacement: a post-only bid of 5 at 98.
fn good() -> OrderReq {
    OrderReq {
        asset: A,
        side: Side::Bid,
        px: Px(98),
        sz: Sz(5),
        reduce_only: false,
        tif: Tif::Alo,
        cloid: Some(OLD_CLOID),
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

fn modify(e: &mut Engine, target: OrderRef, order: OrderReq) -> &BlockOutcome {
    let m = [ModifyReq { target, order }];
    e.execute_block(
        0,
        &[UserAction::Modify {
            user: ME,
            modifies: &m,
        }],
    )
}

/// Every resting order as (side, price, oid, size), in queue order.
fn book(e: &Engine) -> Vec<(Side, u64, u64, u64)> {
    let b = e.book(A).unwrap();
    [Side::Bid, Side::Ask]
        .into_iter()
        .flat_map(|s| {
            b.levels(s)
                .flat_map(move |px| b.queue(s, px).map(move |n| (s, px.0, n.oid.0, n.sz.0)))
        })
        .collect()
}

/// The old order is untouched: book and queue place, diffs, oid counter, and
/// it can still be reached by its cloid.
fn assert_kept(order: OrderReq, why: RejectReason) {
    for target in [OrderRef::Oid(OLD), OrderRef::Cloid(OLD_CLOID)] {
        let mut e = engine();
        let before = book(&e);
        let out = modify(&mut e, target, order);
        assert_eq!(out.statuses_of(0), &[OrderStatus::Rejected(why)]);
        assert_eq!(out.diffs, [], "{why:?}");
        assert!(!out.has_unsupported);
        assert_eq!(book(&e), before, "{why:?}");
        assert_eq!(e.next_oid(), NEXT, "{why:?}");
        assert!(e.check_invariants());
        let c = [CancelReq {
            asset: A,
            target: OrderRef::Cloid(OLD_CLOID),
        }];
        let out = e.execute_block(
            0,
            &[UserAction::Cancel {
                user: ME,
                cancels: &c,
            }],
        );
        assert_eq!(out.statuses_of(0), &[OrderStatus::Cancelled], "{why:?}");
        assert_eq!(out.diffs[0].oid, OLD);
    }
}

/// The old order is cancelled, nothing is placed, and one oid is spent.
fn assert_cancelled(order: OrderReq, want: OrderStatus) {
    let mut e = engine();
    if order.reduce_only {
        e.set_reduce_only(OLD);
    }
    let out = modify(&mut e, OrderRef::Oid(OLD), order);
    assert_eq!(out.statuses_of(0), &[want]);
    assert_eq!(out.diffs.len(), 1);
    assert_eq!(
        (out.diffs[0].oid, out.diffs[0].kind),
        (OLD, DiffKind::Remove)
    );
    assert_eq!(
        book(&e),
        [(Side::Bid, 99, 2, 5), (Side::Ask, 101, 3, 5)],
        "{want:?}"
    );
    assert_eq!(e.next_oid(), Oid(NEXT.0 + 1));
    assert!(e.check_invariants());
}

/// "Order has zero size": old order stays. Proven: two old orders filled in
/// full at their old price after the refusal, 0 gone.
#[test]
fn zero_size_keeps_the_old_order() {
    let order = OrderReq {
        sz: Sz(0),
        ..good()
    };
    assert_kept(order, RejectReason::ZeroSize);
}

/// "Bad tick or lot size" (and a price of 0, which the driver or the engine
/// finds): old order stays. Likely: no case in the blocks, but it is the same
/// kind of check as zero size.
#[test]
fn a_bad_price_or_size_keeps_the_old_order() {
    for why in [
        RejectReason::TickSize,
        RejectReason::LotSize,
        RejectReason::InvalidPrice,
    ] {
        let order = OrderReq {
            pre_reject: Some(why),
            ..good()
        };
        assert_kept(order, why);
    }
    let order = OrderReq {
        px: Px(0),
        ..good()
    };
    assert_kept(order, RejectReason::ZeroPrice);
}

/// "Action already expired": old order stays. Proven (2 kept, 0 gone).
#[test]
fn an_expired_modify_keeps_the_old_order() {
    let mut e = engine();
    let before = book(&e);
    let m = [ModifyReq {
        target: OrderRef::Oid(OLD),
        order: good(),
    }];
    let acts = [UserAction::Modify {
        user: ME,
        modifies: &m,
    }];
    let out = e.execute_block_with_expiry(1000, &acts, &[Some(999)]);
    assert!(out.responses[0].expired);
    assert_eq!(out.diffs, []);
    assert_eq!(book(&e), before);
    assert_eq!(e.next_oid(), NEXT);
}

/// "Cannot modify canceled or filled order": the new order is not placed.
/// Proven for a modify without `always_place`, which the engine lacks.
#[test]
fn an_unknown_old_order_places_nothing() {
    let mut e = engine();
    let before = book(&e);
    let out = modify(&mut e, OrderRef::Oid(Oid(9)), good());
    assert_eq!(
        out.statuses_of(0),
        &[OrderStatus::Rejected(RejectReason::ModifyUnknownOrder)]
    );
    assert_eq!(out.diffs, []);
    assert_eq!(book(&e), before);
    assert_eq!(e.next_oid(), NEXT);
}

/// "Post only order would have immediately matched": old order cancelled.
/// Proven (0 kept, 258 gone).
#[test]
fn a_crossing_post_only_order_still_cancels_the_old_order() {
    let order = OrderReq {
        px: Px(101),
        ..good()
    };
    assert_cancelled(
        order,
        OrderStatus::Rejected(RejectReason::AloWouldCross {
            bid: Some(Px(99)),
            ask: Some(Px(101)),
        }),
    );
}

/// Reduce-only and trigger replacements are not modelled. Native accepts
/// nearly all of them, and then the old order is gone.
#[test]
fn an_unmodelled_replacement_still_cancels_the_old_order() {
    let reduce_only = OrderReq {
        reduce_only: true,
        ..good()
    };
    let trigger = OrderReq {
        tif: Tif::Other,
        ..good()
    };
    // Size 0 does not make it a static refusal: native answered `resting` to
    // 8 post-only modifies of size 0, the 4 looked at being reduce-only.
    let reduce_only_zero = OrderReq {
        sz: Sz(0),
        ..reduce_only
    };
    for order in [reduce_only, trigger, reduce_only_zero] {
        assert_cancelled(order, OrderStatus::Unsupported);
    }
}

/// "Attempted to modify to invalid new order": a replacement on the other side
/// or with the other reduce-only flag. The old order stays, no oid is spent.
#[test]
fn a_changed_side_or_reduce_only_flag_keeps_the_old_order() {
    let side = OrderReq {
        side: Side::Ask,
        px: Px(100),
        ..good()
    };
    let flag = OrderReq {
        reduce_only: true,
        ..good()
    };
    for order in [side, flag] {
        assert_kept(order, RejectReason::ModifyChangesOrder);
    }
    // Not recorded together with another fault, or as a trigger order.
    let zero = OrderReq { sz: Sz(0), ..side };
    let tick = OrderReq {
        pre_reject: Some(RejectReason::TickSize),
        ..side
    };
    let trigger = OrderReq {
        tif: Tif::Trigger,
        ..side
    };
    for order in [zero, tick, trigger] {
        let mut e = engine();
        let before = book(&e);
        let out = modify(&mut e, OrderRef::Oid(OLD), order);
        assert_eq!(out.statuses_of(0), &[OrderStatus::Unsupported]);
        assert_eq!((book(&e), e.next_oid()), (before, NEXT));
    }
    // The other way round: a reduce-only order replaced by a plain one.
    let mut e = engine();
    e.set_reduce_only(OLD);
    let before = book(&e);
    let out = modify(&mut e, OrderRef::Oid(OLD), good());
    let want = OrderStatus::Rejected(RejectReason::ModifyChangesOrder);
    assert_eq!(out.statuses_of(0), &[want]);
    assert_eq!(out.diffs, []);
    assert_eq!((book(&e), e.next_oid()), (before, NEXT));
}

/// In one `batchModify` a refused leg leaves the order for the next leg, and
/// the next leg gets the oid the refused one did not take.
#[test]
fn a_later_leg_can_modify_the_order_a_refused_leg_kept() {
    let mut e = engine();
    let zero = OrderReq {
        sz: Sz(0),
        ..good()
    };
    let m = [zero, good()].map(|order| ModifyReq {
        target: OrderRef::Oid(OLD),
        order,
    });
    let out = e.execute_block(
        0,
        &[UserAction::Modify {
            user: ME,
            modifies: &m,
        }],
    );
    assert_eq!(
        out.statuses_of(0),
        &[
            OrderStatus::Rejected(RejectReason::ZeroSize),
            OrderStatus::Placed {
                oid: NEXT,
                filled: Sz(0),
                notional: 0,
                rested: Sz(5),
            },
        ]
    );
    assert_eq!(out.diffs.len(), 2);
    assert_eq!(e.next_oid(), Oid(NEXT.0 + 1));
}

/// One order of a random book: user, side, price, size, cloid.
type Spec = (u8, bool, u64, u64, u128);

fn spec() -> impl Strategy<Value = Spec> {
    (1u8..3, any::<bool>(), 90u64..111, 1u64..30, 0u128..6)
}

fn req((_, bid, px, sz, cloid): Spec, tif: Tif) -> OrderReq {
    OrderReq {
        side: if bid { Side::Bid } else { Side::Ask },
        px: Px(px),
        sz: Sz(sz),
        tif,
        cloid: Some(Cloid(cloid)),
        ..good()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// The property: a statically refused modify changes nothing. An engine
    /// that ran it and one that did not answer the same block with the same
    /// outcome (statuses, diffs, fills, oids), from any book.
    #[test]
    fn a_statically_refused_modify_changes_nothing(
        warm in prop::collection::vec(spec(), 1..40),
        pick in any::<prop::sample::Index>(),
        by_cloid in any::<bool>(),
        new in spec(),
        tif in prop::sample::select(vec![Tif::Alo, Tif::Gtc, Tif::Ioc]),
        fault in 0u8..5,
        after in prop::collection::vec(spec(), 1..20),
    ) {
        let place = |e: &mut Engine, v: &[Spec]| {
            for &s in v {
                let o = [req(s, Tif::Gtc)];
                e.execute_block(0, &[UserAction::Order { user: User([s.0; 20]), orders: &o }]);
            }
        };
        let mut e = engine();
        place(&mut e, &warm);
        // Any order still resting, with its owner.
        let live: Vec<_> = {
            let b = e.book(A).unwrap();
            [Side::Bid, Side::Ask]
                .into_iter()
                .flat_map(|s| b.levels(s).flat_map(move |px| b.queue(s, px)))
                .map(|n| (n.oid, n.user, n.cloid, n.side))
                .collect()
        };
        prop_assume!(!live.is_empty());
        let (oid, user, cloid, side) = live[pick.index(live.len())];
        let target = match cloid {
            Some(c) if by_cloid => OrderRef::Cloid(c),
            _ => OrderRef::Oid(oid),
        };
        let mut order = req(new, tif);
        match fault {
            0 => order.pre_reject = Some(RejectReason::TickSize),
            1 => order.pre_reject = Some(RejectReason::LotSize),
            2 => order.pre_reject = Some(RejectReason::InvalidPrice),
            3 => order.sz = Sz(0),
            _ => order.px = Px(0),
        }
        let mut twin = e.clone();
        let m = [ModifyReq { target, order }];
        let out = e.execute_block(0, &[UserAction::Modify { user, modifies: &m }]);
        // A change of the side with another fault has no answer. An order named
        // by its cloid may be another one with the same.
        let st = out.statuses_of(0)[0];
        let refused = matches!(st, OrderStatus::Rejected(_));
        prop_assert!(refused || st == OrderStatus::Unsupported);
        if matches!(target, OrderRef::Oid(_)) {
            prop_assert_eq!(refused, order.side == side);
        }
        prop_assert!(out.diffs.is_empty() && out.fills.is_empty());
        prop_assert_eq!(book(&e), book(&twin));
        prop_assert_eq!(e.next_oid(), twin.next_oid());
        prop_assert!(e.check_invariants());

        // Cancel by every cloid, then trade: hidden state would show here.
        for u in 1u8..3 {
            for c in 0u128..6 {
                let c = [CancelReq { asset: A, target: OrderRef::Cloid(Cloid(c)) }];
                let act = [UserAction::Cancel { user: User([u; 20]), cancels: &c }];
                prop_assert_eq!(e.execute_block(0, &act), twin.execute_block(0, &act));
            }
        }
        for s in after {
            let o = [req(s, Tif::Gtc)];
            let act = [UserAction::Order { user: User([s.0; 20]), orders: &o }];
            prop_assert_eq!(e.execute_block(0, &act), twin.execute_block(0, &act));
        }
    }
}
