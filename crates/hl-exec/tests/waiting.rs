//! Trigger orders that wait: in no book, cancellable, modifiable, undone and
//! corrected with the block.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    Asset, BlockOutcome, CancelReq, Capacity, Cloid, Engine, EngineConfig, ModifyReq, Oid,
    OrderRef, OrderReq, OrderStatus, Px, RejectReason, Side, Sz, Tif, User, UserAction,
};

const A: Asset = 0;
const ME: User = User([1; 20]);
const OTHER: User = User([2; 20]);
const C: Cloid = Cloid(77);
const UNKNOWN: OrderStatus = OrderStatus::Rejected(RejectReason::UnknownOrder);

fn engine() -> Engine {
    let mut e = Engine::new(&[A, 1], Capacity::default(), EngineConfig::default());
    e.set_next_oid(Oid(10));
    e
}

fn trigger(cloid: Option<Cloid>) -> OrderReq {
    OrderReq {
        asset: A,
        side: Side::Ask,
        px: Px(90),
        sz: Sz(5),
        reduce_only: true,
        tif: Tif::Trigger,
        cloid,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

fn run(e: &mut Engine, a: UserAction<'_>) -> BlockOutcome {
    e.execute_block(0, &[a]).clone()
}

fn place(e: &mut Engine, user: User, o: OrderReq) -> OrderStatus {
    run(e, UserAction::Order { user, orders: &[o] }).statuses[0]
}

fn cancel(e: &mut Engine, user: User, asset: Asset, target: OrderRef) -> OrderStatus {
    let cancels = &[CancelReq { asset, target }];
    let out = run(e, UserAction::Cancel { user, cancels });
    assert!(out.diffs.is_empty(), "it is in no book");
    out.statuses[0]
}

fn modify(e: &mut Engine, target: OrderRef, order: OrderReq) -> OrderStatus {
    let modifies = &[ModifyReq { target, order }];
    run(e, UserAction::Modify { user: ME, modifies }).statuses[0]
}

#[test]
fn a_trigger_order_takes_an_oid_and_waits_in_no_book() {
    let mut e = engine();
    let out = run(
        &mut e,
        UserAction::Order {
            user: ME,
            orders: &[trigger(None), trigger(None)],
        },
    );
    let ids = [10, 11].map(|n| OrderStatus::Waiting { oid: Oid(n) });
    assert_eq!(out.statuses, ids);
    assert!(out.diffs.is_empty() && !out.has_unsupported);
    assert_eq!((e.waiting_count(), e.order_count()), (2, 0));
    assert_eq!(e.next_oid(), Oid(12));
}

/// `positionTpsl` orders are sent with size 0: the whole position.
#[test]
fn a_trigger_order_of_size_zero_waits() {
    let mut e = engine();
    let zero = OrderReq {
        sz: Sz(0),
        ..trigger(None)
    };
    assert_eq!(
        place(&mut e, ME, zero),
        OrderStatus::Waiting { oid: Oid(10) }
    );
}

#[test]
fn only_its_owner_cancels_it_on_its_asset_and_once() {
    for target in [OrderRef::Oid(Oid(10)), OrderRef::Cloid(C)] {
        let mut e = engine();
        place(&mut e, ME, trigger(Some(C)));
        assert_eq!(cancel(&mut e, OTHER, A, target), UNKNOWN);
        assert_eq!(cancel(&mut e, ME, 1, target), UNKNOWN);
        assert_eq!(cancel(&mut e, ME, A, target), OrderStatus::Cancelled);
        assert_eq!(cancel(&mut e, ME, A, target), UNKNOWN);
    }
}

#[test]
fn a_modify_replaces_it_with_a_new_oid() {
    for target in [OrderRef::Oid(Oid(10)), OrderRef::Cloid(C)] {
        let mut e = engine();
        place(&mut e, ME, trigger(Some(C)));
        let s = modify(&mut e, target, trigger(Some(C)));
        assert_eq!(s, OrderStatus::Waiting { oid: Oid(11) });
        assert_eq!(e.waiting_count(), 1);
        assert_eq!(cancel(&mut e, ME, A, OrderRef::Oid(Oid(10))), UNKNOWN);
        let s = cancel(&mut e, ME, A, OrderRef::Cloid(C));
        assert_eq!(s, OrderStatus::Cancelled);
    }
}

/// Neither was recorded, so there is no answer and it stays.
#[test]
fn a_modify_into_another_kind_or_flag_has_no_answer() {
    let limit = OrderReq {
        tif: Tif::Gtc,
        ..trigger(None)
    };
    let flag = OrderReq {
        reduce_only: false,
        ..trigger(None)
    };
    for o in [limit, flag] {
        let mut e = engine();
        place(&mut e, ME, trigger(None));
        let s = modify(&mut e, OrderRef::Oid(Oid(10)), o);
        assert_eq!(s, OrderStatus::Unsupported);
        assert_eq!((e.waiting_count(), e.next_oid()), (1, Oid(11)));
    }
}

#[test]
fn a_correction_undoes_the_blocks_changes() {
    let mut e = engine();
    place(&mut e, ME, trigger(Some(C)));
    modify(&mut e, OrderRef::Cloid(C), trigger(Some(C)));
    e.resync(&[]).unwrap();
    assert_eq!(e.waiting_count(), 1);
    let s = cancel(&mut e, ME, A, OrderRef::Oid(Oid(10)));
    assert_eq!(s, OrderStatus::Cancelled);
    e.resync(&[]).unwrap();
    let s = cancel(&mut e, ME, A, OrderRef::Cloid(C));
    assert_eq!(s, OrderStatus::Cancelled);
}

#[test]
fn a_snapshot_or_natives_block_adds_and_drops_them() {
    let mut e = engine();
    assert!(e.add_waiting(Oid(3), ME, A, Some(C), true));
    assert!(!e.add_waiting(Oid(4), ME, 99, None, true), "no such asset");
    assert!(!e.remove_waiting(OTHER, None, OrderRef::Oid(Oid(3))));
    assert!(e.remove_waiting(ME, None, OrderRef::Oid(Oid(3))));
    assert_eq!(cancel(&mut e, ME, A, OrderRef::Cloid(C)), UNKNOWN);
}
