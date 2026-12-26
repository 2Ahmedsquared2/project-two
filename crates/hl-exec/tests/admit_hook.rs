//! The place where account checks run: which legs reach it, what a refusal
//! costs, and in which order the checks and maker fills are seen.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::account::{AccountRules, Accounts, StateCheck, UserId};
use hl_exec::hook::{AccountHook, StateLeg};
use hl_exec::{
    BlockOutcome, BookDiff, Capacity, DiffKind, Engine, EngineConfig, Fill, ModifyReq, Oid,
    OrderRef, OrderReq, OrderStatus, Px, RejectReason, RestingOrder, Side, Sz, Tif, User,
    UserAction,
};

const A: User = User([1; 20]);
const B: User = User([2; 20]);
const C: User = User([3; 20]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Check(StateCheck, UserId, u32, Px),
    MakerFill(Oid, Sz),
}

/// Writes down every call; refuses at `refuse`.
#[derive(Clone, Debug, Default)]
struct Double {
    seen: Vec<Seen>,
    refuse: Option<StateCheck>,
}

impl AccountHook for Double {
    fn check(
        &mut self,
        check: StateCheck,
        leg: &StateLeg<'_>,
        _accounts: &Accounts,
    ) -> Result<(), OrderStatus> {
        self.seen
            .push(Seen::Check(check, leg.uid, leg.book, leg.order.px));
        if self.refuse == Some(check) {
            return Err(OrderStatus::Rejected(RejectReason::MinValue));
        }
        Ok(())
    }

    fn maker_filled(&mut self, fill: &Fill, _accounts: &mut Accounts) {
        self.seen.push(Seen::MakerFill(fill.maker, fill.sz));
    }
}

fn cap() -> Capacity {
    Capacity {
        orders: 256,
        levels_per_side: 16,
        actions_per_block: 16,
        events_per_block: 64,
    }
}

fn engine(refuse: Option<StateCheck>, rules: AccountRules) -> Engine<Double> {
    let config = EngineConfig {
        rules,
        ..EngineConfig::default()
    };
    let hook = Double {
        refuse,
        ..Double::default()
    };
    let mut e = Engine::with_hook(&[7, 9], cap(), config, hook);
    e.set_next_oid(Oid(100));
    e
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

/// Seen calls with the five checks of a leg folded into its first.
fn legs_and_fills(e: &Engine<Double>) -> Vec<Seen> {
    let first = AccountRules::default().check_order[0];
    let keep = |s: &&Seen| !matches!(s, Seen::Check(c, ..) if *c != first);
    e.hook().seen.iter().filter(keep).copied().collect()
}

#[test]
fn hook_runs_once_per_admitted_leg_and_once_per_maker_fill_in_book_order() {
    let mut e = engine(None, AccountRules::default());
    let makers = [
        req(9, Side::Ask, 50, 1, Tif::Alo),
        req(9, Side::Ask, 51, 2, Tif::Gtc),
        req(9, Side::Ask, 50, 3, Tif::Alo),
    ];
    let never_admitted = [
        req(9, Side::Ask, 60, 0, Tif::Gtc),
        req(9, Side::Ask, 0, 1, Tif::Gtc),
        OrderReq {
            pre_reject: Some(RejectReason::TickSize),
            ..req(9, Side::Ask, 61, 1, Tif::Gtc)
        },
        OrderReq {
            reduce_only: true,
            ..req(9, Side::Ask, 62, 1, Tif::Gtc)
        },
        req(9, Side::Ask, 63, 1, Tif::Other),
        req(8, Side::Ask, 64, 1, Tif::Gtc),
    ];
    let to_modify = [req(7, Side::Bid, 10, 1, Tif::Gtc)];
    // 100..=102 are the makers; the three unsupported legs take 103..=105 and
    // the three refused ones none.
    let modify = [ModifyReq {
        target: OrderRef::Oid(Oid(106)),
        order: req(7, Side::Bid, 11, 1, Tif::Alo),
    }];
    let take = [req(9, Side::Bid, 51, 5, Tif::Ioc)];
    e.execute_block(
        1,
        &[
            order(A, &makers),
            order(A, &never_admitted),
            order(B, &to_modify),
            UserAction::Modify {
                user: B,
                modifies: &modify,
            },
            order(C, &take),
        ],
    );
    let id = |u: User| e.accounts().lookup(&u).unwrap();
    let leg = |u: User, book: u32, px: u64| {
        Seen::Check(AccountRules::default().check_order[0], id(u), book, Px(px))
    };
    assert_eq!(
        legs_and_fills(&e),
        [
            leg(A, 1, 50),
            leg(A, 1, 51),
            leg(A, 1, 50),
            leg(B, 0, 10),
            leg(B, 0, 11),
            leg(C, 1, 51),
            Seen::MakerFill(Oid(100), Sz(1)),
            Seen::MakerFill(Oid(102), Sz(3)),
            Seen::MakerFill(Oid(101), Sz(1)),
        ]
    );
    assert!(e.check_invariants());
}

#[test]
fn each_taker_of_a_block_reports_only_its_own_maker_fills() {
    let mut e = engine(None, AccountRules::default());
    let makers = [
        req(9, Side::Ask, 50, 1, Tif::Alo),
        req(9, Side::Ask, 51, 2, Tif::Alo),
    ];
    let first = [req(9, Side::Bid, 50, 1, Tif::Ioc)];
    let second = [req(9, Side::Bid, 51, 2, Tif::Ioc)];
    let acts = [order(A, &makers), order(B, &first), order(C, &second)];
    e.execute_block(1, &acts);
    let seen = e.hook().seen.iter();
    let fills: Vec<_> = seen.filter(|s| matches!(s, Seen::MakerFill(..))).collect();
    assert_eq!(
        fills,
        [
            &Seen::MakerFill(Oid(100), Sz(1)),
            &Seen::MakerFill(Oid(101), Sz(2)),
        ]
    );
}

#[test]
fn state_refusal_still_takes_an_oid() {
    for (tif, px) in [(Tif::Gtc, 40), (Tif::Alo, 40), (Tif::Ioc, 50)] {
        let mut e = engine(Some(StateCheck::SpotBalance), AccountRules::default());
        let out = e
            .execute_block(2, &[order(B, &[req(9, Side::Bid, px, 1, tif)])])
            .clone();
        assert_eq!(
            out.statuses,
            [OrderStatus::Rejected(RejectReason::MinValue)],
            "{tif:?}"
        );
        assert_eq!(e.next_oid(), Oid(101), "{tif:?}");
        assert!(out.diffs.is_empty() && out.fills.is_empty(), "{tif:?}");
        assert_eq!(e.order_count(), 0, "{tif:?}");
    }
}

/// Native has cancelled the old order by the time a state check refuses the
/// new one (spot balance: 0 alive, 421 gone; see `Engine::modify`).
#[test]
fn state_refusal_of_a_modify_leaves_the_old_order_cancelled() {
    let mut e = engine(Some(StateCheck::ReduceOnly), AccountRules::default());
    let resting = BookDiff {
        asset: 7,
        user: B,
        oid: Oid(100),
        side: Side::Bid,
        px: Px(10),
        kind: DiffKind::New {
            sz: Sz(1),
            insert_before: None,
        },
        cloid: None,
        prio: Some(0),
    };
    e.execute_block(1, &[]);
    e.resync(&[resting]).unwrap();
    let modify = [ModifyReq {
        target: OrderRef::Oid(Oid(100)),
        order: req(7, Side::Bid, 11, 1, Tif::Gtc),
    }];
    let act = UserAction::Modify {
        user: B,
        modifies: &modify,
    };
    let out = e.execute_block(2, &[act]).clone();
    assert_eq!(
        out.statuses,
        [OrderStatus::Rejected(RejectReason::MinValue)]
    );
    let kinds: Vec<_> = out.diffs.iter().map(|d| d.kind).collect();
    assert_eq!(kinds, [DiffKind::Remove]);
    assert_eq!((e.order_count(), e.next_oid()), (0, Oid(102)));
}

#[test]
fn check_order_comes_from_account_rules() {
    let mut reversed = AccountRules::default().check_order;
    reversed.reverse();
    for check_order in [AccountRules::default().check_order, reversed] {
        let rules = AccountRules {
            check_order,
            ..AccountRules::default()
        };
        let checks = |refuse| {
            let mut e = engine(refuse, rules);
            e.execute_block(1, &[order(A, &[req(7, Side::Bid, 10, 1, Tif::Gtc)])]);
            let check = |s: &Seen| match *s {
                Seen::Check(c, ..) => Some(c),
                Seen::MakerFill(..) => None,
            };
            e.hook().seen.iter().filter_map(check).collect::<Vec<_>>()
        };
        assert_eq!(checks(None), check_order);
        // The first refusal ends it.
        assert_eq!(checks(Some(check_order[2])), check_order[..3]);
    }
}

/// Every way an order comes to rest leaves its owner's id on it.
#[test]
fn a_resting_order_carries_its_owners_id() {
    let snapshot = [RestingOrder {
        asset: 7,
        user: C,
        oid: Oid(5),
        side: Side::Bid,
        px: Px(10),
        sz: Sz(1),
        cloid: None,
        t_ms: 0,
        prio: None,
        reduce_only: false,
    }];
    let mut e =
        Engine::from_l4_snapshot(&[7, 9], snapshot, None, cap(), EngineConfig::default()).unwrap();
    assert!(e.accounts().lookup(&C).is_some());
    let alo_and_gtc = [
        req(9, Side::Ask, 50, 1, Tif::Alo),
        req(9, Side::Ask, 51, 1, Tif::Gtc),
    ];
    let out: BlockOutcome = e.execute_block(1, &[order(B, &alo_and_gtc)]).clone();
    assert_eq!(e.order_count(), 3);
    assert!(e.check_invariants());
    e.resync(&out.diffs).unwrap();
    assert_eq!(e.order_count(), 3);
    assert!(e.check_invariants());
}
