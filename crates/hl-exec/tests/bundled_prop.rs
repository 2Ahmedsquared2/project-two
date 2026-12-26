//! Bundled execution against its definition: file-order execution of the
//! actions sorted stably by (bundle index, class).
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::{
    Asset, CancelReq, Capacity, Engine, EngineConfig, Oid, OrderRef, OrderReq, Px, Side, Sz, Tif,
    User, UserAction,
};
use proptest::prelude::*;

const A: Asset = 7;

fn engine() -> Engine {
    let cap = Capacity {
        orders: 4096,
        levels_per_side: 64,
        actions_per_block: 64,
        events_per_block: 1024,
    };
    Engine::from_l4_snapshot(&[A], [], Some(Oid(1)), cap, EngineConfig::default()).unwrap()
}

/// One action with its one leg.
#[derive(Clone, Debug)]
enum Act {
    Order(User, [OrderReq; 1]),
    Cancel(User, [CancelReq; 1]),
}

impl Act {
    fn typed(&self) -> UserAction<'_> {
        match self {
            Act::Order(user, orders) => UserAction::Order {
                user: *user,
                orders,
            },
            Act::Cancel(user, cancels) => UserAction::Cancel {
                user: *user,
                cancels,
            },
        }
    }

    /// Native's class: ALO orders, then cancels, then GTC and IOC orders.
    fn class(&self) -> u8 {
        match self {
            Act::Order(_, [o]) if o.tif == Tif::Alo => 0,
            Act::Cancel(..) => 1,
            Act::Order(..) => 2,
        }
    }
}

fn act() -> impl Strategy<Value = Act> {
    let user = || (0u8..3).prop_map(|u| User([u; 20]));
    let side = prop_oneof![Just(Side::Bid), Just(Side::Ask)];
    let tif = prop_oneof![Just(Tif::Alo), Just(Tif::Gtc), Just(Tif::Ioc)];
    let order = (user(), side, 95u64..106, 1u64..10, tif, 0u64..3).prop_map(
        |(user, side, px, sz, tif, priority)| {
            let leg = OrderReq {
                asset: A,
                side,
                px: Px(px),
                sz: Sz(sz),
                reduce_only: false,
                tif,
                cloid: None,
                priority,
                pre_reject: None,
                oid_hint: None,
            };
            Act::Order(user, [leg])
        },
    );
    let cancel = (user(), 1u64..60).prop_map(|(user, oid)| {
        let leg = CancelReq {
            asset: A,
            target: OrderRef::Oid(Oid(oid)),
        };
        Act::Cancel(user, [leg])
    });
    prop_oneof![4 => order, 1 => cancel]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]
    /// Oracle: bundled execution == file-order execution of the actions
    /// stably sorted by (bundle index, class), written without the engine's loop.
    #[test]
    fn bundled_equals_file_order_of_the_stable_sort(
        pre in prop::collection::vec(act(), 0..30),
        acts in prop::collection::vec(act(), 0..40),
        lens in prop::collection::vec(0u32..8, 0..10),
    ) {
        let n = acts.len();
        // Actions past the last bundle are one more bundle.
        let mut bundle_of = vec![lens.len(); n];
        let mut at = 0;
        for (j, &l) in lens.iter().enumerate() {
            let end = (at + usize::try_from(l).unwrap()).min(n);
            bundle_of[at..end].fill(j);
            at = end;
        }
        let mut perm: Vec<usize> = (0..n).collect();
        perm.sort_by_key(|&i| (bundle_of[i], acts[i].class()));
        let before: Vec<UserAction<'_>> = pre.iter().map(Act::typed).collect();
        let bundled: Vec<UserAction<'_>> = acts.iter().map(Act::typed).collect();
        let sorted: Vec<UserAction<'_>> = perm.iter().map(|&i| acts[i].typed()).collect();
        let none = vec![None; n];
        let (mut e1, mut e2) = (engine(), engine());
        e1.execute_block(0, &before);
        e2.execute_block(0, &before);
        let x = e1.execute_block_bundled(100, &bundled, &none, &lens).clone();
        let y = e2.execute_block_with_expiry(100, &sorted, &none).clone();
        prop_assert_eq!(&x.diffs, &y.diffs);
        prop_assert_eq!(&x.fills, &y.fills);
        prop_assert_eq!(&x.statuses, &y.statuses);
        for (k, &i) in perm.iter().enumerate() {
            prop_assert_eq!(&x.responses[i], &y.responses[k], "response {}", i);
        }
        prop_assert_eq!(e1.next_oid(), e2.next_oid());
    }
}
