//! `execute_block_bundled` on made-up blocks of four sizes, for comparing two
//! commits of this crate on one machine. The sizes are actions per block in
//! 10,000 mainnet blocks from 1256340000 (idle: 5th percentile, expected:
//! 50th, peak: 99.5th, burst: the largest); the mix and the books are
//! invented, so these times say nothing about mainnet or about native.
//!
//! ```text
//! cargo bench -p hl-exec --bench block
//! ```
#![allow(missing_docs, clippy::unwrap_used)]

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use hl_exec::{
    CancelReq, Capacity, Cloid, Engine, EngineConfig, ModifyReq, Oid, OrderRef, OrderReq, Px, Side,
    Sz, Tif, User, UserAction,
};

const LOADS: [(&str, u64); 4] = [
    ("idle", 2),
    ("expected", 272),
    ("peak", 2081),
    ("burst", 6715),
];
const USERS: u64 = 512;
const ASSETS: u32 = 64;

/// One user's turn: quotes two orders, takes a little, cancels or moves them.
struct Turn {
    user: User,
    place: [OrderReq; 2],
    take: [OrderReq; 1],
    modify: [ModifyReq; 1],
    cancel: [CancelReq; 2],
}

/// Spread like real addresses: the high bytes differ.
fn user(n: u64) -> User {
    let mut a = [0u8; 20];
    let mix = (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    a[..8].copy_from_slice(&mix.to_be_bytes());
    a[12..].copy_from_slice(&mix.to_le_bytes());
    User(a)
}

fn turn(k: u64) -> Turn {
    let asset = u32::try_from(k * 7 % u64::from(ASSETS)).unwrap();
    let cloid = |n: u64| Cloid(u128::from(k) * 4 + u128::from(n));
    let order = |side, px, sz, tif, c| OrderReq {
        asset,
        side,
        px: Px(px),
        sz: Sz(sz),
        reduce_only: false,
        tif,
        cloid: Some(c),
        priority: 0,
        pre_reject: None,
        oid_hint: None,
    };
    let away = k % 20;
    let gone = |c| CancelReq {
        asset,
        target: OrderRef::Cloid(c),
    };
    Turn {
        user: user(k % USERS),
        place: [
            order(Side::Bid, 999 - away, 10, Tif::Alo, cloid(0)),
            order(Side::Ask, 1001 + away, 10, Tif::Alo, cloid(1)),
        ],
        take: [order(Side::Bid, 1200, 1, Tif::Ioc, cloid(3))],
        modify: [ModifyReq {
            target: OrderRef::Cloid(cloid(1)),
            order: order(Side::Ask, 1002 + away, 9, Tif::Alo, cloid(2)),
        }],
        cancel: [gone(cloid(0)), gone(cloid(2))],
    }
}

/// `n` actions; every order placed is cancelled in the block, so the books
/// stay the size `deep_books` gave them.
fn actions(turns: &[Turn], n: usize) -> Vec<UserAction<'_>> {
    turns
        .iter()
        .flat_map(|t| {
            let user = t.user;
            [
                UserAction::Order {
                    user,
                    orders: &t.place,
                },
                UserAction::Modify {
                    user,
                    modifies: &t.modify,
                },
                UserAction::Cancel {
                    user,
                    cancels: &t.cancel,
                },
                UserAction::Order {
                    user,
                    orders: &t.take,
                },
            ]
        })
        .take(n)
        .collect()
}

/// 200 orders a side in every book, large enough that no take empties one.
fn deep_books() -> Engine {
    let assets: Vec<u32> = (0..ASSETS).collect();
    let cap = Capacity {
        orders: 1 << 18,
        levels_per_side: 256,
        ..Capacity::default()
    };
    let mut e = Engine::new(&assets, cap, EngineConfig::default());
    e.set_next_oid(Oid(1));
    for k in 0..200u64 * u64::from(ASSETS) {
        let t = turn(k);
        let deep = t.place.map(|o| OrderReq {
            asset: u32::try_from(k % u64::from(ASSETS)).unwrap(),
            px: Px(if o.side == Side::Bid {
                o.px.0 - 100
            } else {
                o.px.0 + 100
            }),
            sz: Sz(1 << 40),
            cloid: None,
            ..o
        });
        e.execute_block(
            0,
            &[UserAction::Order {
                // Never a taker's own order: that would be removed, not filled.
                user: user(USERS + k % USERS),
                orders: &deep,
            }],
        );
    }
    e
}

fn block(c: &mut Criterion) {
    let mut g = c.benchmark_group("execute_block_bundled");
    for (name, n) in LOADS {
        // Whole turns only, so that each block cleans up after itself.
        let turns: Vec<Turn> = (0..n.div_ceil(4)).map(turn).collect();
        let acts = actions(&turns, turns.len() * 4);
        // One turn a bundle: a turn's cancels then follow its own orders.
        let bundles = vec![4u32; turns.len()];
        let mut e = deep_books();
        let resting = e.order_count();
        g.throughput(Throughput::Elements(u64::try_from(acts.len()).unwrap()));
        g.bench_function(name, |b| {
            b.iter(|| {
                let out = e.execute_block_bundled(1, black_box(&acts), &[], &bundles);
                assert!(!out.has_unsupported && !out.fills.is_empty());
            });
        });
        assert_eq!(e.order_count(), resting, "the books drifted");
    }
    g.finish();
}

criterion_group!(benches, block);
criterion_main!(benches);
