//! E3: a resync or snapshot load must not lose an order's ALO priority
//! silently. The engine's own diffs carry it; where the source has none the
//! order is counted in `priority_unknown`.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    BookDiff, CancelReq, Capacity, Engine, EngineConfig, Oid, OrderRef, OrderReq, Px, RestingOrder,
    Side, Sz, Tif, User, UserAction,
};

const CAP: Capacity = Capacity {
    orders: 64,
    levels_per_side: 16,
    actions_per_block: 16,
    events_per_block: 64,
};

fn alo(priority: u64) -> OrderReq {
    OrderReq {
        asset: 0,
        side: Side::Bid,
        px: Px(100),
        sz: Sz(1),
        reduce_only: false,
        tif: Tif::Alo,
        cloid: None,
        priority,
        pre_reject: None,
        oid_hint: None,
    }
}

fn block(e: &mut Engine, t_ms: u64, priority: u64) -> Vec<BookDiff> {
    let o = [alo(priority)];
    let act = UserAction::Order {
        user: User([1; 20]),
        orders: &o,
    };
    e.execute_block(t_ms, &[act]).diffs.clone()
}

fn queue(e: &Engine) -> Vec<u64> {
    let b = e.book(0).unwrap();
    b.queue(Side::Bid, Px(100)).map(|n| n.oid.0).collect()
}

fn fresh() -> Engine {
    Engine::new(&[0], CAP, EngineConfig::default())
}

#[test]
fn no_resync_keeps_the_higher_priority_in_front() {
    let mut e = fresh();
    block(&mut e, 1000, 10);
    block(&mut e, 1100, 5);
    assert_eq!(queue(&e), [0, 1]);
}

#[test]
fn resync_to_the_engines_own_diffs_keeps_the_priority() {
    let mut e = fresh();
    let d = block(&mut e, 1000, 10);
    assert_eq!(d[0].prio, Some(10));
    e.resync(&d).unwrap();
    assert_eq!(e.priority_unknown(), 0);
    block(&mut e, 1100, 5);
    assert_eq!(queue(&e), [0, 1]);
}

#[test]
fn a_diff_without_priority_is_counted_not_silently_zero() {
    let mut e = fresh();
    let mut d = block(&mut e, 1000, 10);
    d[0].prio = None;
    e.resync(&d).unwrap();
    assert_eq!(e.priority_unknown(), 1);
}

#[test]
fn snapshot_orders_without_priority_are_counted() {
    let mk = |oid, prio| RestingOrder {
        asset: 0,
        user: User([1; 20]),
        oid: Oid(oid),
        side: Side::Bid,
        px: Px(100),
        sz: Sz(1),
        cloid: None,
        t_ms: 1000,
        prio,
        reduce_only: false,
    };
    let e = Engine::from_l4_snapshot(
        &[0],
        [mk(0, None), mk(1, Some(7))],
        None,
        CAP,
        EngineConfig::default(),
    )
    .unwrap();
    assert_eq!(e.priority_unknown(), 1);
}

fn cancel(e: &mut Engine, t_ms: u64, oids: &[u64]) -> Vec<BookDiff> {
    let one = |&o: &u64| CancelReq {
        asset: 0,
        target: OrderRef::Oid(Oid(o)),
    };
    let cancels: Vec<_> = oids.iter().map(one).collect();
    let act = UserAction::Cancel {
        user: User([1; 20]),
        cancels: &cancels,
    };
    e.execute_block(t_ms, &[act]).diffs.clone()
}

/// 1 goes in front of 0. Whether 2, with more priority, then goes in front of
/// 1 depends on whether 0 was 400 ms old when it left.
#[test]
fn an_order_in_front_of_an_old_one_keeps_its_place_when_that_leaves() {
    for (left, want) in [(1399, [2, 1]), (1400, [1, 2])] {
        let mut e = fresh();
        block(&mut e, 1000, 0);
        block(&mut e, 1300, 5);
        assert_eq!(queue(&e), [1, 0]);
        cancel(&mut e, left, &[0]);
        block(&mut e, 1500, 9);
        assert_eq!(queue(&e), want, "{left}");
    }
}

#[test]
fn the_place_is_kept_through_all_that_leave() {
    let mut e = fresh();
    block(&mut e, 1000, 0);
    block(&mut e, 1300, 5);
    block(&mut e, 1310, 6);
    assert_eq!(queue(&e), [2, 1, 0]);
    cancel(&mut e, 1400, &[0]);
    // 1 is 110 ms old, but its place is fixed, and so is that of 2.
    cancel(&mut e, 1410, &[1]);
    block(&mut e, 1420, 9);
    assert_eq!(queue(&e), [2, 3]);
}

#[test]
fn a_correction_gives_the_place_back() {
    let mut e = fresh();
    block(&mut e, 1000, 0);
    block(&mut e, 1300, 5);
    cancel(&mut e, 1400, &[0]);
    // Native did not cancel: all is as before the block.
    e.resync(&[]).unwrap();
    assert_eq!(queue(&e), [1, 0]);
    let times: Vec<u64> = e
        .book(0)
        .unwrap()
        .queue(Side::Bid, Px(100))
        .map(|n| n.t_ms)
        .collect();
    assert_eq!(times, [1300, 1000]);
    let mut e = fresh();
    block(&mut e, 1000, 0);
    block(&mut e, 1300, 5);
    let d = cancel(&mut e, 1400, &[0]);
    e.resync(&d).unwrap();
    block(&mut e, 1410, 9);
    assert_eq!(queue(&e), [1, 2]);
}
