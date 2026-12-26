//! Account tables: slot reuse, the per-block journal, freeing a flat
//! position, and overflow as an error. No rule reads these tables yet.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::account::{AccountCapacity, Accounts, AcctError, AcctMode, AssetIx, TokenIx, UserId};
use hl_exec::{
    Capacity, Engine, EngineConfig, ModifyReq, Oid, OrderRef, OrderReq, OrderStatus, Px, Side, Sz,
    Tif, User, UserAction,
};

fn accounts() -> Accounts {
    let cap = AccountCapacity {
        users: 8,
        positions: 8,
        spot_cells: 8,
    };
    Accounts::with_capacity(cap, 4, 64)
}

fn user(a: &mut Accounts, n: u8) -> UserId {
    a.user_id(User([n; 20])).unwrap()
}

#[test]
fn slot_is_reused_after_free() {
    let mut a = accounts();
    let (alice, bob) = (user(&mut a, 1), user(&mut a, 2));
    let s0 = a.open_position(alice, AssetIx(0)).unwrap();
    let s1 = a.open_position(alice, AssetIx(1)).unwrap();
    assert_ne!(s0, s1);
    assert_eq!(
        a.open_position(alice, AssetIx(0)),
        Ok(s0),
        "same key, same slot"
    );

    assert!(a.release_position(s0));
    assert_eq!(a.position_slot(alice, AssetIx(0)), None);
    assert!(a.position(s0).is_none());
    let left: Vec<u32> = a.positions_of(alice).map(|(s, _)| s).collect();
    assert_eq!(left, [s1]);

    let s2 = a.open_position(bob, AssetIx(0)).unwrap();
    assert_eq!(s2, s0, "the freed slot is handed out again");
    assert_eq!(a.position_count(), 2);

    let c0 = a.open_spot(alice, TokenIx(0)).unwrap();
    assert!(a.release_spot(c0));
    assert_eq!(a.open_spot(bob, TokenIx(7)), Ok(c0));
    assert!(a.check_invariants());
}

#[test]
fn cell_changed_twice_restores_first_value() {
    let mut a = accounts();
    let alice = user(&mut a, 1);
    let pos = a.open_position(alice, AssetIx(2)).unwrap();
    let cell = a.open_spot(alice, TokenIx(0)).unwrap();
    // Loaded before the first block: not journaled.
    a.add_usdc(alice, 100).unwrap();
    a.add_szi(pos, 5).unwrap();
    a.credit_spot(cell, 40).unwrap();
    a.asset_mut(AssetIx(2)).unwrap().mark_px = 1000;
    assert_eq!(a.journal_len(), 0);

    a.begin();
    assert_eq!(a.add_usdc(alice, 5), Ok(105));
    assert_eq!(a.add_usdc(alice, 7), Ok(112));
    a.add_szi(pos, -2).unwrap();
    a.add_szi(pos, -3).unwrap();
    a.credit_spot(cell, 1).unwrap();
    a.debit_spot(cell, 41).unwrap();
    a.asset_mut(AssetIx(2)).unwrap().mark_px = 1001;
    a.asset_mut(AssetIx(2)).unwrap().mark_px = 1002;
    assert_eq!(
        a.journal_len(),
        4,
        "one entry per cell, however often it changes"
    );

    a.undo();
    assert_eq!(a.user(alice).unwrap().perp_usdc, 100);
    assert_eq!(a.position(pos).unwrap().szi, 5);
    assert_eq!(a.spot(cell).unwrap().total, 40);
    assert_eq!(a.asset(AssetIx(2)).unwrap().mark_px, 1000);
    assert_eq!(a.journal_len(), 0);

    // A new block journals the same cells again.
    a.begin();
    a.add_usdc(alice, 1).unwrap();
    a.begin();
    a.add_usdc(alice, 1).unwrap();
    a.undo();
    assert_eq!(a.user(alice).unwrap().perp_usdc, 101);
}

#[test]
fn flat_position_without_resting_order_is_freed() {
    let mut a = accounts();
    let alice = user(&mut a, 1);
    let other = a.open_position(alice, AssetIx(1)).unwrap();
    let pos = a.open_position(alice, AssetIx(0)).unwrap();
    a.add_szi(pos, 5).unwrap();
    a.position_mut(pos).unwrap().open_bid = 3;
    a.add_szi(other, 1).unwrap();
    a.begin();

    assert!(!a.release_position(pos), "szi 5: kept");
    a.add_szi(pos, -5).unwrap();
    assert!(
        !a.release_position(pos),
        "flat, but an order still rests: kept"
    );
    a.position_mut(pos).unwrap().open_bid = 0;
    a.position_mut(pos).unwrap().leverage = 10;
    assert!(
        !a.release_position(pos),
        "a leverage setting of its own: kept"
    );
    a.position_mut(pos).unwrap().leverage = 0;
    assert!(a.release_position(pos), "flat and nothing resting: freed");
    assert_eq!(a.position_slot(alice, AssetIx(0)), None);
    assert_eq!(a.position_count(), 1);
    assert!(!a.release_position(pos), "already free");
    assert!(a.check_invariants());

    // The block is undone: the position is back in its slot, as it was.
    a.undo();
    assert_eq!(a.position_slot(alice, AssetIx(0)), Some(pos));
    let p = a.position(pos).unwrap();
    assert_eq!((p.szi, p.open_bid, p.leverage), (5, 3, 0));
    let mut mine: Vec<u32> = a.positions_of(alice).map(|(s, _)| s).collect();
    mine.sort_unstable();
    let mut want = [other, pos];
    want.sort_unstable();
    assert_eq!(mine, want);
    assert!(a.check_invariants());
}

#[test]
fn overflow_is_an_error_not_a_wrap() {
    let mut a = accounts();
    let alice = user(&mut a, 1);
    let pos = a.open_position(alice, AssetIx(0)).unwrap();
    let cell = a.open_spot(alice, TokenIx(0)).unwrap();

    a.add_usdc(alice, i64::MAX).unwrap();
    assert_eq!(a.add_usdc(alice, 1), Err(AcctError::Overflow));
    assert_eq!(a.user(alice).unwrap().perp_usdc, i64::MAX);

    a.add_szi(pos, i64::MIN).unwrap();
    assert_eq!(a.add_szi(pos, -1), Err(AcctError::Overflow));
    assert_eq!(a.position(pos).unwrap().szi, i64::MIN);

    a.credit_spot(cell, u64::MAX).unwrap();
    assert_eq!(a.credit_spot(cell, 1), Err(AcctError::Overflow));
    a.debit_spot(cell, u64::MAX).unwrap();
    assert_eq!(a.debit_spot(cell, 1), Err(AcctError::Overflow));
    assert_eq!(a.spot(cell).unwrap().total, 0);

    assert_eq!(a.add_usdc(UserId(99), 1), Err(AcctError::UnknownUser));
    assert_eq!(a.add_szi(99, 1), Err(AcctError::UnknownSlot));
    assert_eq!(
        a.open_position(UserId(99), AssetIx(0)),
        Err(AcctError::UnknownUser)
    );
}

#[test]
fn slots_freed_and_taken_in_a_block_come_back_in_order() {
    let mut a = accounts();
    let (alice, bob) = (user(&mut a, 1), user(&mut a, 2));
    let s0 = a.open_position(alice, AssetIx(0)).unwrap();
    let s1 = a.open_position(alice, AssetIx(1)).unwrap();
    a.begin();
    assert!(a.release_position(s0));
    assert!(a.release_position(s1));
    assert_eq!(a.open_position(bob, AssetIx(0)), Ok(s1));
    a.add_szi(s1, 9).unwrap();
    assert!(a.open_position(bob, AssetIx(3)).is_ok());
    assert!(a.open_position(bob, AssetIx(2)).is_ok());
    a.undo();
    assert_eq!(a.position_slot(alice, AssetIx(0)), Some(s0));
    assert_eq!(a.position_slot(alice, AssetIx(1)), Some(s1));
    assert_eq!(a.position(s1).unwrap().szi, 0);
    assert_eq!(a.positions_of(bob).count(), 0);
    assert_eq!(a.position_count(), 2);
    assert!(a.check_invariants());
    // The free list is as before: the next slot is a new one.
    assert_eq!(a.open_position(bob, AssetIx(0)), Ok(2));
}

#[test]
fn a_new_user_is_unknown_and_keeps_its_id() {
    let mut a = accounts();
    let alice = user(&mut a, 1);
    assert_eq!(user(&mut a, 1), alice);
    assert_eq!(a.lookup(&User([1; 20])), Some(alice));
    assert_eq!(a.lookup(&User([9; 20])), None);
    assert_eq!(a.user(alice).unwrap().mode, AcctMode::Unknown);
}

fn alo(px: u64) -> OrderReq {
    OrderReq {
        asset: 0,
        side: Side::Bid,
        px: Px(px),
        sz: Sz(1),
        reduce_only: false,
        tif: Tif::Alo,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

#[test]
fn engine_resync_undoes_account_cells_and_marks_users_unknown() {
    let mut e = Engine::from_l4_snapshot(
        &[0],
        [],
        Some(Oid(1)),
        Capacity::default(),
        EngineConfig::default(),
    )
    .unwrap();
    let alice = e.accounts_mut().user_id(User([1; 20])).unwrap();
    e.accounts_mut().user_mut(alice).unwrap().mode = AcctMode::Standard;
    e.accounts_mut().add_usdc(alice, 100).unwrap();

    let legs = [alo(10)];
    let acts = [UserAction::Order {
        user: User([1; 20]),
        orders: &legs,
    }];
    e.execute_block(1, &acts);
    e.accounts_mut().add_usdc(alice, 5).unwrap();
    e.accounts_mut().add_usdc(alice, 5).unwrap();
    e.resync(&[]).unwrap();
    assert_eq!(e.accounts().user(alice).unwrap().perp_usdc, 100);
    assert_eq!(e.order_count(), 0);

    e.resync_accounts(&[alice, UserId(77)]);
    assert_eq!(e.accounts().user(alice).unwrap().mode, AcctMode::Unknown);
    assert_eq!(e.accounts().user(alice).unwrap().perp_usdc, 100);

    // The next block starts a new journal: its changes stay.
    e.execute_block(2, &acts);
    e.accounts_mut().add_usdc(alice, 1).unwrap();
    e.execute_block(3, &[]);
    assert_eq!(e.accounts().user(alice).unwrap().perp_usdc, 101);
    assert!(e.check_invariants());
}

/// A modify takes its user's id from the order it replaces. That id must be
/// the user's own, also for an order a resync put back and in a clone.
#[test]
fn a_modified_order_keeps_its_owners_id_after_an_undo_and_in_a_clone() {
    let mut e = Engine::new(&[0], Capacity::default(), EngineConfig::default());
    e.set_next_oid(Oid(1));
    let legs = [alo(10)];
    let by = |n: u8| UserAction::Order {
        user: User([n; 20]),
        orders: &legs,
    };
    let moved = |oid: u64| ModifyReq {
        target: OrderRef::Oid(Oid(oid)),
        order: alo(11),
    };
    // User 2 has oid 2, rested between two orders of user 1.
    let second = [moved(2)];
    let modify = UserAction::Modify {
        user: User([2; 20]),
        modifies: &second,
    };
    e.execute_block(1, &[by(1), by(2), by(1), modify]);
    let ids = [1, 2].map(|n| e.accounts().lookup(&User([n; 20])));
    assert_eq!(ids, [Some(UserId(0)), Some(UserId(1))]);
    assert!(
        e.check_invariants(),
        "a resting order has another user's id"
    );
    let undone = e.outcome().diffs.clone();
    e.resync(&[]).unwrap();
    let mut other = e.clone();
    e.execute_block(2, &[by(1), by(3), by(2), by(2), modify]);
    assert!(e.check_invariants());
    // Native's diffs name the users again, first as they came.
    e.resync(&undone).unwrap();
    assert!(e.check_invariants());
    let again = [moved(4)];
    let modify = UserAction::Modify {
        user: User([2; 20]),
        modifies: &again,
    };
    let out = e.execute_block(3, &[by(1), modify]);
    assert!(matches!(out.statuses[1], OrderStatus::Placed { .. }));
    assert!(e.check_invariants());
    assert_eq!(e.accounts().user_count(), 3);
    // The clone gives its own next id to the next new address.
    other.execute_block(2, &[by(4), by(4), by(1)]);
    assert!(other.check_invariants());
    assert_eq!(other.accounts().lookup(&User([4; 20])), Some(UserId(2)));
}

// The tables are sized as rows times these. A field added by accident shows
// up here before it shows up as memory.
#[test]
fn row_sizes_are_pinned() {
    use hl_exec::account::{AssetInfo, AssetState, Position, SpotCell, UserAcct};
    use std::mem::size_of;
    let sizes = [
        size_of::<UserAcct>(),
        size_of::<Position>(),
        size_of::<SpotCell>(),
        size_of::<AssetState>(),
        size_of::<AssetInfo>(),
    ];
    assert_eq!(sizes, [56, 112, 32, 40, 200]);
}
