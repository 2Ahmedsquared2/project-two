//! Reduce-only orders against a known position. Each rule is one our node's
//! blocks 1232430001..=1232440000 show; prices, sizes and users are made up.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    Asset, BlockOutcome, BookDiff, Capacity, DiffKind, Engine, EngineConfig, MinValue, Oid,
    OrderReq, OrderStatus, Px, RejectReason, RestingOrder, Side, Sz, Tif, User, UserAction,
};
use proptest::prelude::*;

const A: Asset = 0;
const ME: User = User([1; 20]);
const OTHER: User = User([2; 20]);

/// Long 100, with asks resting reduce-only: (oid, price, size).
fn engine(resting: &[(u64, u64, u64)], position: i64) -> Engine {
    let rest = |&(oid, px, sz): &(u64, u64, u64)| RestingOrder {
        asset: A,
        user: ME,
        oid: Oid(oid),
        side: Side::Ask,
        px: Px(px),
        sz: Sz(sz),
        cloid: None,
        t_ms: 0,
        prio: None,
        reduce_only: true,
    };
    let mut e = Engine::from_l4_snapshot(
        &[A],
        resting.iter().map(rest),
        Some(Oid(1000)),
        Capacity::default(),
        EngineConfig::default(),
    )
    .unwrap();
    assert!(e.set_position(ME, A, position));
    e.set_positions_known(ME, true);
    e
}

fn leg(side: Side, px: u64, sz: u64, tif: Tif, reduce_only: bool) -> OrderReq {
    OrderReq {
        asset: A,
        side,
        px: Px(px),
        sz: Sz(sz),
        reduce_only,
        tif,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

fn run(e: &mut Engine, user: User, o: OrderReq) -> BlockOutcome {
    let orders = [o];
    let a = UserAction::Order {
        user,
        orders: &orders,
    };
    let out = e.execute_block(1, &[a]).clone();
    assert!(e.check_invariants());
    out
}

fn changes(d: &[BookDiff]) -> Vec<(u64, DiffKind)> {
    d.iter().map(|d| (d.oid.0, d.kind)).collect()
}

fn new(sz: u64) -> DiffKind {
    DiffKind::New {
        sz: Sz(sz),
        insert_before: None,
    }
}

fn cut(orig: u64, new: u64) -> DiffKind {
    DiffKind::Update {
        orig: Sz(orig),
        new: Sz(new),
    }
}

/// The oldest gives way, though it has neither the best nor the worst price;
/// the update of the last one to give way comes before the removals.
#[test]
fn the_oldest_orders_give_way_first() {
    let book = [(1, 105, 20), (2, 103, 20), (3, 109, 30), (4, 101, 30)];
    let mut e = engine(&book, 100);
    let out = run(&mut e, ME, leg(Side::Ask, 107, 50, Tif::Alo, true));
    assert_eq!(
        changes(&out.diffs),
        [
            (1000, new(50)),
            (3, cut(30, 20)),
            (1, DiffKind::Remove),
            (2, DiffKind::Remove),
        ]
    );
}

/// The same when a fill takes the room away, here of an order that is not
/// reduce-only.
#[test]
fn a_smaller_position_trims_too() {
    let mut e = engine(&[(1, 105, 40), (2, 103, 60)], 100);
    run(&mut e, ME, leg(Side::Ask, 102, 30, Tif::Gtc, false));
    let out = run(&mut e, OTHER, leg(Side::Bid, 102, 30, Tif::Ioc, false));
    assert_eq!(
        changes(&out.diffs),
        [
            (1000, cut(30, 0)),
            (1000, DiffKind::Remove),
            (1, cut(40, 10)),
        ]
    );
    // As the taker, down to nothing.
    run(&mut e, OTHER, leg(Side::Bid, 90, 70, Tif::Alo, false));
    let out = run(&mut e, ME, leg(Side::Ask, 90, 70, Tif::Ioc, false));
    let gone = &changes(&out.diffs)[2..];
    assert_eq!(gone, [(1, DiffKind::Remove), (2, DiffKind::Remove)]);
}

/// An order's own fills take as much off it as off the position.
#[test]
fn a_filled_reduce_only_order_needs_no_trim() {
    let mut e = engine(&[(1, 101, 40), (2, 103, 60)], 100);
    let out = run(&mut e, OTHER, leg(Side::Bid, 101, 25, Tif::Ioc, false));
    assert_eq!(changes(&out.diffs), [(1, cut(40, 15))]);
}

#[test]
fn an_order_is_cut_to_the_position() {
    for tif in [Tif::Alo, Tif::Gtc] {
        let out = run(&mut engine(&[], 7), ME, leg(Side::Ask, 100, 50, tif, true));
        assert_eq!(changes(&out.diffs), [(1000, new(7))]);
    }
    let mut e = engine(&[], 7);
    run(&mut e, OTHER, leg(Side::Bid, 100, 50, Tif::Gtc, false));
    let out = run(&mut e, ME, leg(Side::Ask, 100, 50, Tif::Gtc, true));
    assert_eq!(out.fills[0].sz, Sz(7));
    assert_eq!(changes(&out.diffs), [(1000, cut(50, 43))]);
}

/// With nothing to reduce: refused where it would rest or match, else its
/// own refusal. Each takes its oid.
#[test]
fn nothing_to_reduce() {
    let refused = OrderStatus::Rejected(RejectReason::ReduceOnlyIncrease);
    for position in [0, -5] {
        for (tif, px, crosses) in [
            (Tif::Alo, 101, false),
            (Tif::Gtc, 101, false),
            (Tif::Gtc, 100, true),
            (Tif::Ioc, 100, true),
        ] {
            let mut e = engine(&[], position);
            run(&mut e, OTHER, leg(Side::Bid, 100, 5, Tif::Gtc, false));
            let out = run(&mut e, ME, leg(Side::Ask, px, 5, tif, true));
            assert_eq!(out.statuses, [refused], "{tif:?} crosses {crosses}");
            assert_eq!(out.diffs, []);
            assert_eq!(e.next_oid(), Oid(1002));
        }
        let mut e = engine(&[], position);
        run(&mut e, OTHER, leg(Side::Bid, 100, 5, Tif::Gtc, false));
        let out = run(&mut e, ME, leg(Side::Ask, 100, 5, Tif::Alo, true));
        assert!(matches!(
            out.statuses[0],
            OrderStatus::Rejected(RejectReason::AloWouldCross { .. })
        ));
        let out = run(&mut e, ME, leg(Side::Ask, 101, 5, Tif::Ioc, true));
        let no_match = OrderStatus::Rejected(RejectReason::IocNoMatch);
        assert_eq!(out.statuses, [no_match]);
    }
}

/// The minimum value holds for a part of the position, not for all of it.
#[test]
fn the_whole_position_has_no_minimum_value() {
    for (sz, rests) in [(6, false), (7, true), (8, true)] {
        for tif in [Tif::Alo, Tif::Gtc] {
            let mut e = engine(&[], 7);
            e.set_min_value(
                A,
                Some(MinValue {
                    limit: 1_000_000,
                    limit_no_ref: 1_000_000,
                    undecided_buy: None,
                    undecided_sell: None,
                }),
            );
            let out = run(&mut e, ME, leg(Side::Ask, 100, sz, tif, true));
            assert_eq!(out.diffs.len(), usize::from(rests), "{sz} {tif:?}");
        }
    }
}

/// Positions not known: no answer and nothing trimmed.
#[test]
fn an_unknown_position_gives_no_answer() {
    let mut e = engine(&[(1, 105, 40)], 100);
    e.set_positions_known(ME, false);
    let out = run(&mut e, ME, leg(Side::Ask, 107, 90, Tif::Alo, true));
    assert_eq!(out.statuses, [OrderStatus::Unsupported]);
    assert_eq!(out.diffs, []);
}

/// A run that hits one owner's plain and reduce-only orders for more than the
/// position: what native does to the second is not known.
#[test]
fn a_reduce_only_maker_without_a_position_left_gives_no_answer() {
    let mut e = engine(&[(1, 102, 100)], 100);
    run(&mut e, ME, leg(Side::Ask, 101, 80, Tif::Alo, false));
    let out = run(&mut e, OTHER, leg(Side::Bid, 102, 150, Tif::Ioc, false));
    assert_eq!(out.statuses, [OrderStatus::Unsupported]);
}

proptest! {
    /// Whatever is sent, resting reduce-only orders fit the position, the
    /// indexes match the book, and a correction puts everything back.
    #[test]
    fn reduce_only_orders_always_fit(
        position in -60i64..60,
        steps in prop::collection::vec(
            (any::<bool>(), any::<bool>(), 95..106u64, 1..40u64, 0..3u8, any::<bool>()), 1..40),
    ) {
        let mut e = engine(&[], position);
        let mut net = position;
        for (me, bid, px, sz, tif, reduce) in steps {
            let side = if bid { Side::Bid } else { Side::Ask };
            let tif = [Tif::Alo, Tif::Gtc, Tif::Ioc][usize::from(tif)];
            let user = if me { ME } else { OTHER };
            let before = format!("{:?}", e.book(A).map(|b| b.l2(side).collect::<Vec<_>>()));
            let o = leg(side, px, sz, tif, reduce && me);
            let first = run(&mut e, user, o);
            prop_assert!(e.resync(&[]).is_ok());
            prop_assert!(e.check_invariants());
            let now = format!("{:?}", e.book(A).map(|b| b.l2(side).collect::<Vec<_>>()));
            prop_assert_eq!(before, now);
            let out = run(&mut e, user, o);
            prop_assert_eq!(&first, &out);
            for f in &out.fills {
                let lots = i64::try_from(f.sz.0).unwrap();
                let taker = if f.taker_side == Side::Bid { lots } else { -lots };
                net += if f.taker_user == ME { taker } else { 0 };
                net -= if f.maker_user == ME { taker } else { 0 };
            }
            if out.has_unsupported {
                return Ok(());
            }
            for (side, room) in [(Side::Ask, net.max(0)), (Side::Bid, (-net).max(0))] {
                let b = e.book(A).unwrap();
                let nodes = b.levels(side).flat_map(|p| b.queue(side, p).collect::<Vec<_>>());
                let sum: u64 = nodes.filter(|n| n.reduce_only).map(|n| n.sz.0).sum();
                prop_assert!(sum <= room.unsigned_abs(), "{} > {}", sum, room);
            }
        }
    }
}

/// The taker's own orders it meets are cancelled; native writes that after
/// the removals of the makers it filled, though it met them first.
#[test]
fn own_orders_go_after_the_filled_makers() {
    let mut e = engine(&[], 0);
    run(&mut e, ME, leg(Side::Ask, 101, 5, Tif::Alo, false));
    run(&mut e, OTHER, leg(Side::Ask, 101, 5, Tif::Alo, false));
    run(&mut e, ME, leg(Side::Ask, 102, 5, Tif::Alo, false));
    run(&mut e, OTHER, leg(Side::Ask, 102, 5, Tif::Alo, false));
    let out = run(&mut e, ME, leg(Side::Bid, 102, 8, Tif::Ioc, false));
    assert_eq!(
        changes(&out.diffs),
        [
            (1001, cut(5, 0)),
            (1003, cut(5, 2)),
            (1001, DiffKind::Remove),
            (1000, DiffKind::Remove),
            (1002, DiffKind::Remove),
        ]
    );
}
