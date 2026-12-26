//! The two books of an outcome match each other, one test per rule.
//!
//! A resting order of the partner coin at `q` acts in the taker's coin at
//! `ONE - q` on the opposite side. Rules and their evidence: recorded blocks
//! 1232430001..=1232440000 of our node (rule chosen on the first half, run
//! once on the second: 25,814 of 25,831 legs right) and Hyperliquid's docs
//! (HIP-4). Users here are made up. Prices are ticks with `ONE` = 100.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::account::UserId;
use hl_exec::checks::{load_orders, Cell, Market, Mode};
use hl_exec::{
    Asset, BookDiff, Capacity, DiffKind, Engine, EngineConfig, Fill, ModifyReq, Oid, OrderRef,
    OrderReq, OrderStatus, PairRule, Px, RejectReason, RestingOrder, Side, Sz, Tif, User,
    UserAction,
};

const YES: Asset = 100_000_010;
const NO: Asset = 100_000_011;
const ME: User = User([1; 20]);
const M1: User = User([2; 20]);
const M2: User = User([3; 20]);
const NEXT: u64 = 100;
const RULE: PairRule = PairRule {
    one: Px(100),
    min_value: 100,
};

fn rest(oid: u64, user: User, asset: Asset, side: Side, px: u64, sz: u64) -> RestingOrder {
    RestingOrder {
        asset,
        user,
        oid: Oid(oid),
        side,
        px: Px(px),
        sz: Sz(sz),
        cloid: None,
        t_ms: 0,
        prio: None,
        reduce_only: false,
    }
}

fn unpaired(orders: &[RestingOrder]) -> Engine {
    let cap = Capacity {
        orders: 64,
        levels_per_side: 16,
        actions_per_block: 16,
        events_per_block: 64,
    };
    let orders = orders.iter().copied();
    Engine::from_l4_snapshot(
        &[YES, NO],
        orders,
        Some(Oid(NEXT)),
        cap,
        EngineConfig::default(),
    )
    .unwrap()
}

fn engine(orders: &[RestingOrder]) -> Engine {
    let mut e = unpaired(orders);
    assert!(e.set_pair(YES, NO, RULE));
    e
}

fn leg(asset: Asset, side: Side, px: u64, sz: u64, tif: Tif) -> OrderReq {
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

fn place(e: &mut Engine, o: OrderReq) -> OrderStatus {
    let legs = [o];
    let action = UserAction::Order {
        user: ME,
        orders: &legs,
    };
    e.execute_block(1, &[action]).statuses[0]
}

/// (asset, oid, what) of the last block's diffs.
fn diffs(e: &Engine) -> Vec<(Asset, u64, DiffKind)> {
    let d = &e.outcome().diffs;
    d.iter().map(|d| (d.asset, d.oid.0, d.kind)).collect()
}

/// (maker oid, size, taker's price, maker's price) of the last block's fills.
fn fills(e: &Engine) -> Vec<(u64, u64, u64, u64)> {
    let f = &e.outcome().fills;
    f.iter()
        .map(|f| (f.maker.0, f.sz.0, f.px.0, f.maker_px.0))
        .collect()
}

fn upd(orig: u64, new: u64) -> DiffKind {
    DiffKind::Update {
        orig: Sz(orig),
        new: Sz(new),
    }
}

fn new(sz: u64) -> DiffKind {
    DiffKind::New {
        sz: Sz(sz),
        insert_before: None,
    }
}

fn filled(oid: u64, sz: u64, notional: u128, rested: u64) -> OrderStatus {
    OrderStatus::Placed {
        oid: Oid(oid),
        filled: Sz(sz),
        notional,
        rested: Sz(rested),
    }
}

const NO_MATCH: OrderStatus = OrderStatus::Rejected(RejectReason::IocNoMatch);
const PARTNER_CROSS: OrderStatus = OrderStatus::Rejected(RejectReason::AloWouldCrossPartner);

#[test]
fn an_engine_without_pairs_does_not_look_at_the_other_book() {
    let mut e = unpaired(&[rest(1, M1, NO, Side::Bid, 40, 5)]);
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Ioc)),
        NO_MATCH
    );
    assert_eq!(diffs(&e).len(), 0);
    let post_only = place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Alo));
    assert_eq!(post_only, filled(NEXT + 1, 0, 0, 3));
}

#[test]
fn a_buy_takes_a_partner_buy_when_the_prices_add_to_one_or_more() {
    let book = [rest(1, M1, NO, Side::Bid, 40, 5)];
    let mut e = engine(&book);
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 59, 3, Tif::Ioc)),
        NO_MATCH
    );
    assert_eq!(diffs(&e).len(), 0);
    // Equality crosses. The taker pays ONE - 40, the maker its own 40.
    let st = place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Ioc));
    assert_eq!(st, filled(NEXT + 1, 3, 180, 0));
    assert_eq!(diffs(&e), [(NO, 1, upd(5, 2))]);
    let f: Fill = e.outcome().fills[0];
    assert_eq!((f.asset, f.px, f.taker_side), (YES, Px(60), Side::Bid));
    assert_eq!((f.maker_asset, f.maker_px), (NO, Px(40)));
    assert_eq!(f.maker_side(), Side::Bid, "both buy");
    assert_eq!((f.taker, f.maker, f.sz), (Oid(NEXT + 1), Oid(1), Sz(3)));
    // One order, one oid, on whichever book it fills.
    assert_eq!(e.next_oid(), Oid(NEXT + 2));
    assert!(e.check_invariants());
}

#[test]
fn a_sell_takes_a_partner_sell_when_the_prices_add_to_one_or_less() {
    let book = [rest(1, M1, NO, Side::Ask, 40, 5)];
    let mut e = engine(&book);
    assert_eq!(
        place(&mut e, leg(YES, Side::Ask, 61, 3, Tif::Ioc)),
        NO_MATCH
    );
    let st = place(&mut e, leg(YES, Side::Ask, 60, 5, Tif::Ioc));
    assert_eq!(st, filled(NEXT + 1, 5, 300, 0));
    assert_eq!(diffs(&e), [(NO, 1, upd(5, 0)), (NO, 1, DiffKind::Remove)]);
    assert_eq!(e.outcome().fills[0].maker_side(), Side::Ask, "both sell");
    assert_eq!(e.book(NO).unwrap().order_count(), 0);
    assert!(e.check_invariants());
}

#[test]
fn a_partner_order_on_the_other_side_is_no_match() {
    // A resting sell of NO at 40 is a buy of YES at 60: nothing for a buyer.
    let mut e = engine(&[rest(1, M1, NO, Side::Ask, 40, 5)]);
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 99, 3, Tif::Ioc)),
        NO_MATCH
    );
}

#[test]
fn the_better_merged_price_goes_first_whichever_book_it_is_on() {
    // Own ask at 65, partner bid at 40 (a sell of YES at 60).
    let book = [
        rest(1, M1, YES, Side::Ask, 65, 5),
        rest(2, M2, NO, Side::Bid, 40, 5),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 70, 3, Tif::Ioc));
    assert_eq!(st, filled(NEXT, 3, 180, 0));
    assert_eq!(fills(&e), [(2, 3, 60, 40)]);
    // And the other way round: own bid at 62, partner ask at 40 (a buy at 60).
    let book = [
        rest(1, M1, YES, Side::Bid, 62, 5),
        rest(2, M2, NO, Side::Ask, 40, 5),
    ];
    let mut e = engine(&book);
    place(&mut e, leg(YES, Side::Ask, 50, 3, Tif::Ioc));
    assert_eq!(fills(&e), [(1, 3, 62, 62)]);
}

#[test]
fn at_one_merged_price_resting_sells_go_before_resting_buys() {
    // A buyer: the own book's asks are the sells.
    let book = [
        rest(1, M1, NO, Side::Bid, 40, 5),
        rest(2, M2, YES, Side::Ask, 60, 5),
    ];
    let mut e = engine(&book);
    place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Ioc));
    assert_eq!(fills(&e), [(2, 3, 60, 60)]);
    // A seller: the partner book's asks are the sells.
    let book = [
        rest(1, M1, YES, Side::Bid, 60, 5),
        rest(2, M2, NO, Side::Ask, 40, 5),
    ];
    let mut e = engine(&book);
    place(&mut e, leg(YES, Side::Ask, 60, 3, Tif::Ioc));
    assert_eq!(fills(&e), [(2, 3, 60, 40)]);
}

#[test]
fn inside_one_level_the_queue_decides() {
    let book = [
        rest(1, M1, NO, Side::Bid, 40, 4),
        rest(2, M2, NO, Side::Bid, 40, 4),
    ];
    let mut e = engine(&book);
    place(&mut e, leg(YES, Side::Bid, 60, 6, Tif::Ioc));
    assert_eq!(fills(&e), [(1, 4, 60, 40), (2, 2, 60, 40)]);
}

#[test]
fn partner_fills_are_written_first_then_own_fills() {
    // The own ask has the better price and is taken whole; the partner bid
    // gets the rest. Fills and diffs name the partner book first all the same.
    let book = [
        rest(1, M1, YES, Side::Ask, 55, 5),
        rest(2, M2, NO, Side::Bid, 40, 5),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 70, 7, Tif::Ioc));
    // What the partner book leaves goes to the own book with a second oid.
    assert_eq!(st, filled(NEXT + 1, 7, 5 * 55 + 2 * 60, 0));
    assert_eq!(e.next_oid(), Oid(NEXT + 2));
    assert!(e.outcome().fills.iter().all(|f| f.taker == Oid(NEXT + 1)));
    assert_eq!(fills(&e), [(2, 2, 60, 40), (1, 5, 55, 55)]);
    let want = [
        (NO, 2, upd(5, 3)),
        (YES, 1, upd(5, 0)),
        (YES, 1, DiffKind::Remove),
    ];
    assert_eq!(diffs(&e), want);
    assert!(e.check_invariants());
}

#[test]
fn each_book_writes_its_updates_then_the_removes_of_what_filled_whole() {
    let book = [
        rest(1, M1, NO, Side::Bid, 41, 2),
        rest(2, M2, NO, Side::Bid, 40, 2),
        rest(3, M1, YES, Side::Ask, 60, 2),
        rest(4, M2, YES, Side::Ask, 60, 9),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 7, Tif::Gtc));
    // 2 at 59 (partner), 2 and 1 at 60 (own asks first), nothing left for
    // the partner bid at 40.
    assert_eq!(st, filled(NEXT + 1, 5 + 2, 2 * 59 + 5 * 60, 0));
    assert_eq!(fills(&e), [(1, 2, 59, 41), (3, 2, 60, 60), (4, 3, 60, 60)]);
    let want = [
        (NO, 1, upd(2, 0)),
        (NO, 1, DiffKind::Remove),
        (YES, 3, upd(2, 0)),
        (YES, 4, upd(9, 6)),
        (YES, 3, DiffKind::Remove),
    ];
    assert_eq!(diffs(&e), want);
}

#[test]
fn what_a_gtc_order_does_not_fill_rests_under_the_oid_of_its_answer() {
    let book = [
        rest(1, M1, YES, Side::Ask, 55, 2),
        rest(2, M2, NO, Side::Bid, 40, 2),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 9, Tif::Gtc));
    assert_eq!(st, filled(NEXT + 1, 4, 2 * 55 + 2 * 60, 5));
    let want = [
        (NO, 2, upd(2, 0)),
        (NO, 2, DiffKind::Remove),
        (YES, 1, upd(2, 0)),
        (YES, 1, DiffKind::Remove),
        (YES, NEXT + 1, new(5)),
    ];
    assert_eq!(diffs(&e), want);
    assert_eq!(e.next_oid(), Oid(NEXT + 2));
    // With nothing to match it rests whole; an IOC order is refused.
    let st = place(&mut e, leg(YES, Side::Bid, 30, 9, Tif::Gtc));
    assert_eq!(st, filled(NEXT + 2, 0, 0, 9));
    assert!(e.check_invariants());
}

#[test]
fn an_order_the_partner_book_fills_in_part_spends_a_second_oid() {
    let book = [rest(1, M1, NO, Side::Bid, 40, 2)];
    for (tif, sz, answer, next, rested) in [
        // The own book adds nothing: the answer keeps the first.
        (Tif::Ioc, 5, NEXT, NEXT + 2, 0),
        (Tif::Gtc, 5, NEXT + 1, NEXT + 2, 3),
        (Tif::Ioc, 2, NEXT, NEXT + 1, 0),
    ] {
        let mut e = engine(&book);
        let st = place(&mut e, leg(YES, Side::Bid, 60, sz, tif));
        assert_eq!(st, filled(answer, 2, 2 * 60, rested), "{tif:?} {sz}");
        assert_eq!(e.next_oid(), Oid(next), "{tif:?} {sz}");
        assert!(e.outcome().fills.iter().all(|f| f.taker == Oid(answer)));
    }
    // Its own book alone: one oid, filled whole or not.
    let mut e = engine(&[rest(1, M1, YES, Side::Ask, 60, 2)]);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 5, Tif::Ioc));
    assert_eq!(st, filled(NEXT, 2, 2 * 60, 0));
    assert_eq!(e.next_oid(), Oid(NEXT + 1));
}

#[test]
fn a_post_only_order_that_a_partner_order_would_fill_is_refused_without_prices() {
    let mut e = engine(&[rest(1, M1, NO, Side::Bid, 40, 5)]);
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Alo)),
        PARTNER_CROSS
    );
    assert_eq!(diffs(&e).len(), 0);
    // The refused leg took its oid, as on any book.
    assert_eq!(e.next_oid(), Oid(NEXT + 1));
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 59, 3, Tif::Alo)),
        filled(NEXT + 1, 0, 0, 3)
    );
}

#[test]
fn a_refused_post_only_order_names_the_own_book_s_prices_when_it_would_fill_there_alone() {
    // Both books cross. The order's size, walked in priority order, ends in
    // the own book (ask at 58 before the partner bid at 40, a sell at 60).
    let book = [
        rest(1, M1, YES, Side::Bid, 50, 5),
        rest(2, M1, YES, Side::Ask, 58, 5),
        rest(3, M2, NO, Side::Bid, 40, 5),
    ];
    let mut e = engine(&book);
    let own = OrderStatus::Rejected(RejectReason::AloWouldCross {
        bid: Some(Px(50)),
        ask: Some(Px(58)),
    });
    assert_eq!(place(&mut e, leg(YES, Side::Bid, 60, 5, Tif::Alo)), own);
    // One lot more reaches the partner book.
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 60, 6, Tif::Alo)),
        PARTNER_CROSS
    );
    assert_eq!(diffs(&e).len(), 0);
}

#[test]
fn a_refusal_that_would_print_an_empty_side_of_the_own_book_has_no_answer() {
    // Two recorded legs print the empty side as 0: not enough for a rule.
    let mut e = engine(&[rest(1, M1, YES, Side::Ask, 58, 5)]);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 5, Tif::Alo));
    assert_eq!(st, OrderStatus::Unsupported);
    assert!(e.outcome().has_unsupported);
}

#[test]
fn a_post_only_order_that_meets_only_its_user_s_orders_takes_them_off_and_rests() {
    // In priority order: the own ask at 58, then the partner bid at 40.
    let book = [
        rest(1, ME, NO, Side::Bid, 40, 5),
        rest(2, ME, YES, Side::Ask, 58, 5),
        rest(3, ME, NO, Side::Bid, 30, 5),
        rest(4, M1, NO, Side::Bid, 39, 5),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Alo));
    assert_eq!(st, filled(NEXT, 0, 0, 3));
    let want = [
        (YES, 2, DiffKind::Remove),
        (NO, 1, DiffKind::Remove),
        (YES, NEXT, new(3)),
    ];
    assert_eq!(diffs(&e), want);
    assert_eq!(e.outcome().fills.len(), 0);
    assert!(e.check_invariants());
}

#[test]
fn a_post_only_order_that_meets_its_user_s_order_and_another_user_s_has_no_answer() {
    // Recorded once each way (own order kept, own order taken off).
    let book = [
        rest(1, ME, NO, Side::Bid, 40, 5),
        rest(2, M1, NO, Side::Bid, 40, 5),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Alo));
    assert_eq!(st, OrderStatus::Unsupported);
    assert_eq!(diffs(&e).len(), 0);
}

#[test]
fn a_taker_that_would_meet_its_user_s_order_has_no_answer() {
    for (asset, side, px) in [(NO, Side::Bid, 40), (YES, Side::Ask, 60)] {
        let book = [
            rest(1, ME, asset, side, px, 2),
            rest(2, M1, asset, side, px, 9),
        ];
        for tif in [Tif::Ioc, Tif::Gtc] {
            let mut e = engine(&book);
            let st = place(&mut e, leg(YES, Side::Bid, 60, 3, tif));
            assert_eq!(st, OrderStatus::Unsupported);
            assert_eq!(diffs(&e).len(), 0);
            assert_eq!(e.outcome().fills.len(), 0);
        }
    }
    // Filled before it gets there: the user's order is not met.
    let book = [
        rest(1, M1, NO, Side::Bid, 40, 9),
        rest(2, ME, NO, Side::Bid, 40, 2),
    ];
    let mut e = engine(&book);
    let st = place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Ioc));
    assert_eq!(st, filled(NEXT, 3, 180, 0));
}

#[test]
fn what_the_records_do_not_cover_has_no_answer() {
    let book = [rest(1, M1, NO, Side::Bid, 40, 5)];
    // Worth less than one unit of the quote token.
    let mut e = engine(&book);
    let small = place(&mut e, leg(YES, Side::Bid, 33, 3, Tif::Alo));
    assert_eq!(small, OrderStatus::Unsupported);
    // A price of ONE or more.
    let mut e = engine(&book);
    let high = place(&mut e, leg(YES, Side::Bid, 100, 3, Tif::Ioc));
    assert_eq!(high, OrderStatus::Unsupported);
    // Reduce-only.
    let mut e = engine(&book);
    let reduce = OrderReq {
        reduce_only: true,
        ..leg(YES, Side::Bid, 60, 3, Tif::Ioc)
    };
    assert_eq!(place(&mut e, reduce), OrderStatus::Unsupported);
    assert_eq!(diffs(&e).len(), 0);
}

fn modify(e: &mut Engine, target: u64, order: OrderReq) -> OrderStatus {
    let m = [ModifyReq {
        target: OrderRef::Oid(Oid(target)),
        order,
    }];
    let action = UserAction::Modify {
        user: ME,
        modifies: &m,
    };
    e.execute_block(1, &[action]).statuses[0]
}

#[test]
fn a_modify_takes_its_old_order_off_and_then_matches_both_books() {
    let book = [
        rest(1, ME, YES, Side::Bid, 30, 5),
        rest(2, M1, NO, Side::Bid, 40, 5),
    ];
    let mut e = engine(&book);
    let st = modify(&mut e, 1, leg(YES, Side::Bid, 60, 3, Tif::Gtc));
    assert_eq!(st, filled(NEXT, 3, 180, 0));
    assert_eq!(diffs(&e), [(YES, 1, DiffKind::Remove), (NO, 2, upd(5, 2))]);
    // A refused post-only order leaves the old order off the book.
    let mut e = engine(&book);
    let st = modify(&mut e, 1, leg(YES, Side::Bid, 60, 3, Tif::Alo));
    assert_eq!(st, PARTNER_CROSS);
    assert_eq!(diffs(&e), [(YES, 1, DiffKind::Remove)]);
    // The old order is no order of the user's to meet any more.
    let book = [rest(1, ME, YES, Side::Ask, 58, 5)];
    let mut e = engine(&book);
    let st = modify(&mut e, 1, leg(YES, Side::Bid, 60, 3, Tif::Alo));
    assert_eq!(st, filled(NEXT, 0, 0, 3));
    assert_eq!(diffs(&e), [(YES, 1, DiffKind::Remove), (YES, NEXT, new(3))]);
}

/// Tokens: 0 the quote, 8 the base of YES, 9 the base of NO, one wei a lot.
fn with_balances(book: &[RestingOrder]) -> (Engine, [UserId; 2]) {
    let mut e = engine(book);
    let me = e.accounts_mut().user_id(ME).unwrap();
    let m1 = e.accounts_mut().user_id(M1).unwrap();
    let spot = &mut e.accounts_mut().checks_mut().spot;
    spot.enable();
    for (b, base) in [(0, 8), (1, 9)] {
        let market = Market::Pair {
            base,
            quote: 0,
            base_wei: 1,
            outcome: true,
        };
        spot.set_market(b, market);
    }
    for u in [me, m1] {
        spot.track(u, Mode::Standard);
        spot.set_total(u, 0, 1000);
        spot.set_total(u, 8, 50);
        spot.set_total(u, 9, 50);
    }
    load_orders(&mut e);
    (e, [me, m1])
}

/// Without the bounds on fees not known yet, which have their own test.
fn cell(e: &Engine, u: UserId, token: u16) -> Cell {
    let Cell { total, hold, .. } = e.accounts().checks().spot.cell(u, token);
    held(total, hold)
}

fn held(total: i128, hold: i128) -> Cell {
    Cell {
        total,
        hold,
        ..Cell::default()
    }
}

fn cells(e: &Engine, u: UserId) -> [Cell; 3] {
    [cell(e, u, 0), cell(e, u, 8), cell(e, u, 9)]
}

fn free(total: i128) -> Cell {
    held(total, 0)
}

#[test]
fn a_partner_fill_moves_each_side_s_balance_in_its_own_market() {
    // Buy and buy: each pays its own price and gets its own token.
    let (mut e, [me, m1]) = with_balances(&[rest(1, M1, NO, Side::Bid, 40, 5)]);
    assert_eq!(cell(&e, m1, 0), held(1000, 200));
    let st = place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Ioc));
    assert_eq!(st, filled(NEXT, 3, 180, 0));
    assert_eq!(cells(&e, me), [free(1000 - 180), free(53), free(50)]);
    let left = held(1000 - 120, 80);
    assert_eq!(cells(&e, m1), [left, free(50), free(53)]);
    // Sell and sell: each gives its own token and is paid its own price.
    let (mut e, [me, m1]) = with_balances(&[rest(1, M1, NO, Side::Ask, 40, 5)]);
    place(&mut e, leg(YES, Side::Ask, 60, 3, Tif::Ioc));
    assert_eq!(cells(&e, me), [free(1180), free(47), free(50)]);
    let left = held(47, 2);
    assert_eq!(cells(&e, m1), [free(1120), free(50), left]);
}

#[test]
fn a_correction_puts_both_books_and_both_balances_back() {
    let book = [
        rest(1, M1, NO, Side::Bid, 40, 5),
        rest(2, M1, YES, Side::Ask, 55, 2),
    ];
    let (mut e, [me, m1]) = with_balances(&book);
    let before = [cells(&e, me), cells(&e, m1)];
    let st = place(&mut e, leg(YES, Side::Bid, 60, 9, Tif::Gtc));
    assert_eq!(st, filled(NEXT + 1, 7, 2 * 55 + 5 * 60, 2));
    assert_eq!(e.book(NO).unwrap().order_count(), 0);
    let none: [BookDiff; 0] = [];
    e.resync(&none).unwrap();
    // Native's block had no fills to give.
    e.accounts_mut().checks_mut().fills_learned();
    assert_eq!([cells(&e, me), cells(&e, m1)], before);
    let no = e.book(NO).unwrap();
    let back: Vec<(Oid, Sz)> = no.queue(Side::Bid, Px(40)).map(|n| (n.oid, n.sz)).collect();
    assert_eq!(back, [(Oid(1), Sz(5))]);
    let yes = e.book(YES).unwrap();
    assert_eq!(yes.level_total(Side::Ask, Px(55)), 2);
    assert_eq!(yes.order_count(), 1);
    assert_eq!(e.next_oid(), Oid(NEXT));
    assert!(e.check_invariants());
    // The same order again gives the same answer.
    let again = place(&mut e, leg(YES, Side::Bid, 60, 9, Tif::Gtc));
    assert_eq!(again, st);
}

#[test]
fn the_balance_rule_leaves_a_post_only_order_to_the_partner_book_s_refusal() {
    let (mut e, [me, _]) = with_balances(&[rest(1, M1, NO, Side::Bid, 40, 5)]);
    e.accounts_mut().checks_mut().spot.set_total(me, 0, 10);
    // Short of balance, and crossing only through the partner book: native
    // refuses for crossing first.
    assert_eq!(
        place(&mut e, leg(YES, Side::Bid, 60, 3, Tif::Alo)),
        PARTNER_CROSS
    );
    // Not crossing on either book: the balance refusal.
    let short = OrderStatus::Rejected(RejectReason::InsufficientSpotBalance);
    assert_eq!(place(&mut e, leg(YES, Side::Bid, 59, 3, Tif::Alo)), short);
}
