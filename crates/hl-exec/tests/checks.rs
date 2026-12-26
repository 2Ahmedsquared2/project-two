//! The three refusals of `hl_exec::checks` through the engine: the answer,
//! the order ids a refused leg spends, that nothing rests, and that a
//! correction undoes the state with the books.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::account::UserId;
use hl_exec::checks::{load_orders, Cell, Market, Mode};
use hl_exec::{
    BookDiff, CancelReq, Capacity, DiffKind, Engine, EngineConfig, MinValue, ModifyReq, Oid,
    OrderRef, OrderReq, OrderStatus, Px, RejectReason, Side, Sz, Tif, Undecided, User, UserAction,
};

const A: User = User([1; 20]);
const B: User = User([2; 20]);
/// Book 0, a perp.
const PERP: u32 = 7;
/// Book 1, a spot pair: token 5 against token 0, 100 wei of token 5 a lot.
const SPOT: u32 = 10_000;

fn engine() -> Engine {
    let cap = Capacity {
        orders: 4096,
        levels_per_side: 16,
        actions_per_block: 16,
        events_per_block: 64,
    };
    let mut e = Engine::new(&[PERP, SPOT], cap, EngineConfig::default());
    e.set_next_oid(Oid(100));
    e
}

fn id(e: &mut Engine, user: User) -> UserId {
    e.accounts_mut().user_id(user).unwrap()
}

fn req(asset: u32, side: Side, px: u64, sz: u64, tif: Tif) -> OrderReq {
    OrderReq {
        asset,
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

fn order(user: User, orders: &[OrderReq]) -> UserAction<'_> {
    UserAction::Order { user, orders }
}

fn run(e: &mut Engine, actions: &[UserAction<'_>]) -> Vec<OrderStatus> {
    e.execute_block(1, actions).statuses.clone()
}

fn resting(e: &Engine, asset: u32) -> usize {
    e.book(asset).unwrap().order_count()
}

fn placed(oid: u64, rested: u64) -> OrderStatus {
    OrderStatus::Placed {
        oid: Oid(oid),
        filled: Sz(0),
        notional: 0,
        rested: Sz(rested),
    }
}

/// `A` with 1000 orders resting and a limit of 1000.
fn at_the_limit() -> Engine {
    let mut e = engine();
    let a = id(&mut e, A);
    let open = &mut e.accounts_mut().checks_mut().open;
    open.enable();
    open.track(a, 0);
    load_orders(&mut e);
    let legs: Vec<OrderReq> = (0..1000)
        .map(|i| req(PERP, Side::Bid, 10 + i % 8, 1, Tif::Alo))
        .collect();
    let st = run(&mut e, &[order(A, &legs)]);
    assert!(st.iter().all(|s| matches!(s, OrderStatus::Placed { .. })));
    assert_eq!(e.next_oid(), Oid(1100));
    e
}

const TOO_MANY: OrderStatus = OrderStatus::Rejected(RejectReason::TooManyOpenOrders);

#[test]
fn a_post_only_leg_at_the_limit_is_refused_spends_two_oids_and_does_not_rest() {
    let mut e = at_the_limit();
    let leg = [req(PERP, Side::Bid, 12, 1, Tif::Alo)];
    let other = [req(PERP, Side::Bid, 12, 1, Tif::Alo)];
    let st = run(&mut e, &[order(A, &leg), order(B, &other)]);
    assert_eq!(st, [TOO_MANY, placed(1102, 1)]);
    assert_eq!(e.next_oid(), Oid(1103));
    assert_eq!(resting(&e, PERP), 1001);
    assert!(e.check_invariants());
}

#[test]
fn a_cancel_makes_room_for_one_order_again() {
    let mut e = at_the_limit();
    let cancel = [CancelReq {
        asset: PERP,
        target: OrderRef::Oid(Oid(100)),
    }];
    let legs = [
        req(PERP, Side::Bid, 12, 1, Tif::Alo),
        req(PERP, Side::Bid, 12, 1, Tif::Alo),
    ];
    let actions = [
        UserAction::Cancel {
            user: A,
            cancels: &cancel,
        },
        order(A, &legs),
    ];
    let st = run(&mut e, &actions);
    assert_eq!(st, [OrderStatus::Cancelled, placed(1100, 1), TOO_MANY]);
}

#[test]
fn a_modify_at_the_limit_takes_its_old_order_off_first() {
    let mut e = at_the_limit();
    let modify = [ModifyReq {
        target: OrderRef::Oid(Oid(100)),
        order: req(PERP, Side::Bid, 13, 1, Tif::Alo),
    }];
    let action = UserAction::Modify {
        user: A,
        modifies: &modify,
    };
    assert_eq!(run(&mut e, &[action]), [placed(1100, 1)]);
}

#[test]
fn a_post_only_leg_that_would_cross_is_refused_for_that_at_the_limit() {
    let mut e = at_the_limit();
    let ask = [req(PERP, Side::Ask, 30, 1, Tif::Alo)];
    let cross = [req(PERP, Side::Bid, 30, 1, Tif::Alo)];
    let st = run(&mut e, &[order(B, &ask), order(A, &cross)]);
    assert!(matches!(
        st[1],
        OrderStatus::Rejected(RejectReason::AloWouldCross { .. })
    ));
    // One oid, not two.
    assert_eq!(e.next_oid(), Oid(1102));
}

#[test]
fn a_correction_undoes_the_count_and_native_s_orders_count() {
    let mut e = at_the_limit();
    let cancel: Vec<CancelReq> = (100..110)
        .map(|o| CancelReq {
            asset: PERP,
            target: OrderRef::Oid(Oid(o)),
        })
        .collect();
    let action = UserAction::Cancel {
        user: A,
        cancels: &cancel,
    };
    run(&mut e, &[action]);
    let a = id(&mut e, A);
    assert_eq!(e.accounts().checks().open.resting(a), 990);
    // Native cancelled only one of them.
    let native = [BookDiff {
        asset: PERP,
        user: A,
        oid: Oid(100),
        side: Side::Bid,
        px: Px(10),
        kind: DiffKind::Remove,
        cloid: None,
        prio: None,
    }];
    e.resync(&native).unwrap();
    assert_eq!(e.accounts().checks().open.resting(a), 999);
    let legs = [
        req(PERP, Side::Bid, 12, 1, Tif::Alo),
        req(PERP, Side::Bid, 12, 1, Tif::Alo),
    ];
    let st = run(&mut e, &[order(A, &legs)]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
    // The fills of the corrected block were never given: no upper bound.
    assert_eq!(st[1], OrderStatus::Unsupported);
}

/// The perp at its cap, an ask of `B` resting at 50, `A`'s position known.
fn at_the_cap(position: i64) -> Engine {
    let mut e = engine();
    e.accounts_mut().checks_mut().cap.set(0, true);
    assert!(e.set_position(A, PERP, position));
    e.set_positions_known(A, true);
    let ask = [req(PERP, Side::Ask, 50, 9, Tif::Alo)];
    assert_eq!(run(&mut e, &[order(B, &ask)]), [placed(100, 9)]);
    e
}

#[test]
fn a_taker_that_would_increase_at_the_cap_is_refused_and_spends_one_oid() {
    let mut e = at_the_cap(0);
    let buy = [req(PERP, Side::Bid, 50, 5, Tif::Ioc)];
    let st = run(&mut e, &[order(A, &buy)]);
    assert_eq!(st, [OrderStatus::Rejected(RejectReason::OiCapIncrease)]);
    assert_eq!(e.next_oid(), Oid(102));
    assert_eq!(e.outcome().fills.len(), 0);
    assert_eq!(resting(&e, PERP), 1);
}

#[test]
fn a_taker_larger_than_its_short_would_flip_and_one_that_fits_fills() {
    let mut e = at_the_cap(-3);
    let buys = [
        req(PERP, Side::Bid, 50, 5, Tif::Ioc),
        req(PERP, Side::Bid, 50, 3, Tif::Ioc),
        req(PERP, Side::Bid, 50, 1, Tif::Ioc),
    ];
    let st = run(&mut e, &[order(A, &buys)]);
    assert_eq!(st[0], OrderStatus::Rejected(RejectReason::OiCapFlip));
    assert!(matches!(st[1], OrderStatus::Placed { filled: Sz(3), .. }));
    // Flat now: one more lot would be an increase.
    assert_eq!(st[2], OrderStatus::Rejected(RejectReason::OiCapIncrease));
}

#[test]
fn at_the_cap_a_taker_with_nothing_to_match_gets_that_refusal() {
    let mut e = at_the_cap(0);
    let buy = [req(PERP, Side::Bid, 49, 5, Tif::Ioc)];
    let st = run(&mut e, &[order(A, &buy)]);
    assert_eq!(st, [OrderStatus::Rejected(RejectReason::IocNoMatch)]);
}

#[test]
fn at_the_cap_an_account_with_unknown_positions_has_no_answer() {
    let mut e = at_the_cap(0);
    e.set_positions_known(A, false);
    let buy = [req(PERP, Side::Bid, 50, 5, Tif::Ioc)];
    assert_eq!(run(&mut e, &[order(A, &buy)]), [OrderStatus::Unsupported]);
    assert_eq!(e.outcome().fills.len(), 0);
}

/// `A` with 1000 wei of the quote token and none of the base.
fn with_balance() -> Engine {
    let mut e = engine();
    let (a, b) = (id(&mut e, A), id(&mut e, B));
    let spot = &mut e.accounts_mut().checks_mut().spot;
    spot.enable();
    spot.set_market(
        1,
        Market::Pair {
            base: 5,
            quote: 0,
            base_wei: 100,
            outcome: false,
        },
    );
    spot.track(a, Mode::Standard);
    spot.track(b, Mode::Standard);
    spot.set_total(a, 0, 1000);
    spot.set_total(b, 5, 10_000);
    load_orders(&mut e);
    e
}

const NO_BALANCE: OrderStatus = OrderStatus::Rejected(RejectReason::InsufficientSpotBalance);

fn quote_of_a(e: &mut Engine) -> Cell {
    let a = id(e, A);
    e.accounts().checks().spot.cell(a, 0)
}

#[test]
fn an_order_short_of_free_balance_is_refused_spends_two_oids_and_does_not_rest() {
    let mut e = with_balance();
    let legs = [
        req(SPOT, Side::Bid, 10, 60, Tif::Alo),
        req(SPOT, Side::Bid, 10, 41, Tif::Gtc),
        req(SPOT, Side::Bid, 10, 40, Tif::Gtc),
        req(SPOT, Side::Ask, 99, 1, Tif::Alo),
    ];
    let st = run(&mut e, &[order(A, &legs)]);
    assert_eq!(
        st,
        [placed(100, 60), NO_BALANCE, placed(103, 40), NO_BALANCE]
    );
    assert_eq!(e.next_oid(), Oid(106));
    assert_eq!(resting(&e, SPOT), 2);
    assert_eq!(
        quote_of_a(&mut e),
        Cell {
            total: 1000,
            hold: 1000,
            ..Cell::default()
        }
    );
    assert!(e.check_invariants());
}

#[test]
fn a_cancel_frees_the_hold_and_a_modify_frees_its_old_order_first() {
    let mut e = with_balance();
    let all = [req(SPOT, Side::Bid, 10, 100, Tif::Alo)];
    assert_eq!(run(&mut e, &[order(A, &all)]), [placed(100, 100)]);
    let modify = [ModifyReq {
        target: OrderRef::Oid(Oid(100)),
        order: req(SPOT, Side::Bid, 20, 50, Tif::Alo),
    }];
    let action = UserAction::Modify {
        user: A,
        modifies: &modify,
    };
    assert_eq!(run(&mut e, &[action]), [placed(101, 50)]);
    // Too large now: the old order stays cancelled.
    let modify = [ModifyReq {
        target: OrderRef::Oid(Oid(101)),
        order: req(SPOT, Side::Bid, 20, 51, Tif::Alo),
    }];
    let action = UserAction::Modify {
        user: A,
        modifies: &modify,
    };
    assert_eq!(run(&mut e, &[action]), [NO_BALANCE]);
    assert_eq!(resting(&e, SPOT), 0);
    assert_eq!(
        quote_of_a(&mut e),
        Cell {
            total: 1000,
            hold: 0,
            ..Cell::default()
        }
    );
}

#[test]
fn a_fill_moves_the_balances_and_the_maker_s_hold() {
    let mut e = with_balance();
    let ask = [req(SPOT, Side::Ask, 10, 30, Tif::Alo)];
    let buy = [req(SPOT, Side::Bid, 10, 20, Tif::Ioc)];
    let st = run(&mut e, &[order(B, &ask), order(A, &buy)]);
    assert!(matches!(st[1], OrderStatus::Placed { filled: Sz(20), .. }));
    let (a, b) = (id(&mut e, A), id(&mut e, B));
    let spot = &e.accounts().checks().spot;
    assert_eq!(
        spot.cell(a, 0),
        Cell {
            total: 800,
            hold: 0,
            ..Cell::default()
        }
    );
    assert_eq!(
        spot.cell(a, 5),
        Cell {
            total: 2000,
            hold: 0,
            owed: 41,
            ..Cell::default()
        }
    );
    assert_eq!(
        spot.cell(b, 5),
        Cell {
            total: 8000,
            hold: 1000,
            rebate: 3,
            ..Cell::default()
        }
    );
    assert_eq!(
        spot.cell(b, 0),
        Cell {
            total: 200,
            hold: 0,
            owed: 5,
            rebate: 1,
        }
    );
    // Native's fee for the fill is not known: A may not have all 20 lots.
    let all = [req(SPOT, Side::Ask, 11, 20, Tif::Alo)];
    let most = [req(SPOT, Side::Ask, 11, 19, Tif::Alo)];
    let st = run(&mut e, &[order(A, &all), order(A, &most)]);
    assert_eq!(st[0], OrderStatus::Unsupported);
    assert!(matches!(st[1], OrderStatus::Placed { .. }));
}

#[test]
fn a_correction_undoes_balances_and_holds_and_takes_native_s_instead() {
    let mut e = with_balance();
    let ask = [req(SPOT, Side::Ask, 10, 30, Tif::Alo)];
    let buy = [req(SPOT, Side::Bid, 10, 20, Tif::Ioc)];
    run(&mut e, &[order(B, &ask), order(A, &buy)]);
    // Native: only an order of `A` came to rest, for 70 of its 1000.
    let native = [BookDiff {
        asset: SPOT,
        user: A,
        oid: Oid(100),
        side: Side::Bid,
        px: Px(7),
        kind: DiffKind::New {
            sz: Sz(10),
            insert_before: None,
        },
        cloid: None,
        prio: None,
    }];
    e.resync(&native).unwrap();
    assert_eq!(
        quote_of_a(&mut e),
        Cell {
            total: 1000,
            hold: 70,
            ..Cell::default()
        }
    );
    let a = id(&mut e, A);
    assert_eq!(e.accounts().checks().spot.cell(a, 5), Cell::default());
    // Native filled nothing in that block, and says so.
    e.accounts_mut().checks_mut().fills_learned();
    let legs = [
        req(SPOT, Side::Bid, 10, 93, Tif::Alo),
        req(SPOT, Side::Bid, 10, 1, Tif::Alo),
    ];
    let st = run(&mut e, &[order(A, &legs)]);
    assert_eq!(st, [placed(101, 93), NO_BALANCE]);
    // Native cut the first order to 4 lots.
    let cut = [BookDiff {
        kind: DiffKind::Update {
            orig: Sz(10),
            new: Sz(4),
        },
        ..native[0]
    }];
    e.resync(&cut).unwrap();
    assert_eq!(
        quote_of_a(&mut e),
        Cell {
            total: 1000,
            hold: 28,
            ..Cell::default()
        }
    );
}

#[test]
fn fills_of_a_corrected_block_that_nobody_gives_end_the_answers() {
    let mut e = with_balance();
    run(&mut e, &[]);
    e.resync(&[]).unwrap();
    let leg = [req(SPOT, Side::Bid, 10, 1, Tif::Alo)];
    assert_eq!(run(&mut e, &[order(A, &leg)]), [OrderStatus::Unsupported]);
}

#[test]
fn with_every_rule_off_the_engine_answers_as_before() {
    let mut e = engine();
    load_orders(&mut e);
    let legs = [
        req(SPOT, Side::Bid, 10, 1_000_000, Tif::Alo),
        req(PERP, Side::Bid, 10, 5, Tif::Gtc),
    ];
    let st = run(&mut e, &[order(A, &legs)]);
    assert_eq!(st, [placed(100, 1_000_000), placed(101, 5)]);
    let a = id(&mut e, A);
    assert_eq!(e.accounts().checks().open.resting(a), 0);
    assert_eq!(e.accounts().checks().spot.cell(a, 0), Cell::default());
}

/// 96 of 96 recorded sells under $10 whose seller had more of the coin were
/// refused; the few that went through may have sold all there was.
#[test]
fn a_small_spot_sell_is_refused_when_some_of_the_coin_is_left() {
    // 100 wei of the coin a lot; ten of it is worth 100, under the limit.
    for (total, held_lots, want) in [
        (1_100, 0, OrderStatus::Rejected(RejectReason::MinValue)),
        (1_099, 0, OrderStatus::Undecided(Undecided::SpotSell)),
        (2_099, 10, OrderStatus::Undecided(Undecided::SpotSell)),
        (3_200, 21, OrderStatus::Rejected(RejectReason::MinValue)),
    ] {
        for tif in [Tif::Alo, Tif::Gtc] {
            let mut e = engine();
            let a = id(&mut e, A);
            let spot = &mut e.accounts_mut().checks_mut().spot;
            spot.enable();
            let (base, quote, base_wei) = (5, 0, 100);
            let outcome = false;
            let market = Market::Pair {
                base,
                quote,
                base_wei,
                outcome,
            };
            spot.set_market(1, market);
            spot.track(a, Mode::Standard);
            spot.set_total(a, 5, total);
            load_orders(&mut e);
            if held_lots > 0 {
                run(
                    &mut e,
                    &[order(A, &[req(SPOT, Side::Ask, 20, held_lots, Tif::Alo)])],
                );
            }
            let rule = MinValue {
                limit: 101,
                limit_no_ref: 101,
                undecided_buy: None,
                undecided_sell: Some(Undecided::SpotSell),
            };
            e.set_min_value(SPOT, Some(rule));
            let st = run(&mut e, &[order(A, &[req(SPOT, Side::Ask, 10, 10, tif)])]);
            assert_eq!(st, [want], "{total} {held_lots} {tif:?}");
        }
    }
}
