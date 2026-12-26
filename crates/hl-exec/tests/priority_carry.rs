//! E3: a resync or snapshot load must not lose an order's ALO priority
//! silently. The engine's own diffs carry it; where the source has none the
//! order is counted in `priority_unknown`.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    BookDiff, Capacity, Engine, EngineConfig, Oid, OrderReq, Px, RestingOrder, Side, Sz, Tif, User,
    UserAction,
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

/// A known priority in a snapshot ranks the order: a later ALO that pays less
/// stays behind it, one that pays more goes in front.
#[test]
fn a_snapshot_order_with_a_known_priority_keeps_its_place() {
    let loaded = RestingOrder {
        asset: 0,
        user: User([1; 20]),
        oid: Oid(0),
        side: Side::Bid,
        px: Px(100),
        sz: Sz(1),
        cloid: None,
        t_ms: 1000,
        prio: Some(7),
        reduce_only: false,
    };
    let mut e =
        Engine::from_l4_snapshot(&[0], [loaded], None, CAP, EngineConfig::default()).unwrap();
    assert_eq!(e.priority_unknown(), 0);
    block(&mut e, 1100, 5);
    assert_eq!(queue(&e), [0, 1]);
    block(&mut e, 1200, 9);
    assert_eq!(queue(&e), [2, 0, 1]);
}
