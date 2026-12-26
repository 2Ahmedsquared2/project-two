//! The hl-exec adapter on made-up blocks of four sizes: JSON actions in,
//! native-shaped answers and diffs out. For comparing two commits on one
//! machine. The sizes are actions per block in 10,000 mainnet blocks from
//! 1256340000 (idle: 5th percentile, expected: 50th, peak: 99.5th, burst: the
//! largest); the mix and the books are invented, so these times say nothing
//! about mainnet or about native.
//!
//! ```text
//! cargo bench -p p2-node --bench adapter
//! ```
#![allow(missing_docs, clippy::unwrap_used)]

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use p2_node::engine::{ActionResult, BlockOutcome, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use serde_json::{json, Value};

const LOADS: [(&str, u64); 4] = [
    ("idle", 2),
    ("expected", 272),
    ("peak", 2081),
    ("burst", 6715),
];
const ASSETS: u32 = 64;

fn run(e: &mut HlExecEngine, block: &[UserAction<'_>], bundles: &[u32]) -> BlockOutcome {
    e.execute_block_bundled(1_000_000_000, block, bundles)
}

fn leg(asset: u64, bid: bool, px: u64, sz: &str, tif: &str, cloid: u64) -> Value {
    json!({"a": asset, "b": bid, "p": px.to_string(), "s": sz, "r": false,
        "t": {"limit": {"tif": tif}}, "c": format!("{cloid:#034x}")})
}

/// Quote two orders, cancel them by cloid, take a little: the book is then
/// as it was, but for what was taken. Values are over native's $10 minimum,
/// and $20 for the taker, whose book has no reference price.
fn turn(k: u64) -> (String, [Value; 3]) {
    let asset = k % u64::from(ASSETS);
    let away = k % 20;
    let (bid, ask, take) = (3 * k + 1, 3 * k + 2, 3 * k + 3);
    let order = |legs: Value| json!({"type": "order", "orders": legs, "grouping": "na"});
    let quotes = json!([
        leg(asset, true, 999 - away, "0.02", "Alo", bid),
        leg(asset, false, 1001 + away, "0.02", "Alo", ask),
    ]);
    let cloid = |c: u64| json!({"asset": asset, "cloid": format!("{c:#034x}")});
    (
        format!("0x{:040x}", k % 512 + 1),
        [
            order(quotes),
            json!({"type": "cancelByCloid", "cancels": [cloid(bid), cloid(ask)]}),
            order(json!([leg(asset, true, 1200, "0.02", "Ioc", take)])),
        ],
    )
}

fn block(turns: &[(String, [Value; 3])]) -> Vec<UserAction<'_>> {
    let mut out = Vec::with_capacity(turns.len() * 3);
    for (user, actions) in turns {
        out.extend(actions.iter().map(|action| UserAction {
            action_type: action["type"].as_str().unwrap(),
            action,
            nonce: 1,
            user: Some(user),
            vault_address: None,
            expires_after: None,
            signature: None,
        }));
    }
    out
}

fn adapter(c: &mut Criterion) {
    let grids: Vec<AssetGrid> = (0..ASSETS)
        .map(|asset| AssetGrid {
            asset,
            coin: format!("C{asset}"),
            px_decimals: 1,
            sz_decimals: 3,
            usdc_quote: false,
        })
        .collect();
    let mut g = c.benchmark_group("adapter");
    for (name, n) in LOADS {
        let mut e = HlExecEngine::new(&grids);
        // One deep ask a book, never a taker's own.
        for a in 0..u64::from(ASSETS) {
            let deep = json!({"type": "order", "grouping": "na",
                "orders": [leg(a, false, 1100, "1000000000", "Gtc", u64::MAX - a)]});
            let maker = (
                format!("0x{:040x}", 0xffff),
                [deep.clone(), deep.clone(), deep],
            );
            run(&mut e, &block(std::slice::from_ref(&maker))[..1], &[1]);
        }
        let turns: Vec<_> = (0..n.div_ceil(3)).map(turn).collect();
        let actions = block(&turns);
        let bundles = vec![3; turns.len()];
        let first = format!("{:?}", run(&mut e, &actions, &bundles).results);
        assert!(!first.contains("error"), "a leg was refused");
        assert!(first.contains("resting") && first.contains("filled"));
        g.throughput(Throughput::Elements(u64::try_from(actions.len()).unwrap()));
        g.bench_function(name, |b| {
            b.iter(|| {
                let out = run(&mut e, black_box(&actions), &bundles);
                assert!(!out.results.contains(&ActionResult::Unsupported));
                out
            });
        });
    }
    g.finish();
}

criterion_group!(benches, adapter);
criterion_main!(benches);
