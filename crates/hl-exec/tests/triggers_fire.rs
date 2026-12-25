//! Trigger orders that fire: when an update of the mark reaches their price.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::hook::Rules;
use hl_exec::margin::{Margin, MarkInput, Mode, MARK_SCALE};
use hl_exec::{
    CancelReq, Capacity, DiffKind, Engine, EngineConfig, Fire, Oid, OrderRef, OrderReq, Px, Side,
    Sz, Tif, User, UserAction,
};

const HOLDER: User = User([1; 20]);
const MAKER: User = User([2; 20]);
const STRANGER: User = User([3; 20]);
const PERP: u32 = 7;
const STOP: Oid = Oid(10);

/// HOLDER is long 5, MAKER bids 3 at 99 and 9 at 98, asks 9 at 101; mark 100.
fn engine() -> Engine {
    let cap = Capacity {
        orders: 256,
        levels_per_side: 16,
        actions_per_block: 16,
        events_per_block: 64,
    };
    let mut e = Engine::new(&[PERP], cap, EngineConfig::default());
    e.set_next_oid(Oid(100));
    let mut m = Margin::new(vec![0]);
    m.add_asset(PERP, 0);
    m.set_asset(PERP, 100, 100, 20, false);
    for user in [HOLDER, MAKER, STRANGER] {
        let uid = e.accounts_mut().user_id(user).unwrap().0;
        m.add_user(uid, Mode::Standard);
        m.set_cash(uid, 0, 1_000_000);
    }
    *e.hook_mut() = Rules::with_margin(m);
    assert!(e.set_position(HOLDER, PERP, 5));
    e.set_positions_known(HOLDER, true);
    e.set_positions_known(MAKER, true);
    let quote = |side, px, sz| OrderReq {
        asset: PERP,
        side,
        px: Px(px),
        sz: Sz(sz),
        reduce_only: false,
        tif: Tif::Alo,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    };
    let quotes = [
        quote(Side::Bid, 99, 3),
        quote(Side::Bid, 98, 9),
        quote(Side::Ask, 101, 9),
    ];
    let out = e.execute_block(
        1_000,
        &[UserAction::Order {
            user: MAKER,
            orders: &quotes,
        }],
    );
    assert!(!out.has_unsupported);
    e
}

/// A stop loss: sells at 90 or better once the mark is at or under 95.
fn stop() -> Fire {
    Fire {
        px: Px(95),
        up: false,
        side: Side::Ask,
        limit: Px(90),
        sz: None,
        reduce_only: true,
        rests: false,
        parent: None,
        pair: None,
    }
}

fn wait(e: &mut Engine, user: User, oid: Oid, fire: Fire) {
    assert!(e.add_waiting(oid, user, PERP, None, true));
    assert!(e.set_fire(oid, fire));
}

/// One block with nothing but new prices; whether the engine had an answer.
fn price(e: &mut Engine, px: u64, others: Option<u64>) -> bool {
    let mut cands = [0; 8];
    let mut n = 1;
    cands[0] = u128::from(px) * MARK_SCALE;
    if let Some(o) = others {
        cands[1] = u128::from(o) * MARK_SCALE;
        n = 2;
    }
    let marks = [MarkInput {
        asset: PERP,
        cands,
        n,
        main: true,
        spot: 0,
    }];
    let out = e.execute_block(2_000, &[UserAction::ReferencePrices(&[], &marks)]);
    assert_eq!(out.has_unsupported, out.responses[0].unsupported);
    !out.has_unsupported
}

fn fills(e: &Engine) -> Vec<(u64, u64, u64)> {
    let f = e.outcome().fills.iter();
    f.map(|f| (f.taker.0, f.px.0, f.sz.0)).collect()
}

#[test]
fn it_waits_until_the_mark_reaches_its_price() {
    let mut e = engine();
    wait(&mut e, HOLDER, STOP, stop());
    assert!(price(&mut e, 96, None));
    assert_eq!((fills(&e), e.waiting_count()), (vec![], 1));
    // Reached is enough. The whole position goes, at the makers' prices.
    assert!(price(&mut e, 95, None));
    assert_eq!(fills(&e), [(10, 99, 3), (10, 98, 2)]);
    assert_eq!(e.waiting_count(), 0);
    assert_eq!(e.next_oid(), Oid(103), "it keeps its old oid");
}

#[test]
fn upwards_when_told_so() {
    let mut e = engine();
    let up = Fire {
        px: Px(105),
        up: true,
        ..stop()
    };
    wait(&mut e, HOLDER, STOP, up);
    assert!(price(&mut e, 104, None));
    assert_eq!(fills(&e), []);
    assert!(price(&mut e, 106, None));
    assert_eq!(fills(&e).len(), 2);
}

#[test]
fn its_size_and_its_limit_hold() {
    let mut e = engine();
    let f = Fire {
        sz: Some(Sz(4)),
        limit: Px(99),
        ..stop()
    };
    wait(&mut e, HOLDER, STOP, f);
    assert!(price(&mut e, 95, None));
    // One lot finds nothing at 99 any more, and is dropped.
    assert_eq!(fills(&e), [(10, 99, 3)]);
    assert!(!e.is_resting(STOP));

    let mut e = engine();
    let f = Fire {
        sz: Some(Sz(50)),
        ..stop()
    };
    wait(&mut e, HOLDER, STOP, f);
    assert!(price(&mut e, 95, None));
    let sold: u64 = fills(&e).iter().map(|f| f.2).sum();
    assert_eq!(sold, 5, "never more than the position");
}

#[test]
fn a_limit_order_rests_with_its_old_oid() {
    let mut e = engine();
    let f = Fire {
        limit: Px(100),
        rests: true,
        ..stop()
    };
    wait(&mut e, HOLDER, STOP, f);
    assert!(price(&mut e, 95, None));
    assert_eq!(fills(&e), []);
    let d = &e.outcome().diffs;
    assert!(matches!(
        (d.len(), d[0].oid, d[0].kind),
        (1, STOP, DiffKind::New { sz: Sz(5), .. })
    ));
}

#[test]
fn one_of_a_pair_takes_the_other_away() {
    let mut e = engine();
    let profit = Oid(11);
    wait(
        &mut e,
        HOLDER,
        STOP,
        Fire {
            pair: Some(profit),
            ..stop()
        },
    );
    let f = Fire {
        px: Px(120),
        up: true,
        pair: Some(STOP),
        ..stop()
    };
    wait(&mut e, HOLDER, profit, f);
    assert!(price(&mut e, 95, None));
    assert_eq!(e.waiting_count(), 0);
}

#[test]
fn native_fired_one_of_a_pair() {
    let mut e = engine();
    let f = Fire {
        pair: Some(Oid(11)),
        ..stop()
    };
    wait(&mut e, HOLDER, STOP, f);
    wait(
        &mut e,
        HOLDER,
        Oid(11),
        Fire {
            pair: Some(STOP),
            ..stop()
        },
    );
    assert!(!e.remove_fired(MAKER, STOP), "not theirs");
    assert!(e.remove_fired(HOLDER, STOP));
    assert_eq!(e.waiting_count(), 0);
}

#[test]
fn attached_to_a_resting_order_it_waits_on() {
    let mut e = engine();
    // The maker's first order, 100, rests.
    wait(
        &mut e,
        HOLDER,
        STOP,
        Fire {
            parent: Some(Oid(100)),
            ..stop()
        },
    );
    assert!(price(&mut e, 95, None));
    assert_eq!((fills(&e), e.waiting_count()), (vec![], 1));
}

#[test]
fn no_position_no_order() {
    let mut e = engine();
    assert!(e.set_position(HOLDER, PERP, 0));
    wait(&mut e, HOLDER, STOP, stop());
    assert!(price(&mut e, 95, None));
    assert_eq!(fills(&e), []);
}

#[test]
fn no_answer_where_the_records_do_not_decide() {
    // Positions not known.
    let mut e = engine();
    wait(&mut e, STRANGER, STOP, stop());
    assert!(!price(&mut e, 95, None));
    // The mark is not known.
    let mut e = engine();
    wait(&mut e, HOLDER, STOP, stop());
    e.hook_mut().margin_mut().unwrap().lose_track();
    assert!(price(&mut e, 96, None));
    assert!(!price(&mut e, 95, None));
    // The price sent is past the trigger, the middle with book and outside price is not.
    let mut e = engine();
    wait(&mut e, HOLDER, STOP, stop());
    assert!(!price(&mut e, 95, Some(97)));
    // Two in one market: which goes first is not known.
    let mut e = engine();
    wait(&mut e, HOLDER, STOP, stop());
    wait(&mut e, HOLDER, Oid(11), stop());
    assert!(!price(&mut e, 95, None));
    assert_eq!(fills(&e), []);
    // Not reduce-only and for the whole position, whatever that means.
    let mut e = engine();
    let f = Fire {
        reduce_only: false,
        sz: None,
        ..stop()
    };
    wait(&mut e, HOLDER, STOP, f);
    assert!(!price(&mut e, 95, None));
    // Attached to an order that rests no more: filled or cancelled.
    let mut e = engine();
    wait(
        &mut e,
        HOLDER,
        STOP,
        Fire {
            parent: Some(Oid(55)),
            ..stop()
        },
    );
    assert!(!price(&mut e, 95, None));
}

#[test]
fn a_correction_puts_it_back() {
    let mut e = engine();
    wait(&mut e, HOLDER, STOP, stop());
    assert!(price(&mut e, 95, None));
    e.resync(&[]).unwrap();
    assert_eq!(e.waiting_count(), 1);
    assert!(e.remove_waiting(HOLDER, None, OrderRef::Oid(STOP)));
    assert!(price(&mut e, 95, None));
    assert_eq!(fills(&e), [], "cancelled, it is gone for good");
}

/// HOLDER, long 5, sells `sz` to the maker's bids.
fn sell(e: &mut Engine, sz: u64) {
    let o = OrderReq {
        asset: PERP,
        side: Side::Ask,
        px: Px(98),
        sz: Sz(sz),
        reduce_only: false,
        tif: Tif::Ioc,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    };
    let (user, orders) = (HOLDER, &[o][..]);
    let out = e.execute_block(1_500, &[UserAction::Order { user, orders }]);
    assert!(!out.has_unsupported && !out.fills.is_empty());
}

#[test]
fn it_goes_with_the_position_it_closes() {
    // Sold in part it stays; to nothing or beyond it goes.
    for (sz, left) in [(4, 1), (5, 0), (7, 0)] {
        let mut e = engine();
        wait(&mut e, HOLDER, STOP, stop());
        sell(&mut e, sz);
        assert_eq!(e.waiting_count(), left, "sold {sz}");
        // A position opened later is not its own.
        assert!(e.set_position(HOLDER, PERP, 5));
        assert!(price(&mut e, 95, None));
        assert_eq!(fills(&e).is_empty(), left == 0, "sold {sz}");
    }
    // The same when native's fills say so.
    for (lots, left) in [(1, 1), (0, 0), (-1, 0)] {
        let mut e = engine();
        wait(&mut e, HOLDER, STOP, stop());
        assert!(e.set_position(HOLDER, PERP, lots));
        assert_eq!(e.waiting_count(), left, "now {lots}");
    }
}

#[test]
fn others_stay_when_a_position_closes() {
    let buys = Fire {
        side: Side::Bid,
        ..stop()
    };
    let opens = Fire {
        reduce_only: false,
        ..stop()
    };
    // Attached to an order that rests: the maker's first.
    let attached = Fire {
        parent: Some(Oid(100)),
        ..stop()
    };
    for (user, fire) in [
        (HOLDER, buys),
        (HOLDER, opens),
        (HOLDER, attached),
        (MAKER, stop()),
    ] {
        let mut e = engine();
        wait(&mut e, user, STOP, fire);
        assert!(e.set_position(HOLDER, PERP, 0));
        assert_eq!(e.waiting_count(), 1, "{fire:?}");
    }
}

#[test]
fn a_correction_brings_back_what_a_close_took() {
    let mut e = engine();
    wait(&mut e, HOLDER, STOP, stop());
    sell(&mut e, 5);
    assert_eq!(e.waiting_count(), 0);
    e.resync(&[]).unwrap();
    assert_eq!(e.waiting_count(), 1);
}

/// Native filled or rested 11 of the 33 that found no match with us, in that
/// very block, and never showed the other 22 again (blocks
/// 1232430001..=1232440000).
#[test]
fn a_correction_does_not_bring_back_what_found_no_match() {
    let mut e = engine();
    let pair = Some(Oid(11));
    let limit = Px(100);
    wait(
        &mut e,
        HOLDER,
        STOP,
        Fire {
            limit,
            pair,
            ..stop()
        },
    );
    let f = Fire {
        px: Px(120),
        up: true,
        pair: Some(STOP),
        ..stop()
    };
    wait(&mut e, HOLDER, Oid(11), f);
    assert!(price(&mut e, 95, None));
    assert_eq!((fills(&e), e.waiting_count()), (vec![], 0));
    e.resync(&[]).unwrap();
    assert_eq!(e.waiting_count(), 0);
    // Only that block's: another waits on.
    wait(&mut e, HOLDER, STOP, stop());
    assert!(price(&mut e, 95, None));
    e.resync(&[]).unwrap();
    assert_eq!(e.waiting_count(), 1);
}

#[test]
fn one_that_is_not_reduce_only_opens_a_position() {
    let opens = |sz| Fire {
        reduce_only: false,
        sz: Some(Sz(sz)),
        ..stop()
    };
    // HOLDER is long 5 and goes short; STRANGER has nothing.
    for (user, sz, left) in [(HOLDER, 6, -1), (STRANGER, 4, -4)] {
        let mut e = engine();
        e.set_positions_known(STRANGER, true);
        wait(&mut e, user, STOP, opens(sz));
        assert!(price(&mut e, 95, None));
        let sold: u64 = fills(&e).iter().map(|f| f.2).sum();
        assert_eq!(sold, sz);
        assert_eq!(e.position(user, PERP), Some(left));
    }
}

#[test]
fn without_margin_it_is_refused_and_gone() {
    let mut e = engine();
    let uid = e.accounts_mut().user_id(STRANGER).unwrap().0;
    e.hook_mut().margin_mut().unwrap().set_cash(uid, 0, 0);
    let f = Fire {
        reduce_only: false,
        sz: Some(Sz(4)),
        ..stop()
    };
    e.set_positions_known(STRANGER, true);
    wait(&mut e, STRANGER, STOP, f);
    assert!(price(&mut e, 95, None));
    assert_eq!((fills(&e), e.waiting_count()), (vec![], 0));
    e.resync(&[]).unwrap();
    assert_eq!(e.waiting_count(), 0);
}

#[test]
fn a_builder_dex_price_update_runs_after_the_cancels() {
    for (main, px) in [(true, 99), (false, 98)] {
        let mut e = engine();
        wait(&mut e, HOLDER, STOP, stop());
        let mut cands = [0; 8];
        cands[..3].fill(95 * MARK_SCALE);
        let marks = [MarkInput {
            asset: PERP,
            cands,
            n: 3,
            main,
            spot: 0,
        }];
        let best = [CancelReq {
            asset: PERP,
            target: OrderRef::Oid(Oid(100)),
        }];
        let block = [
            UserAction::ReferencePrices(&[], &marks),
            UserAction::Cancel {
                user: MAKER,
                cancels: &best,
            },
        ];
        let out = e.execute_block_bundled(2_000, &block, &[], &[2]);
        assert!(!out.has_unsupported);
        assert_eq!(fills(&e).first().map(|f| f.1), Some(px), "main dex: {main}");
    }
}
