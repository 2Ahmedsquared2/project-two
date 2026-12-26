//! Zero allocation per block after warm-up: a steady-state mix of ALO
//! rests, crossing ALO rejects, GTC/IOC takers that fill and rest, cancels by
//! oid and cloid, modifies and self-trades, on a book that stays roughly the
//! same size. Measured with the workspace `hl-alloc-gate` (counts every heap
//! call on this thread).
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::account::AccountCapacity;
use hl_exec::{
    CancelReq, Capacity, Cloid, Engine, EngineConfig, ModifyReq, Oid, OrderRef, OrderReq, Px,
    RestingOrder, Side, Sz, Tif, User, UserAction,
};

fn req(side: Side, px: u64, sz: u64, tif: Tif, cloid: u128) -> OrderReq {
    OrderReq {
        asset: 0,
        side,
        px: Px(px),
        sz: Sz(sz),
        reduce_only: false,
        tif,
        cloid: Some(Cloid(cloid)),
        priority: 3,
        pre_reject: None,
        oid_hint: None,
    }
}

#[test]
fn execute_block_does_not_allocate_after_warmup() {
    let cap = Capacity {
        orders: 1 << 14,
        levels_per_side: 256,
        actions_per_block: 64,
        events_per_block: 4096,
    };
    let mut e =
        Engine::from_l4_snapshot(&[0], [], Some(Oid(1)), cap, EngineConfig::default()).unwrap();
    let mm = User([1; 20]);
    let taker = User([2; 20]);
    let mut legs: Vec<OrderReq> = Vec::with_capacity(64);
    let mut cancels: Vec<CancelReq> = Vec::with_capacity(64);
    let mut mods: Vec<ModifyReq> = Vec::with_capacity(8);
    let mut tk_legs: Vec<OrderReq> = Vec::with_capacity(8);
    hl_alloc_gate::assert_no_alloc_after_warmup("hl-exec execute_block", 200, 2000, |tick| {
        let t = u128::from(tick);
        let mid = 1000 + (tick % 7);
        legs.clear();
        cancels.clear();
        mods.clear();
        tk_legs.clear();
        for k in 0..10u64 {
            legs.push(req(
                Side::Bid,
                mid - 1 - k,
                5 + k,
                Tif::Alo,
                t * 100 + u128::from(k),
            ));
            legs.push(req(
                Side::Ask,
                mid + 1 + k,
                5 + k,
                Tif::Alo,
                t * 100 + 50 + u128::from(k),
            ));
        }
        legs.push(req(Side::Bid, mid + 3, 1, Tif::Alo, 0)); // likely crosses
                                                            // Cancel last tick's quotes by cloid, and a never-placed one.
        if tick > 0 {
            for k in 0..10u128 {
                cancels.push(CancelReq {
                    asset: 0,
                    target: OrderRef::Cloid(Cloid((t - 1) * 100 + k)),
                });
                cancels.push(CancelReq {
                    asset: 0,
                    target: OrderRef::Cloid(Cloid((t - 1) * 100 + 50 + k)),
                });
            }
            cancels.push(CancelReq {
                asset: 0,
                target: OrderRef::Oid(Oid(u64::MAX - 1)),
            });
        }
        mods.push(ModifyReq {
            target: OrderRef::Cloid(Cloid(t * 100 + 3)),
            order: req(Side::Bid, mid - 2, 7, Tif::Alo, t * 100 + 99),
        });
        tk_legs.push(req(Side::Bid, mid + 2, 12, Tif::Ioc, 1));
        tk_legs.push(req(Side::Ask, mid - 2, 9, Tif::Gtc, 2));
        tk_legs.push(req(Side::Bid, mid + 5, 3, Tif::Ioc, 3));
        let acts = [
            UserAction::Order {
                user: mm,
                orders: &legs,
            },
            UserAction::Modify {
                user: mm,
                modifies: &mods,
            },
            UserAction::Order {
                user: taker,
                orders: &tk_legs[..2],
            },
            UserAction::Order {
                user: mm,
                orders: &tk_legs[2..],
            }, // self-trade path
            UserAction::Cancel {
                user: mm,
                cancels: &cancels,
            },
            UserAction::Cancel {
                user: taker,
                cancels: &cancels[..cancels.len().min(1)],
            },
            UserAction::Noop,
        ];
        let out = e.execute_block(tick * 70, &acts);
        assert!(!out.has_unsupported);
        // Keep the resting book bounded: drop the taker's GTC rest, if any.
        if tick % 50 == 49 {
            assert!(e.check_invariants());
        }
    });
    assert!(e.check_invariants());
}

/// A block that writes account cells, takes and frees slots, and is then
/// undone by a resync allocates nothing.
#[test]
fn account_cells_written_and_undone_do_not_allocate_after_warmup() {
    use hl_exec::account::{AssetIx, TokenIx};

    let cap = Capacity {
        orders: 1 << 10,
        levels_per_side: 64,
        actions_per_block: 16,
        events_per_block: 256,
    };
    let mut e =
        Engine::from_l4_snapshot(&[0, 1], [], Some(Oid(1)), cap, EngineConfig::default()).unwrap();
    let mm = User([1; 20]);
    let ids: Vec<_> = (1..=8u8)
        .map(|n| e.accounts_mut().user_id(User([n; 20])).unwrap())
        .collect();
    let held: Vec<u32> = ids
        .iter()
        .map(|&u| e.accounts_mut().open_position(u, AssetIx(0)).unwrap())
        .collect();
    let mut legs: Vec<OrderReq> = Vec::with_capacity(4);
    hl_alloc_gate::assert_no_alloc_after_warmup("hl-exec account undo", 50, 500, |tick| {
        legs.clear();
        legs.push(req(Side::Bid, 990 - (tick % 5), 2, Tif::Alo, 1));
        let acts = [UserAction::Order {
            user: mm,
            orders: &legs,
        }];
        e.execute_block(tick * 70, &acts);
        let a = e.accounts_mut();
        for (&u, &slot) in ids.iter().zip(&held) {
            a.add_usdc(u, 3).unwrap();
            a.add_usdc(u, 4).unwrap();
            a.add_szi(slot, 1).unwrap();
            let fresh = a.open_position(u, AssetIx(1)).unwrap();
            a.add_szi(fresh, 2).unwrap();
            a.add_szi(fresh, -2).unwrap();
            if tick % 2 == 0 {
                assert!(a.release_position(fresh));
            }
            let cell = a.open_spot(u, TokenIx(3)).unwrap();
            a.credit_spot(cell, 10).unwrap();
        }
        a.asset_mut(AssetIx(1)).unwrap().mark_px = tick;
        e.resync(&[]).unwrap();
        e.resync_accounts(&ids);
    });
    assert!(e.check_invariants());
    assert_eq!(e.order_count(), 0);
    assert_eq!(e.accounts().position_count(), held.len());
    assert_eq!(e.accounts().spot_count(), 0);
    assert_eq!(e.accounts().user(ids[0]).unwrap().perp_usdc, 0);
}

/// Growing the user table takes milliseconds at mainnet's size, so a loaded
/// snapshot leaves room for as many new users as it holds.
#[test]
fn a_snapshot_leaves_room_for_as_many_new_users_as_it_holds() {
    fn address(n: u64) -> User {
        let mut a = [0u8; 20];
        a[..8].copy_from_slice(&n.to_be_bytes());
        User(a)
    }
    // At a power-of-two table's limit (7/8 full), where the next user grows it.
    const USERS: u64 = 1792;
    let config = EngineConfig {
        accounts: AccountCapacity {
            users: 16,
            ..AccountCapacity::default()
        },
        ..EngineConfig::default()
    };
    let orders = (0..USERS).map(|n| RestingOrder {
        asset: 0,
        user: address(n),
        oid: Oid(n),
        side: Side::Bid,
        px: Px(10),
        sz: Sz(1),
        cloid: None,
        t_ms: 0,
        prio: None,
        reduce_only: false,
    });
    let mut e = Engine::from_l4_snapshot(&[0], orders, None, Capacity::default(), config).unwrap();
    let mut n = USERS;
    hl_alloc_gate::assert_no_alloc_after_warmup("new users", 0, USERS, |_| {
        e.accounts_mut().user_id(address(n)).unwrap();
        n += 1;
    });
    assert_eq!(e.accounts().user_count(), 3584);
}
