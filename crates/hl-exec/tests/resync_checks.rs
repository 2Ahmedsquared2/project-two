//! What `resync`, the snapshot load and the oid-hint count must refuse or
//! report, so that a book that drifted from native's is seen and not hidden.
#![allow(clippy::unwrap_used, missing_docs)]

use hl_exec::book::BookError;
use hl_exec::engine::{LoadError, ResyncError};
use hl_exec::{
    Asset, BookDiff, CancelReq, Capacity, Cloid, DiffKind, Engine, EngineConfig, ModifyReq, Oid,
    OrderRef, OrderReq, OrderStatus, Px, RestingOrder, Side, Sz, Tif, User, UserAction,
};
use proptest::prelude::*;

const CAP: Capacity = Capacity {
    orders: 256,
    levels_per_side: 16,
    actions_per_block: 16,
    events_per_block: 64,
};

fn user(n: u8) -> User {
    User([n; 20])
}

fn leg(asset: Asset, side: Side, px: u64, sz: u64) -> OrderReq {
    OrderReq {
        asset,
        side,
        px: Px(px),
        sz: Sz(sz),
        reduce_only: false,
        tif: Tif::Gtc,
        cloid: None,
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    }
}

fn place(e: &mut Engine, who: u8, o: OrderReq) -> OrderStatus {
    e.execute_block(
        1,
        &[UserAction::Order {
            user: user(who),
            orders: &[o],
        }],
    )
    .statuses[0]
}

/// Oid 0: user 1 bids 5 at 100 with cloid 7. Oid 1: user 2 bids 4 at 99.
fn engine() -> Engine {
    let mut e = Engine::new(&[0, 1], CAP, EngineConfig::default());
    let mut o = leg(0, Side::Bid, 100, 5);
    o.cloid = Some(Cloid(7));
    place(&mut e, 1, o);
    place(&mut e, 2, leg(0, Side::Bid, 99, 4));
    e.execute_block(2, &[]);
    e
}

type Row = (Asset, Oid, User, Option<Cloid>, Px, Sz, Side);

fn rows(e: &Engine) -> Vec<Row> {
    let mut v = Vec::new();
    for b in e.books() {
        for s in [Side::Bid, Side::Ask] {
            for p in b.levels(s).collect::<Vec<_>>() {
                v.extend(
                    b.queue(s, p)
                        .map(|n| (b.asset(), n.oid, n.user, n.cloid, n.px, n.sz, n.side)),
                );
            }
        }
    }
    v
}

/// A correct native diff for oid 0 of [`engine`].
fn diff(kind: DiffKind) -> BookDiff {
    BookDiff {
        asset: 0,
        user: user(1),
        oid: Oid(0),
        side: Side::Bid,
        px: Px(100),
        kind,
        cloid: None,
        prio: None,
    }
}

fn upd(orig: u64, new: u64) -> DiffKind {
    DiffKind::Update {
        orig: Sz(orig),
        new: Sz(new),
    }
}

/// A `New` that applies cleanly, to show what an error later on undoes.
fn fresh(asset: Asset, oid: u64) -> BookDiff {
    BookDiff {
        asset,
        user: user(3),
        oid: Oid(oid),
        side: Side::Ask,
        px: Px(200),
        kind: DiffKind::New {
            sz: Sz(1),
            insert_before: None,
        },
        cloid: Some(Cloid(9)),
        prio: None,
    }
}

fn resync_err(native: &[BookDiff]) -> Option<ResyncError> {
    engine().resync(native).err()
}

#[test]
fn update_whose_orig_is_not_the_resting_size_is_an_error() {
    let want = Some(ResyncError::Book(0, Oid(0), BookError::OrigMismatch));
    assert_eq!(resync_err(&[diff(upd(7, 3))]), want);
    // A full fill is checked too.
    assert_eq!(resync_err(&[diff(upd(7, 0)), diff(DiffKind::Remove)]), want);
    // The second update is compared with the size the first one left.
    assert_eq!(
        resync_err(&[diff(upd(5, 3)), diff(upd(5, 2))]),
        Some(ResyncError::Book(1, Oid(0), BookError::OrigMismatch))
    );
}

#[test]
fn update_or_remove_of_another_px_side_or_user_is_an_error() {
    for kind in [upd(5, 2), DiffKind::Remove] {
        let d = diff(kind);
        for (bad, why) in [
            (BookDiff { px: Px(777), ..d }, BookError::PxMismatch),
            (
                BookDiff {
                    side: Side::Ask,
                    ..d
                },
                BookError::SideMismatch,
            ),
            (BookDiff { user: user(9), ..d }, BookError::UserMismatch),
        ] {
            assert_eq!(
                resync_err(&[bad]),
                Some(ResyncError::Book(0, Oid(0), why)),
                "{kind:?}"
            );
        }
    }
}

#[test]
fn update_to_zero_of_an_order_that_does_not_rest_is_an_error() {
    let d = BookDiff {
        oid: Oid(55),
        ..diff(upd(5, 0))
    };
    assert_eq!(resync_err(&[d]), Some(ResyncError::UnknownOid(0, Oid(55))));
}

#[test]
fn update_to_zero_without_its_remove_is_an_error() {
    let want = |i| Some(ResyncError::FilledNotRemoved(i, Oid(0)));
    assert_eq!(resync_err(&[diff(upd(5, 0))]), want(0));
    assert_eq!(resync_err(&[diff(upd(5, 2)), diff(upd(2, 0))]), want(1));
    // Nothing but the remove may follow on that order.
    assert_eq!(resync_err(&[diff(upd(5, 0)), diff(upd(5, 2))]), want(0));
    // Not even when its remove comes after that.
    let refilled = [diff(upd(5, 0)), diff(upd(5, 2)), diff(DiffKind::Remove)];
    assert_eq!(resync_err(&refilled), want(0));
    // Two makers filled, one removed: the other one is named.
    let other = BookDiff {
        user: user(2),
        oid: Oid(1),
        px: Px(99),
        ..diff(upd(4, 0))
    };
    let native = [diff(upd(5, 0)), other, diff(DiffKind::Remove)];
    assert_eq!(
        resync_err(&native),
        Some(ResyncError::FilledNotRemoved(1, Oid(1)))
    );
}

/// Both shapes a full fill can have in native's stream still load: updates to
/// 0 with the removes after the whole run, and a bare remove.
#[test]
fn correct_native_full_fills_still_resync() {
    let other = |kind| BookDiff {
        user: user(2),
        oid: Oid(1),
        px: Px(99),
        ..diff(kind)
    };
    for native in [
        vec![
            diff(upd(5, 0)),
            other(upd(4, 0)),
            diff(DiffKind::Remove),
            other(DiffKind::Remove),
        ],
        vec![
            diff(upd(5, 3)),
            diff(upd(3, 0)),
            diff(DiffKind::Remove),
            other(DiffKind::Remove),
        ],
    ] {
        let mut e = engine();
        assert_eq!(e.resync(&native), Ok(()));
        assert_eq!(rows(&e), []);
        assert!(e.check_invariants());
    }
}

/// After an error nothing of `native` is applied and the block's own changes
/// are undone: the engine is where the block started.
#[test]
fn failed_resync_leaves_the_block_start() {
    let mut e = engine();
    let (start, start_oid) = (rows(&e), e.next_oid());
    // The engine's own block: fills oid 0, rests a new ask on asset 1.
    e.execute_block(
        3,
        &[UserAction::Order {
            user: user(4),
            orders: &[leg(0, Side::Ask, 100, 5), leg(1, Side::Ask, 300, 1)],
        }],
    );
    assert_ne!(rows(&e), start);
    // Good diffs (one moves oid 0 to the other book), then a bad one.
    let moved = BookDiff {
        user: user(1),
        ..fresh(1, 0)
    };
    let bad = BookDiff {
        user: user(2),
        oid: Oid(1),
        px: Px(99),
        ..diff(upd(3, 1))
    };
    let native = [
        fresh(0, 40),
        diff(upd(5, 2)),
        diff(DiffKind::Remove),
        moved,
        bad,
    ];
    assert_eq!(
        e.resync(&native),
        Err(ResyncError::Book(4, Oid(1), BookError::OrigMismatch))
    );
    assert_eq!(rows(&e), start);
    assert_eq!(e.next_oid(), start_oid);
    assert!(e.check_invariants());
    // The corrected diffs can be applied without a reload, and the cloid
    // index is back as well.
    let mut again = e.clone();
    assert_eq!(again.resync(&[fresh(0, 40)]), Ok(()));
    assert_eq!(again.next_oid(), Oid(41));
    let by_cloid = [CancelReq {
        asset: 0,
        target: OrderRef::Cloid(Cloid(7)),
    }];
    let cancel = UserAction::Cancel {
        user: user(1),
        cancels: &by_cloid,
    };
    assert_eq!(
        e.execute_block(4, &[cancel]).statuses,
        [OrderStatus::Cancelled]
    );
}

/// An oid the diffs move to another book and then remove there comes back too.
#[test]
fn failed_resync_restores_an_oid_that_left_both_books() {
    let mut e = engine();
    let (start, count) = (rows(&e), e.order_count());
    let there = BookDiff {
        user: user(1),
        ..fresh(1, 0)
    };
    let gone = BookDiff {
        kind: DiffKind::Remove,
        ..there
    };
    let bad = BookDiff { asset: 9, ..gone };
    assert_eq!(
        e.resync(&[diff(DiffKind::Remove), there, gone, bad]),
        Err(ResyncError::UnknownAsset(3, 9))
    );
    assert_eq!(rows(&e), start);
    assert_eq!(e.order_count(), count);
    assert!(e.check_invariants());
    assert_eq!(cancel(&mut e, 0, 1, 0), OrderStatus::Cancelled);
}

fn cancel(e: &mut Engine, asset: Asset, who: u8, oid: u64) -> OrderStatus {
    let target = OrderRef::Oid(Oid(oid));
    e.execute_block(
        5,
        &[UserAction::Cancel {
            user: user(who),
            cancels: &[CancelReq { asset, target }],
        }],
    )
    .statuses[0]
}

/// The user of an oid in the random test.
fn owner(oid: u64) -> u8 {
    u8::try_from(oid).unwrap() + 1
}

/// Oids 0 to 5: three bids on each asset, in one queue at 100.
fn two_queues() -> Engine {
    let mut e = Engine::new(&[0, 1], CAP, EngineConfig::default());
    for oid in 0..6u64 {
        let asset = Asset::from(oid >= 3);
        place(&mut e, owner(oid), leg(asset, Side::Bid, 100, 2));
    }
    e.execute_block(2, &[]);
    e
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Oids that leave a book, rest in either one and leave again, in any
    /// order: undoing the block gives back the same queues and an index that
    /// finds every order, after an error and after a resync that worked.
    #[test]
    fn undone_moves_between_books_restore_queues_and_index(
        steps in prop::collection::vec((0..8u64, 0..2u32, 99..101u64), 1..24),
        own in 0..6u64,
        resync_first in any::<bool>(),
    ) {
        let mut e = two_queues();
        let (start, start_oid) = (rows(&e), e.next_oid());
        // Where each oid rests now. A step takes it out, or rests it.
        let mut at: Vec<Option<(Asset, u64)>> =
            (0..8u64).map(|o| (o < 6).then_some((Asset::from(o >= 3), 100))).collect();
        let mut native = Vec::new();
        for (oid, asset, px) in steps {
            let here = &mut at[usize::try_from(oid).unwrap()];
            let (asset, px, kind) = if let Some((a, p)) = here.take() {
                (a, p, DiffKind::Remove)
            } else {
                *here = Some((asset, px));
                (asset, px, DiffKind::New { sz: Sz(1), insert_before: None })
            };
            native.push(BookDiff {
                asset,
                user: user(owner(oid)),
                oid: Oid(oid),
                side: Side::Bid,
                px: Px(px),
                kind,
                cloid: None,
                prio: None,
            });
        }
        // The engine's own block changes the books first.
        prop_assert_eq!(
            cancel(&mut e, Asset::from(own >= 3), owner(own), own),
            OrderStatus::Cancelled
        );
        if resync_first {
            prop_assert_eq!(e.resync(&native), Ok(()));
            prop_assert!(e.check_invariants());
        }
        let n = native.len();
        native.push(BookDiff { asset: 9, ..native[0] });
        prop_assert_eq!(e.resync(&native), Err(ResyncError::UnknownAsset(n, 9)));
        prop_assert!(e.check_invariants());
        prop_assert_eq!(rows(&e), start);
        prop_assert_eq!(e.next_oid(), start_oid);
        // The corrected diffs apply without a reload.
        native.pop();
        let mut again = e.clone();
        prop_assert_eq!(again.resync(&native), Ok(()));
        prop_assert!(again.check_invariants());
        prop_assert_eq!(again.order_count(), at.iter().flatten().count());
        for oid in 0..6u64 {
            prop_assert_eq!(
                cancel(&mut e, Asset::from(oid >= 3), owner(oid), oid),
                OrderStatus::Cancelled
            );
        }
        prop_assert_eq!(e.order_count(), 0);
    }
}

/// No oid is left after the largest one, as for a snapshot: the engine would
/// give every later order the oid that already rests.
#[test]
fn a_new_with_the_largest_oid_is_an_error() {
    let mut e = engine();
    let start = rows(&e);
    assert_eq!(
        e.resync(&[fresh(0, 40), fresh(1, u64::MAX)]),
        Err(ResyncError::NoOidLeft(1, Oid(u64::MAX)))
    );
    assert_eq!(rows(&e), start);
    assert_eq!(e.resync(&[fresh(1, u64::MAX - 1)]), Ok(()));
    assert_eq!(e.next_oid(), Oid(u64::MAX));
}

#[test]
fn snapshot_next_oid_at_or_below_a_resting_oid_is_an_error() {
    let load = |oids: &[u64], next: Option<u64>| {
        let orders = oids.iter().map(|&o| RestingOrder {
            asset: 0,
            user: user(1),
            oid: Oid(o),
            side: Side::Bid,
            px: Px(10),
            sz: Sz(1),
            cloid: None,
            t_ms: 0,
            prio: None,
            reduce_only: false,
        });
        Engine::from_l4_snapshot(&[0], orders, next.map(Oid), CAP, EngineConfig::default())
            .map(|e| e.next_oid())
    };
    let low = |next, resting| {
        Err(LoadError::NextOidTooLow {
            next: Oid(next),
            resting: Oid(resting),
        })
    };
    assert_eq!(load(&[50, 20], Some(50)), low(50, 50));
    assert_eq!(load(&[50, 20], Some(30)), low(30, 50));
    assert_eq!(load(&[0], Some(0)), low(0, 0));
    // No oid is left after the last one.
    assert_eq!(load(&[u64::MAX], None), low(u64::MAX, u64::MAX));
    assert_eq!(load(&[50, 20], Some(51)), Ok(Oid(51)));
    assert_eq!(load(&[50, 20], None), Ok(Oid(51)));
    assert_eq!(load(&[], Some(0)), Ok(Oid(0)));
}

/// An expired action takes no oid, so a hint on any of its legs means native
/// spent one that the engine did not.
#[test]
fn hints_on_an_expired_action_count_as_mismatches() {
    let hinted = |h: Option<u64>| OrderReq {
        oid_hint: h.map(Oid),
        ..leg(0, Side::Bid, 100, 1)
    };
    let orders = [hinted(Some(2)), hinted(None), hinted(Some(3))];
    let modifies = [ModifyReq {
        target: OrderRef::Oid(Oid(0)),
        order: hinted(Some(4)),
    }];
    let acts = [
        UserAction::Order {
            user: user(1),
            orders: &orders,
        },
        UserAction::Modify {
            user: user(1),
            modifies: &modifies,
        },
        UserAction::Order {
            user: user(1),
            orders: &orders[1..2],
        },
    ];
    let mut e = engine();
    let before = (rows(&e), e.next_oid());
    let out = e.execute_block_with_expiry(10, &acts, &[Some(5); 3]);
    assert!(out.responses.iter().all(|r| r.expired));
    assert_eq!(out.oid_mismatches, 3);
    assert_eq!(out.statuses.len(), 0);
    assert_eq!((rows(&e), e.next_oid()), before);
}
