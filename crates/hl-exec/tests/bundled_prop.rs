//! Bundled execution against its definition: file-order execution of the actions
//! sorted stably by (bundle index, class). Written by the reviewer of PR 118,
//! who also saw it fail with the class order changed and with bundles ignored.
#![allow(unused, clippy::all, clippy::pedantic, missing_docs)]
#![allow(clippy::unwrap_used, clippy::as_conversions)]

use hl_book_ref as r;
use hl_exec::{
    Asset, BookDiff, CancelReq, Capacity, Cloid, DiffKind, Engine, EngineConfig, ModifyReq, Oid,
    OrderRef, OrderReq, OrderStatus, Px, RejectReason, Side, Sz, Tif, User, UserAction,
};
use proptest::prelude::*;

const A: Asset = 7;

fn user(u: u8) -> User {
    User([u; 20])
}

fn side(b: bool) -> Side {
    if b {
        Side::Bid
    } else {
        Side::Ask
    }
}

fn rside(s: Side) -> r::Side {
    match s {
        Side::Bid => r::Side::Bid,
        Side::Ask => r::Side::Ask,
    }
}

fn cap() -> Capacity {
    Capacity {
        orders: 4096,
        levels_per_side: 64,
        actions_per_block: 64,
        events_per_block: 1024,
    }
}

fn engine() -> Engine {
    Engine::from_l4_snapshot(&[A], [], Some(Oid(1)), cap(), EngineConfig::default()).unwrap()
}

/// Our book as the reference's plain snapshot.
fn req(bid: bool, px: u64, sz: u64, t: Tif, cloid: Option<Cloid>) -> OrderReq {
    OrderReq {
        asset: A,
        side: side(bid),
        px: Px(px),
        sz: Sz(sz),
        reduce_only: false,
        tif: t,
        cloid,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

#[derive(Clone, Debug)]
enum G {
    Ord {
        u: u8,
        bid: bool,
        px: u64,
        sz: u64,
        tif: u8,
        prio: u64,
    },
    Can {
        u: u8,
        oid: u64,
    },
}
fn g() -> impl Strategy<Value = G> {
    prop_oneof![
        4 => (0u8..3, any::<bool>(), 95u64..106, 1u64..10, 0u8..3, 0u64..3)
            .prop_map(|(u, bid, px, sz, tif, prio)| G::Ord { u, bid, px, sz, tif, prio }),
        1 => (0u8..3, 1u64..60).prop_map(|(u, oid)| G::Can { u, oid }),
    ]
}
fn class(g: &G) -> u8 {
    match g {
        G::Can { .. } => 1,
        G::Ord { tif, .. } => {
            if *tif == 0 {
                0
            } else {
                2
            }
        }
    }
}
enum Own {
    O(User, [OrderReq; 1]),
    C(User, [CancelReq; 1]),
}
fn own(x: &G) -> Own {
    match *x {
        G::Ord {
            u,
            bid,
            px,
            sz,
            tif: t,
            prio,
        } => {
            let mut r = req(bid, px, sz, tif(t).0, None);
            r.priority = prio;
            Own::O(user(u), [r])
        }
        G::Can { u, oid } => Own::C(
            user(u),
            [CancelReq {
                asset: A,
                target: OrderRef::Oid(Oid(oid)),
            }],
        ),
    }
}
fn ua(o: &Own) -> UserAction<'_> {
    match o {
        Own::O(u, l) => UserAction::Order {
            user: *u,
            orders: l,
        },
        Own::C(u, c) => UserAction::Cancel {
            user: *u,
            cancels: c,
        },
    }
}
fn tif(t: u8) -> (Tif, ()) {
    (
        match t {
            0 => Tif::Alo,
            1 => Tif::Gtc,
            _ => Tif::Ioc,
        },
        (),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]
    /// Oracle: bundled execution == file-order execution of the actions
    /// stably sorted by (bundle index, class), written without the engine's loop.
    #[test]
    fn bundled_equals_file_order_of_the_stable_sort(
        pre in prop::collection::vec(g(), 0..30),
        acts in prop::collection::vec(g(), 0..40),
        lens in prop::collection::vec(0u32..8, 0..10),
    ) {
        let n = acts.len();
        let mut bundle_of = vec![lens.len(); n];
        let mut at = 0usize;
        for (j, &l) in lens.iter().enumerate() {
            for i in at..(at + l as usize).min(n) { bundle_of[i] = j; }
            at = (at + l as usize).min(n);
        }
        if lens.is_empty() { bundle_of = vec![0; n]; }
        let mut perm: Vec<usize> = (0..n).collect();
        perm.sort_by_key(|&i| (bundle_of[i], class(&acts[i])));
        let pre_o: Vec<Own> = pre.iter().map(own).collect();
        let pre_a: Vec<UserAction<'_>> = pre_o.iter().map(ua).collect();
        let o1: Vec<Own> = acts.iter().map(own).collect();
        let a1: Vec<UserAction<'_>> = o1.iter().map(ua).collect();
        let o2: Vec<Own> = perm.iter().map(|&i| own(&acts[i])).collect();
        let a2: Vec<UserAction<'_>> = o2.iter().map(ua).collect();
        let none = vec![None; n];
        let (mut e1, mut e2) = (engine(), engine());
        e1.execute_block(0, &pre_a);
        e2.execute_block(0, &pre_a);
        let x = e1.execute_block_bundled(100, &a1, &none, &lens).clone();
        let y = e2.execute_block_with_expiry(100, &a2, &none).clone();
        prop_assert!(x.diffs == y.diffs, "diffs differ");
        prop_assert!(x.fills == y.fills, "fills differ");
        prop_assert!(x.statuses == y.statuses, "statuses differ");
        for (k, &i) in perm.iter().enumerate() {
            prop_assert!(x.responses[i] == y.responses[k], "response {} differs", i);
        }
        prop_assert_eq!(e1.next_oid(), e2.next_oid());
    }
}
