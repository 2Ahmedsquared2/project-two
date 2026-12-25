//! The margin refusal inside the engine: its place among the checks, what
//! it costs in oids, and that a correction undoes what a block did to it.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::hook::Rules;
use hl_exec::margin::{
    Change, IsoAnswer, IsoFigures, Margin, MarkInput, Mode, Pos, Purse, MARK_SCALE,
};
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
    // All 250 lots would need 1,250 of the 1,000: not refused, but cut, to a
    // size that is not sure.
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 250, Tif::Ioc)]);
    assert_eq!(st[0], OrderStatus::Unsupported);
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 200, Tif::Ioc)]);
    assert!(matches!(st[0], OrderStatus::Placed { .. }));
}

/// A buy under the mark needs what it needs at the mark: 202 lots 1,010 of the
/// 1,000, whatever rests on the other side.
#[test]
fn a_leg_that_matches_under_the_mark_is_covered_at_the_mark() {
    for (lots, sure) in [(202, false), (199, true)] {
        let mut e = engine();
        run(&mut e, POOR, &[req(Side::Ask, 110, 200, Tif::Alo)]);
        run(&mut e, RICH, &[req(Side::Ask, 99, 500, Tif::Alo)]);
        let st = run(&mut e, POOR, &[req(Side::Bid, 99, lots, Tif::Ioc)]);
        assert_eq!(st[0] != OrderStatus::Unsupported, sure, "{lots}: {st:?}");
    }
}

/// 200 lots need 1,000 at leverage 20 and 2,000 at 10.
#[test]
fn what_an_action_does_to_an_account_counts_from_its_place_in_the_block() {
    for (change, fits) in [
        (Change::Leverage(0, PERP, 10, true), false),
        (Change::Send(Some((0, Purse::Dex(0))), None, 1), false),
        (
            Change::Send(Some((1, Purse::Dex(0))), Some((0, Purse::Dex(0))), 1),
            true,
        ),
    ] {
        let mut e = engine();
        assert_eq!(e.accounts().lookup(&POOR).unwrap().0, 0);
        let rest = [req(Side::Bid, 100, 200, Tif::Gtc)];
        let order = |orders| UserAction::Order { user: POOR, orders };
        let moved = UserAction::Accounts {
            changes: std::slice::from_ref(&change),
            answered: true,
        };
        let out = e.execute_block(2, &[moved, order(&rest)]);
        assert!(!out.has_unsupported);
        let placed = matches!(out.statuses[0], OrderStatus::Placed { .. });
        assert_eq!(placed, fits, "{change:?}");
        // A correction takes the change back: it is booked again from what
        // native's block says.
        e.resync(&[]).unwrap();
        let out = e.execute_block(3, &[order(&rest)]);
        let placed = matches!(out.statuses[0], OrderStatus::Placed { .. });
        assert!(placed, "{change:?}");
    }
}

/// A transfer has what the orders of its bundle left, wherever it stands.
#[test]
fn a_transfer_runs_with_the_orders_that_take() {
    let mut e = engine();
    run(&mut e, RICH, &[req(Side::Ask, 100, 500, Tif::Alo)]);
    // 100 lots take 500 of the 1,000; 600 can not leave after them.
    let send = [Change::Send(Some((0, Purse::Dex(0))), None, 600)];
    let buy = [req(Side::Bid, 100, 100, Tif::Ioc)];
    let rest = [req(Side::Bid, 50, 100, Tif::Alo)];
    let order = |orders| UserAction::Order { user: POOR, orders };
    let moved = UserAction::Accounts {
        changes: &send,
        answered: true,
    };
    let acts = [order(&buy), moved, order(&rest)];
    // The resting order goes first and reserves 250 more.
    e.execute_block_bundled(2, &acts, &[None; 3], &[3]);
    let margin = e.hook_mut().margin_mut().unwrap();
    // At least 250 less, for a tenth of the position.
    assert_eq!(margin.sent(0, Purse::Dex(0), 600), Some((-250, 250)));
}

#[test]
fn an_action_without_an_answer_still_moves_the_account() {
    let mut e = engine();
    let changes = [Change::Lose(0)];
    let orders = [req(Side::Bid, 100, 1, Tif::Gtc)];
    let acts = [
        UserAction::Accounts {
            changes: &changes,
            answered: false,
        },
        UserAction::Order {
            user: POOR,
            orders: &orders,
        },
    ];
    let out = e.execute_block(1, &acts);
    assert!(out.responses[0].unsupported);
    assert_eq!(out.statuses[0], OrderStatus::Unsupported);
}

/// The mark is the middle of bid, ask and last trade: a trade native did not
/// have must not stay in it.
#[test]
fn a_correction_takes_back_the_last_trade_price() {
    let mut e = engine();
    let ask = [req(Side::Ask, 120, 1, Tif::Alo)];
    let bid = [req(Side::Bid, 80, 5, Tif::Alo)];
    let buy = [req(Side::Bid, 120, 1, Tif::Ioc)];
    run(&mut e, RICH, &bid);
    let order = |user, orders| UserAction::Order { user, orders };
    let out = e.execute_block(2, &[order(RICH, &ask), order(POOR, &buy)]);
    assert_eq!(out.fills.len(), 1);
    e.resync(&[]).unwrap();
    run(&mut e, RICH, &ask);
    // With no given price the mark is the book's own.
    let marks = [MarkInput {
        asset: PERP,
        cands: [0; 8],
        n: 0,
        main: false,
        spot: 0,
    }];
    e.execute_block(3, &[UserAction::ReferencePrices(&[], &marks)]);
    assert_eq!(e.hook().margin().map(|m| m.mark(PERP)), Some(100));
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
        spot: 0,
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

/// An order that matches at once passes the check with one lot, and is then
/// filled as far as the margin goes. The rest is dropped, also of a GTC order.
#[test]
fn a_taker_past_what_its_margin_covers_has_no_answer() {
    // 5 of margin a lot at the mark of 100, and what a price past it loses.
    for (asks, tif, covered) in [
        (vec![(100, 500)], Tif::Ioc, 200),
        (vec![(100, 500)], Tif::Gtc, 200),
        // 100 lots for 500, then 7 a lot.
        (vec![(100, 100), (102, 500)], Tif::Ioc, 171),
        // Below the mark there is no gain.
        (vec![(99, 500)], Tif::Ioc, 200),
    ] {
        for (sz, answered) in [(covered, true), (covered + 1, false)] {
            let mut e = engine();
            let legs: Vec<_> = asks
                .iter()
                .map(|&(px, sz)| req(Side::Ask, px, sz, Tif::Gtc))
                .collect();
            run(&mut e, RICH, &legs);
            let st = run(&mut e, POOR, &[req(Side::Bid, 102, sz, tif)])[0];
            if answered {
                let OrderStatus::Placed { filled, rested, .. } = st else {
                    panic!("{st:?}");
                };
                assert_eq!((filled, rested), (Sz(sz), Sz(0)), "{asks:?} {tif:?}");
            } else {
                assert_eq!(st, OrderStatus::Unsupported, "{asks:?} {tif:?}");
            }
        }
    }
}

/// The limit of a crossing order is not known where it stands against own
/// orders or an own position, or the account has portfolio margin.
#[test]
fn a_taker_whose_limit_is_not_known_has_no_answer() {
    let sell = |sz| [req(Side::Ask, 100, sz, Tif::Ioc)];
    let deep = [req(Side::Bid, 100, 1_000_000, Tif::Gtc)];
    let rich = || {
        let mut e = engine();
        let margin = e.hook_mut().margin_mut().unwrap();
        margin.set_cash(1, 0, 1_000_000_000);
        run(&mut e, RICH, &deep);
        e
    };
    let bids = |e: &mut Engine| {
        run(e, POOR, &[req(Side::Bid, 90, 200, Tif::Alo)]);
    };
    let long = |e: &mut Engine| {
        let one = Pos {
            s: 50,
            lev: 20,
            iso: false,
            iu: -5_000,
        };
        e.hook_mut()
            .margin_mut()
            .unwrap()
            .set_position(0, PERP, one);
    };
    let portfolio = |e: &mut Engine| {
        let margin = e.hook_mut().margin_mut().unwrap();
        margin.add_user(0, Mode::Portfolio);
        margin.set_cash(0, 0, 1_000);
    };
    let with: [&dyn Fn(&mut Engine); 3] = [&bids, &long, &portfolio];
    for (i, set) in with.into_iter().enumerate() {
        let mut e = rich();
        set(&mut e);
        let st = run(&mut e, POOR, &sell(100_000));
        assert_eq!(st[0], OrderStatus::Unsupported, "{i}");
        let mut e = rich();
        set(&mut e);
        let st = run(&mut e, POOR, &sell(50));
        assert!(matches!(st[0], OrderStatus::Placed { .. }), "{i} {st:?}");
    }
}

/// Its limit is far, but what it meets it can pay: 30 at 100, not at 60.
#[test]
fn a_taker_is_measured_at_the_prices_it_meets() {
    let mut e = engine();
    run(&mut e, RICH, &[req(Side::Bid, 100, 30, Tif::Gtc)]);
    run(&mut e, POOR, &[req(Side::Bid, 90, 200, Tif::Alo)]);
    let st = run(&mut e, POOR, &[req(Side::Ask, 60, 500, Tif::Ioc)]);
    let filled = |s: &OrderStatus| matches!(s, OrderStatus::Placed { filled: Sz(30), .. });
    assert!(filled(&st[0]), "{st:?}");
}

/// Whether the money came is not known, so neither is what the order may use.
#[test]
fn a_transfer_that_may_not_go_through_leaves_no_answer_behind_it() {
    let rest = [req(Side::Bid, 100, 300, Tif::Gtc)];
    let to = Some((0, Purse::Dex(0)));
    let order = UserAction::Order {
        user: POOR,
        orders: &rest,
    };
    for from in [None, Some((1, Purse::Spot(0))), Some((9, Purse::Dex(0)))] {
        let mut e = engine();
        let send = [Change::Send(from, to, 1_000)];
        let moved = UserAction::Accounts {
            changes: &send,
            answered: true,
        };
        let out = e.execute_block_bundled(2, &[moved, order], &[None; 2], &[1, 1]);
        assert_eq!(out.statuses[0], OrderStatus::Unsupported, "{from:?}");
        e.resync(&[]).unwrap();
        assert_eq!(run(&mut e, POOR, &rest)[0], REFUSED);
    }
}

/// The docs keep back a tenth of the positions; no recorded transfer shows it.
#[test]
fn a_transfer_out_of_a_tenth_of_the_position_is_in_doubt() {
    let mut e = engine();
    let margin = e.hook_mut().margin_mut().unwrap();
    let pos = Pos {
        s: 60,
        lev: 20,
        iso: false,
        iu: -6_000,
    };
    margin.set_position(0, PERP, pos);
    margin.act(&Change::Send(Some((0, Purse::Dex(0))), None, 1));
    let room = margin.sent(0, Purse::Dex(0), 1);
    // 1,000 less 300 of margin, and less 600.
    assert_eq!(room.map(|(least, most)| most - least), Some(300));
}

/// When the book runs out first, the rest of a GTC order rests as before.
#[test]
fn a_taker_the_book_cannot_fill_still_rests() {
    let mut e = engine();
    run(&mut e, RICH, &[req(Side::Ask, 100, 50, Tif::Gtc)]);
    let st = run(&mut e, POOR, &[req(Side::Bid, 100, 120, Tif::Gtc)]);
    assert!(matches!(
        st[0],
        OrderStatus::Placed {
            filled: Sz(50),
            rested: Sz(70),
            ..
        }
    ));
}

/// Values recorded on mainnet, but for the made-up ones marked so.
#[test]
fn an_isolated_margin_update_needs_free_margin_or_room() {
    let f = |s, lev, value, equity, free, reserved| IsoFigures {
        s,
        iso: true,
        lev,
        value,
        equity,
        free,
        reserved,
    };
    let long = f(312, 40, 191_012_640, 9_372_793, 19_995_130, 0);
    let short = f(-1_196, 11, 732_215_120, 72_816_552, 81_654_357, 0);
    let poor = f(86_385, 25, 14_753_694_150, 1_061_677_383, 169_865_596, 0);
    // Made up: the open orders hold what is missing.
    let orders = IsoFigures {
        reserved: 5_000,
        ..poor
    };
    let high = f(5_025, 20, 3_008_919_750, 196_335_130, 271_669_477_649, 0);
    for (figures, ntli, answer) in [
        (long, 3_000_000, Some(IsoAnswer::Accepted)),
        (short, -7_901_361, Some(IsoAnswer::NoReduction)),
        (poor, 169_870_000, Some(IsoAnswer::NoIncrease)),
        (orders, 169_870_000, None),
        // Below a tenth of the value: its own leverage counts.
        (high, -5_780_000, Some(IsoAnswer::Accepted)),
        // Made up: a millionth short is within the error of our mark.
        (f(1, 2, 1_000_000, 600_000, 0, 0), -100_001, None),
        (f(0, 2, 0, 0, 9, 0), 5, Some(IsoAnswer::Empty)),
        (IsoFigures { iso: false, ..long }, 3_000_000, None),
        (long, 0, None),
    ] {
        assert_eq!(figures.answer(ntli), answer, "{figures:?} {ntli}");
    }
}

/// A refused update moves nothing.
#[test]
fn a_refused_isolated_update_is_not_booked() {
    for (ntli, moved) in [(600, 600), (2_000, 0)] {
        let mut e = engine();
        let uid = e.accounts_mut().user_id(POOR).unwrap().0;
        let m = e.hook_mut().margin_mut().unwrap();
        m.set_position(
            uid,
            PERP,
            Pos {
                s: 10,
                lev: 20,
                iso: true,
                iu: -950,
            },
        );
        m.act(&Change::Isolated(uid, PERP, ntli));
        assert_eq!(m.position(uid, PERP).unwrap().iu, -950 + moved);
    }
}

/// A cross leverage is lowered only while what is free covers the position
/// at the new one.
#[test]
fn a_refused_lower_leverage_is_not_booked() {
    // An equity of 1,000; 100 lots at 100 need all of it at 10x.
    for (s, lev, room, booked) in [(100, 10, 0, 10), (100, 9, -111, 20), (0, 1, 1_000, 1)] {
        let mut e = engine();
        let uid = e.accounts_mut().user_id(POOR).unwrap().0;
        let m = e.hook_mut().margin_mut().unwrap();
        let long = Pos {
            s,
            lev: 20,
            iso: false,
            iu: 0,
        };
        m.set_position(uid, PERP, long);
        // The dex's cash is net of what the position cost.
        m.set_cash(uid, 0, 1_000 - i128::from(s) * 100);
        m.act(&Change::Leverage(uid, PERP, lev, true));
        assert_eq!(m.position(uid, PERP).unwrap().lev, booked, "{lev}");
        assert_eq!(m.lowered(uid, PERP, lev), Some(room), "{lev}");
        assert_eq!(m.lowered(uid, PERP, lev), None, "taken");
    }
}

/// An order that matches at once counts at the mark, not at its limit or the
/// price it fills at. Only the exact size of the position may be worth less.
#[test]
fn a_small_taker_is_refused_by_its_value_at_the_mark() {
    use hl_exec::MinValue;
    let small = OrderStatus::Rejected(RejectReason::MinValue);
    // The mark is 100, the bid 90: 10 lots are worth the minimum of 1,000.
    for (position, reduce_only, sz, answer) in [
        (0, false, 10, None),
        (0, false, 9, Some(small)),
        (5, false, 5, None),
        (5, false, 4, Some(small)),
        (5, false, 6, Some(small)),
        (5, true, 4, Some(small)),
        // Cut to the whole position.
        (5, true, 9, None),
    ] {
        let mut e = engine();
        run(&mut e, POOR, &[req(Side::Bid, 90, 100, Tif::Gtc)]);
        let rule = MinValue {
            limit: 1_000,
            limit_no_ref: 1_000,
            undecided_buy: None,
            undecided_sell: None,
        };
        e.set_min_value(PERP, Some(rule));
        assert!(e.set_position(RICH, PERP, position));
        e.set_positions_known(RICH, true);
        let leg = OrderReq {
            reduce_only,
            ..req(Side::Ask, 80, sz, Tif::Ioc)
        };
        let st = run(&mut e, RICH, &[leg]);
        match answer {
            Some(a) => assert_eq!(st[0], a, "{position} {reduce_only} {sz}"),
            None => assert!(matches!(st[0], OrderStatus::Placed { .. }), "{st:?}"),
        }
        assert_eq!(e.next_oid(), Oid(102));
    }
}

/// Native refuses a TWAP's slice that no margin is there for; it spends one
/// oid, unlike an action's leg. A slice has no minimum value.
#[test]
fn a_slice_without_margin_is_refused_for_one_oid() {
    let refused = OrderStatus::Rejected(RejectReason::InsufficientMargin);
    for (cash, sz, filled) in [(4, 10, None), (1_000, 10, Some(10)), (50, 30, Some(10))] {
        let mut e = engine();
        e.set_min_value(
            PERP,
            Some(hl_exec::MinValue {
                limit: 100_000,
                limit_no_ref: 100_000,
                undecided_buy: None,
                undecided_sell: None,
            }),
        );
        run(&mut e, RICH, &[req(Side::Ask, 100, 2_000, Tif::Gtc)]);
        let uid = e.accounts_mut().user_id(POOR).unwrap().0;
        e.hook_mut().margin_mut().unwrap().set_cash(uid, 0, cash);
        let order = req(Side::Bid, 103, sz, Tif::Ioc);
        let slice = UserAction::Slice {
            user: POOR,
            order: &order,
        };
        let out = e.execute_block(1, &[slice]);
        match (out.statuses[0], filled) {
            (OrderStatus::Placed { filled, .. }, Some(n)) => assert_eq!(filled, Sz(n)),
            (s, None) => assert_eq!(s, refused),
            (s, _) => panic!("{cash}: {s:?}"),
        }
        assert_eq!(e.next_oid(), Oid(102));
    }
}
