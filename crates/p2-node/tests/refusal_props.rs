//! Properties of the order refusals: what is accepted is on the grid, and
//! neither extreme numbers nor a refusal does harm.
#![allow(clippy::unwrap_used)]

use hl_node_convert::node::{BookDiff, DiffKind, NodeSide};
use hl_node_convert::snapshot::{CoinBook, L4Snapshot, SnapshotOrder};
use p2_node::engine::{ActionResult, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine};
use proptest::prelude::*;
use serde_json::{json, Value};

/// Buys are A's and sells are B's, so no order ever meets its owner's.
const A: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn engine(px_decimals: u32, sz_decimals: u32) -> HlExecEngine {
    HlExecEngine::try_new(&[AssetGrid {
        asset: 0,
        coin: "C".into(),
        px_decimals,
        sz_decimals,
        usdc_quote: false,
    }])
    .unwrap()
}

fn run(e: &mut HlExecEngine, user: &str, action: &Value) -> (ActionResult, Vec<BookDiff>) {
    let ua = UserAction {
        action_type: action["type"].as_str().unwrap(),
        action,
        nonce: 1,
        user: Some(user),
        vault_address: None,
        expires_after: None,
        signature: None,
    };
    let mut out = e.execute_block(1_000_000_000, &[ua]);
    (out.results.remove(0), out.book_diffs)
}

fn leg(buy: bool, px: &str, sz: &str, tif: &str) -> Value {
    json!({"a":0,"b":buy,"p":px,"s":sz,"r":false,"t":{"limit":{"tif":tif}}})
}

fn order(leg: &Value) -> Value {
    json!({"type":"order","orders":[leg],"grouping":"na"})
}

/// The only status of an answer, when there is one.
fn status(r: &ActionResult) -> Option<&Value> {
    match r {
        ActionResult::Response(v) => v.pointer("/response/data/statuses/0"),
        ActionResult::Unsupported => None,
    }
}

/// `n` with the decimal point `scale` digits from the right.
fn text(n: u64, scale: usize) -> String {
    let digits = format!("{n:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    if fraction.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{fraction}")
    }
}

/// Digits after the point, trailing zeros not counted. Reads the text only.
fn decimals(s: &str) -> usize {
    s.split_once('.')
        .map_or(0, |(_, f)| f.trim_end_matches('0').len())
}

/// Digits from the first that is not 0 to the last that is not 0.
fn figures(s: &str) -> usize {
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    digits.trim_matches('0').len()
}

fn on_grid(px: &str, sz: &str, sz_decimals: usize) -> bool {
    let tick = decimals(px) <= 6 - sz_decimals && (decimals(px) == 0 || figures(px) <= 5);
    tick && figures(px) > 0 && decimals(sz) <= sz_decimals && figures(sz) > 0
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    /// No accepted order breaks tick or lot, by a rule that reads the texts
    /// and shares no code with the engine. The other way round too: an order
    /// that rests is accepted exactly when it is on the grid and worth $10.
    #[test]
    fn no_accepted_order_breaks_tick_or_lot(
        sz_decimals in 0..=5u32,
        (px, px_scale) in (0..2_000_000u64, 0..8usize),
        (sz, sz_scale) in (0..200_000u64, 0..7usize),
        path in 0..4u8,
    ) {
        let (p, s) = (text(px, px_scale), text(sz, sz_scale));
        let mut e = engine(6 - sz_decimals, sz_decimals);
        let action = match path {
            0 => order(&leg(true, &p, &s, "Alo")),
            1 => order(&leg(true, &p, &s, "Gtc")),
            2 => {
                let old = run(&mut e, A, &order(&leg(true, "10", "1000", "Alo")));
                prop_assert_eq!(old.1.len(), 1);
                json!({"type":"batchModify","modifies":[{"oid":0,"order":leg(true, &p, &s, "Alo")}]})
            }
            _ => {
                let maker = run(&mut e, B, &order(&leg(false, "1", "1000000", "Alo")));
                prop_assert_eq!(maker.1.len(), 1);
                order(&leg(true, &p, &s, "Ioc"))
            }
        };
        let (r, diffs) = run(&mut e, A, &action);
        let accepted = status(&r).is_some_and(|s| s.get("error").is_none());
        let good = on_grid(&p, &s, usize::try_from(sz_decimals).unwrap());
        prop_assert!(good || !accepted, "accepted {} {}", p, s);
        if path < 3 {
            let scale = u32::try_from(px_scale + sz_scale).unwrap();
            let ten = u128::from(px) * u128::from(sz) >= 10 * 10u128.pow(scale);
            // The order to be changed is the book's only bid, at 10: a price
            // more than 22 times lower may be out of native's price band, and
            // a modify there is not answered.
            let near = path != 2 || u128::from(px) * 22 >= 10 * 10u128.pow(u32::try_from(px_scale).unwrap());
            prop_assert_eq!(accepted, good && ten && near, "{} {} {:?}", p, s, r);
        }
        for d in &diffs {
            if let DiffKind::New { sz, .. } = &d.raw_book_diff {
                prop_assert!(on_grid(&d.px, sz, usize::try_from(sz_decimals).unwrap()));
            }
        }
    }
}

/// Integers at and near both ends, round ones, and any.
fn extreme() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0),
        Just(1),
        Just(u64::MAX),
        u64::MAX - 20..=u64::MAX,
        (1..100_000u64, 0..20u32).prop_map(|(m, k)| m.saturating_mul(10u64.saturating_pow(k))),
        any::<u64>(),
    ]
}

/// Our own book, built from the diffs alone.
#[derive(Default)]
struct Mirror(Vec<SnapshotOrder>);

impl Mirror {
    fn apply(&mut self, d: &BookDiff) {
        let at = self.0.iter().position(|o| o.oid == d.oid);
        match &d.raw_book_diff {
            DiffKind::New { sz, insert_before } => {
                assert_eq!((at, insert_before), (None, &None));
                self.0.push(SnapshotOrder {
                    coin: None,
                    user: d.user.clone(),
                    side: d.side.unwrap(),
                    limit_px: d.px.clone(),
                    sz: sz.clone(),
                    oid: d.oid,
                    is_trigger: false,
                    cloid: None,
                    timestamp_ms: None,
                    reduce_only: false,
                    priority: None,
                });
            }
            DiffKind::Update { new_sz, .. } => self.0[at.unwrap()].sz.clone_from(new_sz),
            DiffKind::Remove => {
                self.0.remove(at.unwrap());
            }
        }
    }

    /// The first place where the engine's book, queues included, is not ours.
    fn difference(&self, e: &HlExecEngine) -> Option<String> {
        let side = |s| self.0.iter().filter(|o| o.side == s).cloned().collect();
        let snap = L4Snapshot {
            height: 1,
            books: vec![CoinBook {
                coin: "C".into(),
                bids: side(NodeSide::Bid),
                asks: side(NodeSide::Ask),
            }],
        };
        e.end_check(&snap, Some(1)).difference
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Prices and sizes up to `u64::MAX` ticks and lots, up to 19 decimals,
    /// and reference prices of any length: nothing overflows or panics (the
    /// test build checks overflow). A refused order gives no diff, leaves the
    /// whole book as it was, and spends an oid only where native's does.
    #[test]
    fn extreme_numbers_do_no_harm_and_a_refusal_changes_nothing(
        px_decimals in 0..=19u32,
        sz_decimals in 0..=19u32,
        steps in prop::collection::vec(
            (0..12u8, any::<bool>(), extreme(), extreme(), 0..40usize), 1..40),
    ) {
        let mut e = engine(px_decimals, sz_decimals);
        let mut book = Mirror::default();
        let width = |d: u32| usize::try_from(d).unwrap();
        // The oid the next order takes, while the answers tell.
        let mut next = Some(0u64);
        for (kind, buy, px, sz, scale) in steps {
            let user = if buy { A } else { B };
            let (p, s) = (text(px, width(px_decimals)), text(sz, width(sz_decimals)));
            let action = match kind {
                0 => json!({"type":"SetGlobalAction","pxs":[["1", text(px, scale)]]}),
                1 => order(&leg(buy, &format!("{px}{p}"), &s, "Gtc")),
                2 => order(&leg(buy, &p, &format!("{sz}{s}"), "Ioc")),
                3 | 4 => {
                    let mine = book.0.iter().find(|o| o.user == user);
                    let tif = if kind == 3 { "Alo" } else { "Gtc" };
                    json!({"type":"batchModify","modifies":[
                        {"oid": mine.map_or(0, |o| o.oid), "order": leg(buy, &p, &s, tif)}]})
                }
                5 | 6 => order(&leg(buy, &p, &s, "Alo")),
                7 | 8 => order(&leg(buy, &p, &s, "Ioc")),
                _ => order(&leg(buy, &p, &s, "Gtc")),
            };
            let (r, diffs) = run(&mut e, user, &action);
            for d in &diffs {
                book.apply(d);
            }
            prop_assert_eq!(book.difference(&e), None, "after {}", action);
            let error = status(&r).and_then(|s| s.get("error")).and_then(Value::as_str);
            if let Some(text) = error {
                if action["type"] == "order" {
                    prop_assert_eq!(&diffs, &[], "{} {}", action, text);
                }
                let free = [
                    "Order has invalid",
                    "Price must be",
                    "Order has zero",
                    "Cannot modify",
                    "Order price cannot be",
                ];
                if !free.iter().any(|t| text.starts_with(t)) {
                    next = next.map(|n| n + 1);
                }
            } else if let Some(s) = status(&r) {
                let oid = s.pointer("/resting/oid").or_else(|| s.pointer("/filled/oid"));
                let oid = oid.and_then(Value::as_u64).unwrap();
                prop_assert_eq!(next.unwrap_or(oid), oid, "{}", action);
                next = Some(oid + 1);
            } else if kind != 0 {
                // Unsupported: some of these spend an oid.
                next = None;
            }
        }
    }
}
