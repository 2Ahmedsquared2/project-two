//! The margin refusal inside the engine: its place among the checks, what
//! it costs in oids, and that a correction undoes what a block did to it.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::hook::Rules;
use hl_exec::margin::{Margin, MarkInput, Mode, MARK_SCALE};
use hl_exec::{
    BookDiff, Capacity, DiffKind, Engine, EngineConfig, ModifyReq, Oid, OrderRef, OrderReq,
    OrderStatus, Px, RejectReason, Side, Sz, Tif, User, UserAction,
};

const POOR: User = User([1; 20]);
const RICH: User = User([2; 20]);
const STRANGER: User = User([3; 20]);
const PERP: u32 = 7;

fn cap() -> Capacity {
    Capacity {
        orders: 256,
        levels_per_side: 16,
        actions_per_block: 16,
        events_per_block: 64,
    }
}

/// POOR has 1,000 and RICH 1,000,000 on dex 0; the perp's mark is 100 and
/// its default leverage 20.
fn engine() -> Engine {
    let mut e = Engine::new(&[PERP], cap(), EngineConfig::default());
    e.set_next_oid(Oid(100));
    let mut m = Margin::new(vec![0]);
    m.add_asset(PERP, 0);
    m.set_asset(PERP, 100, 100, 20, false);
    for (user, cash) in [(POOR, 1_000), (RICH, 1_000_000)] {
        let uid = e.accounts_mut().user_id(user).unwrap().0;
        m.add_user(uid, Mode::Standard);
        m.set_cash(uid, 0, cash);
    }
    *e.hook_mut() = Rules::with_margin(m);
    e
}

fn req(side: Side, px: u64, sz: u64, tif: Tif) -> OrderReq {
    OrderReq {
        asset: PERP,
        side,
        px: Px(px),
        sz: Sz(sz),
        reduce_only: false,
        tif,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

fn run(e: &mut Engine, user: User, orders: &[OrderReq]) -> Vec<OrderStatus> {
    let out = e.execute_block(1, &[UserAction::Order { user, orders }]);
    out.statuses.clone()
}

const REFUSED: OrderStatus = OrderStatus::Rejected(RejectReason::InsufficientMargin);

#[test]
fn a_leg_over_the_margin_is_refused_spends_two_oids_and_does_not_rest() {
    let mut e = engine();
    // 300 lots at 100 over 20 = 1,500 against 1,000.
    let legs = [
        req(Side::Bid, 100, 300, Tif::Gtc),
        req(Side::Bid, 100, 100, Tif::Gtc),
    ];
    let st = run(&mut e, POOR, &legs);
    assert_eq!(st[0], REFUSED);
    // The refusal took 100 and 101; the next leg rests with 102.
    assert!(matches!(st[1], OrderStatus::Placed { oid: Oid(102), .. }));
    assert_eq!(e.order_count(), 1);
    assert_eq!(e.next_oid(), Oid(103));
}

#[test]
fn legs_of_one_action_see_what_the_earlier_ones_reserved() {
    let mut e = engine();
    let leg = req(Side::Bid, 100, 120, Tif::Gtc);
    let st = run(&mut e, POOR, &[leg, leg]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
    assert_eq!(st[1], REFUSED);
}

#[test]
fn a_post_only_leg_that_crosses_is_refused_for_crossing_first() {
    let mut e = engine();
    run(&mut e, RICH, &[req(Side::Ask, 100, 500, Tif::Alo)]);
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 300, Tif::Alo)]);
    assert!(matches!(
        st[0],
        OrderStatus::Rejected(RejectReason::AloWouldCross { .. })
    ));
    // The same leg below the ask is refused for margin.
    let st = run(&mut e, POOR, &[req(Side::Bid, 99, 400, Tif::Alo)]);
    assert_eq!(st[0], REFUSED);
}

#[test]
fn a_leg_that_matches_at_once_is_measured_as_one_lot() {
    let mut e = engine();
    run(&mut e, RICH, &[req(Side::Ask, 100, 500, Tif::Alo)]);
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 150, Tif::Ioc)]);
    assert!(matches!(
        st[0],
        OrderStatus::Placed {
            filled: Sz(150),
            ..
        }
    ));
}

#[test]
fn an_account_that_is_not_followed_gets_no_answer() {
    let mut e = engine();
    let st = run(&mut e, STRANGER, &[req(Side::Bid, 100, 1, Tif::Gtc)]);
    assert_eq!(st[0], OrderStatus::Unsupported);
    assert_eq!(e.order_count(), 0);
}

#[test]
fn a_modify_refused_for_margin_has_removed_the_old_order() {
    let mut e = engine();
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 100, Tif::Gtc)]);
    let OrderStatus::Placed { oid, .. } = st[0] else {
        panic!("{st:?}");
    };
    let m = ModifyReq {
        target: OrderRef::Oid(oid),
        order: req(Side::Bid, 100, 300, Tif::Gtc),
    };
    let act = UserAction::Modify {
        user: POOR,
        modifies: &[m],
    };
    let out = e.execute_block(2, &[act]);
    assert_eq!(out.statuses[0], REFUSED);
    assert_eq!(e.order_count(), 0);
    // Its reservation went with it: the account has its 1,000 again.
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 200, Tif::Gtc)]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
}

#[test]
fn a_correction_undoes_the_block_and_books_natives_orders() {
    let mut e = engine();
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 200, Tif::Gtc)]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
    // Native placed only 50 lots under another oid.
    let native = BookDiff {
        asset: PERP,
        user: POOR,
        oid: Oid(500),
        side: Side::Bid,
        px: Px(100),
        kind: DiffKind::New {
            sz: Sz(50),
            insert_before: None,
        },
        cloid: None,
        prio: Some(0),
    };
    e.resync(&[native]).unwrap();
    // 250 reserved of 1,000: 150 more lots fit, 151 do not.
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 151, Tif::Gtc)]);
    assert_eq!(st[0], REFUSED);
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 150, Tif::Gtc)]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
}

#[test]
fn own_fills_move_cash_and_position_within_the_block() {
    let mut e = engine();
    run(&mut e, RICH, &[req(Side::Ask, 100, 500, Tif::Alo)]);
    // Buys 150 for 15,000: balance -14,000, equity 1,000, margin 750.
    run(&mut e, POOR, &[req(Side::Bid, 100, 150, Tif::Ioc)]);
    let uid = e.accounts().lookup(&POOR).unwrap().0;
    let m = e.hook().margin().unwrap();
    assert_eq!(m.position(uid, PERP).map(|p| p.s), Some(150));
    // 250 free: below the ask, 51 lots at 99 need 252 and 50 need 247.
    let st = run(&mut e, POOR, &[req(Side::Bid, 99, 51, Tif::Gtc)]);
    assert_eq!(st[0], REFUSED);
    let st = run(&mut e, POOR, &[req(Side::Bid, 99, 50, Tif::Gtc)]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
}

#[test]
fn new_mark_prices_apply_at_their_place_in_the_block() {
    let mut e = engine();
    let mut cands = [0u128; 8];
    cands[0] = 50 * MARK_SCALE;
    let marks = [MarkInput {
        asset: PERP,
        cands,
        n: 1,
        main: true,
    }];
    let leg = [req(Side::Bid, 50, 300, Tif::Gtc)];
    // At mark 50 the 300 lots need 750, not 1,500.
    let acts = [
        UserAction::ReferencePrices(&[], &marks),
        UserAction::Order {
            user: POOR,
            orders: &leg,
        },
    ];
    let out = e.execute_block(1, &acts);
    assert!(matches!(out.statuses[0], OrderStatus::Placed { .. }));
    assert_eq!(e.hook().margin().map(|m| m.mark(PERP)), Some(50));
}

#[test]
fn an_ioc_with_nothing_to_match_is_refused_for_that_first() {
    let mut e = engine();
    // No ask rests: 300 lots would be over the margin, but native says this.
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 300, Tif::Ioc)]);
    assert_eq!(st[0], OrderStatus::Rejected(RejectReason::IocNoMatch));
    assert_eq!(e.next_oid(), Oid(101));
}

#[test]
fn an_order_under_the_minimum_value_is_refused_for_that_first() {
    use hl_exec::MinValue;
    let mut e = engine();
    let rule = MinValue {
        limit: 100_000,
        limit_no_ref: 100_000,
        undecided_buy: None,
        undecided_sell: None,
    };
    e.set_min_value(PERP, Some(rule));
    // Worth 30,000: under the minimum, and over the margin of 1,000.
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 300, Tif::Gtc)]);
    assert_eq!(st[0], OrderStatus::Rejected(RejectReason::MinValue));
}
