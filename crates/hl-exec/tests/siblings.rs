//! Self-trade prevention between the child vaults of one parent. Each rule is
//! one mainnet blocks 1232430001..=1232440000 show; prices, sizes and users
//! are made up.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    Asset, BlockOutcome, Capacity, DiffKind, Engine, EngineConfig, Oid, OrderReq, OrderStatus, Px,
    RejectReason, RestingOrder, Side, Sz, Tif, User, UserAction,
};

const A: Asset = 0;
const ME: User = User([1; 20]);
const SIBLING: User = User([2; 20]);
const OTHER: User = User([3; 20]);
const NEXT: u64 = 1000;

/// Asks of size 10, `(owner, price)`, with oids from 1 on.
fn engine(asks: &[(User, u64)]) -> Engine {
    let rest = |(oid, &(user, px)): (u64, &(User, u64))| RestingOrder {
        asset: A,
        user,
        oid: Oid(oid),
        side: Side::Ask,
        px: Px(px),
        sz: Sz(10),
        cloid: None,
        t_ms: 0,
        prio: None,
        reduce_only: false,
    };
    let mut e = Engine::from_l4_snapshot(
        &[A],
        (1..).zip(asks).map(rest),
        Some(Oid(NEXT)),
        Capacity::default(),
        EngineConfig::default(),
    )
    .unwrap();
    e.add_family(&[ME, SIBLING]);
    e
}

fn buy(e: &mut Engine, user: User, sz: u64, tif: Tif) -> BlockOutcome {
    let orders = [OrderReq {
        asset: A,
        side: Side::Bid,
        px: Px(105),
        sz: Sz(sz),
        reduce_only: false,
        tif,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }];
    let act = UserAction::Order {
        user,
        orders: &orders,
    };
    let out = e.execute_block(1, &[act]).clone();
    assert!(e.check_invariants());
    out
}

fn removed(out: &BlockOutcome) -> Vec<u64> {
    let gone = out.diffs.iter().filter(|d| d.kind == DiffKind::Remove);
    gone.map(|d| d.oid.0).collect()
}

const NO_MATCH: OrderStatus = OrderStatus::Rejected(RejectReason::IocNoMatch);

/// 97 of 100 orders native would not match where ours filled.
#[test]
fn a_sibling_s_order_is_cancelled_and_not_filled() {
    let mut e = engine(&[(SIBLING, 100), (OTHER, 101)]);
    let out = buy(&mut e, ME, 4, Tif::Ioc);
    assert_eq!(removed(&out), [1]);
    assert_eq!(out.fills.len(), 1);
    assert_eq!(out.fills[0].maker, Oid(2));
    // It filled, so it took one oid.
    assert_eq!(e.next_oid(), Oid(NEXT + 1));
}

/// 28 of 29 after a sibling's order, 2 of 2 after an own one.
#[test]
fn an_order_left_without_a_match_takes_a_second_oid() {
    for owner in [SIBLING, ME] {
        let mut e = engine(&[(owner, 100)]);
        let out = buy(&mut e, ME, 4, Tif::Ioc);
        assert_eq!(out.statuses, [NO_MATCH]);
        assert_eq!(removed(&out), [1]);
        assert_eq!(e.next_oid(), Oid(NEXT + 2));
    }
    let mut e = engine(&[]);
    assert_eq!(buy(&mut e, ME, 4, Tif::Ioc).statuses, [NO_MATCH]);
    assert_eq!(e.next_oid(), Oid(NEXT + 1));
}

#[test]
fn others_trade_with_both() {
    let mut e = engine(&[(SIBLING, 100), (ME, 101)]);
    let out = buy(&mut e, OTHER, 20, Tif::Ioc);
    assert_eq!(out.fills.len(), 2);
}
