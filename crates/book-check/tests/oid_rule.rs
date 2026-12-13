//! Pins the oid-assignment rule that raw-action replay ASSUMES, so that a
//! change to the rule or to `golden/replay.jsonl` is a visible decision.
//!
//! The rule (`OidRule::OnePerAcceptedLeg`, applied in `Replayer::place_leg`):
//! one counter shared by all books starts at 1 and gives the next oid to every
//! limit leg handed to a book, in execution order (tx file order, then leg
//! array order), whether the leg then rests, fills, is dropped as an IOC
//! remainder or is rejected as a crossing ALO. The new leg of a modify takes a
//! fresh oid. A tx with an `error`, a cancel, a trigger leg and a leg rejected
//! before its book (tick/lot, unknown asset or tif) take none.
//!
//! This is an assumption, not Hyperliquid's known rule. `ACTION_ORDERING.md`
//! §5.2: "**UNVERIFIED** the exact assignment rule and what else consumes
//! oids"; it also records that real oids grew 3.4-3.5 % faster than the visible
//! legs, so the rule is known to be incomplete for real data. A green run here
//! says that the code and the hand-built vector agree, nothing about the venue.
//!
//! What the golden data can pin: `replay.jsonl` shows oids only for orders that
//! rest at the end of a block (1, 2, 3, 7, 8, 10, 11). Oids 4, 5, 6 and 9 are
//! pinned by the gaps they leave; 12 is the last and leaves no trace, so only
//! the hand-written table covers it. Trigger and rejected legs are not in the
//! vector; a synthetic case covers them. `golden/node/` cannot pin the rule: it
//! has no raw actions, and its oids are hand-picked inputs. The other users of
//! oids are out of scope: `hl-book-ref` is handed its oids, and `hl-exec` has
//! its own counter and tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use book_check::replay::{OidRule, ReplayConfig, Replayer};
use hl_book_ref::{Px, Side};
use hl_dataset::action::{self, Action, LimitTif, OrderKind, OrderWire};
use hl_dataset::{AssetMeta, Block, BookState, RawJson, Reader, Tx};

/// (height, user, oid) of every order leg of `golden/replay.jsonl` in file
/// order, written by hand from the table in `golden/README.md`.
const PINNED: [(u64, &str, Option<u64>); 13] = [
    (1, "0xb", Some(1)),
    (1, "0xa", Some(2)),
    (1, "0xc", Some(3)),
    (2, "0xa", Some(4)), // crossing ALO, rejected by the book
    (2, "0xa", None),    // errored tx
    (2, "0xc", Some(5)), // IOC, remainder dropped
    (3, "0xb", Some(6)),
    (3, "0xc", Some(7)),
    (4, "0xc", Some(8)),
    (5, "0xa", Some(9)),
    (5, "0xb", Some(10)),
    (5, "0xa", Some(11)), // new leg of a modify
    (6, "0xb", Some(12)), // IOC
];

/// What happened to a leg, as far as an oid rule could care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    ErroredTx,
    RejectedAlo,
    Ioc,
    Modify,
    /// Any other placed ALO or GTC leg.
    Plain,
}

struct Leg {
    height: u64,
    user: String,
    side: Side,
    px: u64,
    kind: Kind,
}

struct Golden {
    assets: Vec<AssetMeta>,
    txs: Vec<(u64, Tx)>,
    books: Vec<BookState>,
}

fn golden_text() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../golden/replay.jsonl");
    std::fs::read_to_string(path).unwrap()
}

fn load(text: &str) -> Golden {
    let reader = Reader::new(text.as_bytes()).unwrap();
    let assets = reader.header().assets.clone();
    let (mut txs, mut books) = (vec![], vec![]);
    for step in reader.steps() {
        let step = step.unwrap();
        let height = step.block.height;
        txs.extend(step.block.txs.into_iter().map(|t| (height, t)));
        books.extend(step.books);
    }
    Golden { assets, txs, books }
}

fn replay(assets: &[AssetMeta], txs: &[(u64, Tx)]) -> Replayer {
    let mut r = Replayer::new(assets, ReplayConfig::default());
    for (height, tx) in txs {
        r.apply_block(&Block {
            height: *height,
            time_ms: None,
            hash: None,
            proposer: None,
            txs: vec![tx.clone()],
            ops: vec![],
        });
    }
    r
}

fn tx(user: &str, action: &str) -> Tx {
    Tx {
        time_ms: None,
        user: user.to_owned(),
        hash: "0x00".to_owned(),
        error: None,
        action: RawJson::from_string(action.to_owned()).unwrap(),
    }
}

/// The oid the code gives the next accepted leg after `txs`, read off a probe
/// bid that rests alone at 1 tick.
fn next_oid(assets: &[AssetMeta], txs: &[(u64, Tx)]) -> u64 {
    let probe = r#"{"type":"order","orders":[{"a":0,"b":true,"p":"0.1","s":"1","r":false,"t":{"limit":{"tif":"Alo"}}}],"grouping":"na"}"#;
    let mut txs = txs.to_vec();
    txs.push((u64::MAX, tx("0xprobe", probe)));
    let level = replay(assets, &txs)
        .book(0)
        .unwrap()
        .level(Side::Bid, Px(1))
        .expect("the probe rests");
    assert_eq!(level.orders.len(), 1, "the probe is alone at its price");
    level.orders[0].0 .0
}

/// The order legs of the vector (one per tx; a cancel has none), each with the
/// oid the code gave it.
fn legs_and_code_oids(g: &Golden) -> (Vec<Leg>, Vec<Option<u64>>) {
    let (mut legs, mut oids) = (vec![], vec![]);
    for (i, (height, tx)) in g.txs.iter().enumerate() {
        let (before, after) = (&g.txs[..i], &g.txs[..=i]);
        let (first, next) = (next_oid(&g.assets, before), next_oid(&g.assets, after));
        let (wire, is_modify): (OrderWire, bool) = match action::parse(tx.action.get()).unwrap() {
            Action::Order { mut orders } => {
                assert_eq!(orders.len(), 1, "tx {i}: one leg per golden tx");
                (orders.remove(0), false)
            }
            Action::BatchModify { mut modifies } => {
                assert_eq!(modifies.len(), 1, "tx {i}: one leg per golden tx");
                (modifies.remove(0).order, true)
            }
            Action::CancelByCloid { .. } => {
                assert_eq!(first, next, "tx {i}: a cancel takes no oid");
                continue;
            }
            other => panic!("tx {i}: action the pin does not cover: {other:?}"),
        };
        let rejected = |txs: &[(u64, Tx)]| replay(&g.assets, txs).stats().legs_alo_rejected;
        let kind = if tx.error.is_some() {
            Kind::ErroredTx
        } else if rejected(after) > rejected(before) {
            Kind::RejectedAlo
        } else if is_modify {
            Kind::Modify
        } else if wire.t == OrderKind::Limit(LimitTif::Ioc) {
            Kind::Ioc
        } else {
            Kind::Plain
        };
        legs.push(Leg {
            height: *height,
            user: tx.user.clone(),
            side: if wire.b { Side::Bid } else { Side::Ask },
            px: g.assets[0].order_px_ticks(&wire.p).unwrap(),
            kind,
        });
        oids.push(match next - first {
            0 => None,
            1 => Some(first),
            n => panic!("tx {i}: one leg took {n} oids"),
        });
    }
    (legs, oids)
}

/// The rule written a second time, independently of the code: count from 1,
/// one oid per leg unless its tx errored. `flipped` inverts the treatment of
/// one kind of leg, which gives the rival rules.
fn assign(legs: &[Leg], flipped: Option<Kind>) -> Vec<Option<u64>> {
    let mut next = 1;
    legs.iter()
        .map(|l| {
            let takes = (l.kind != Kind::ErroredTx) != (flipped == Some(l.kind));
            takes.then(|| {
                next += 1;
                next - 1
            })
        })
        .collect()
}

/// Checks an assignment against the recorded books alone: an oid first seen
/// after block h must belong to a leg of block h on that side and price.
/// Returns the oids anchored this way.
fn anchor(g: &Golden, legs: &[Leg], oids: &[Option<u64>]) -> Result<BTreeSet<u64>, String> {
    let mut seen = BTreeSet::new();
    for book in &g.books {
        let BookState::L4(book) = book else {
            panic!("replay.jsonl records l4 books only");
        };
        for (side, levels) in [(Side::Bid, &book.bids), (Side::Ask, &book.asks)] {
            for (level, order) in levels
                .iter()
                .flat_map(|l| l.orders.iter().map(move |o| (l, o)))
            {
                let fits = legs.iter().zip(oids).any(|(l, oid)| {
                    *oid == Some(order.oid)
                        && (l.height, l.side, l.px) == (book.height, side, level.px_ticks)
                });
                if seen.insert(order.oid) && !fits {
                    return Err(format!(
                        "block {}: recorded oid {} ({side:?} {}) is not a leg the rule gave it to",
                        book.height, order.oid, level.px_ticks
                    ));
                }
            }
        }
    }
    Ok(seen)
}

#[test]
fn the_assumed_rule_the_code_and_the_golden_vector_agree_leg_by_leg() {
    // No wildcard: a new rule must be decided on here before this compiles.
    match ReplayConfig::default().oid_rule {
        OidRule::OnePerAcceptedLeg => {}
    }
    let g = load(&golden_text());
    let (legs, code) = legs_and_code_oids(&g);
    let by_code: Vec<_> = legs
        .iter()
        .zip(&code)
        .map(|(l, oid)| (l.height, l.user.as_str(), *oid))
        .collect();
    assert_eq!(by_code, PINNED, "the oid rule or the vector changed");
    assert_eq!(assign(&legs, None), code);
    assert_eq!(
        anchor(&g, &legs, &code),
        Ok(BTreeSet::from([1, 2, 3, 7, 8, 10, 11]))
    );
}

/// The pin is live: every rival rule contradicts the recorded books.
#[test]
fn the_golden_books_refute_every_rival_rule() {
    let g = load(&golden_text());
    let (legs, _) = legs_and_code_oids(&g);
    for kind in [
        Kind::ErroredTx,
        Kind::RejectedAlo,
        Kind::Ioc,
        Kind::Modify,
        Kind::Plain,
    ] {
        assert!(legs.iter().any(|l| l.kind == kind), "no {kind:?} leg");
        let rival = assign(&legs, Some(kind));
        assert!(anchor(&g, &legs, &rival).is_err(), "{kind:?}: {rival:?}");
    }
}

/// The pin is live: a changed vector fails, in its books or in its actions.
#[test]
fn a_perturbed_vector_is_caught() {
    let text = golden_text();

    let books = text.replace(r#""oid":7,"#, r#""oid":6,"#);
    assert_ne!(books, text);
    let g = load(&books);
    let (legs, code) = legs_and_code_oids(&g);
    let err = anchor(&g, &legs, &code).unwrap_err();
    assert!(err.starts_with("block 3: recorded oid 6"), "{err}");

    let actions = text.replace(r#""error":"Action already expired""#, r#""error":null"#);
    assert_ne!(actions, text);
    let (_, code) = legs_and_code_oids(&load(&actions));
    // The revived leg takes oid 5 and shifts every later one.
    assert_eq!(code, (1..=13).map(Some).collect::<Vec<_>>());
}

/// Synthetic, not golden: the vector has no leg that is refused before it
/// reaches a book.
#[test]
fn legs_that_never_reach_a_book_take_no_oid() {
    let g = load(&golden_text());
    let limit = r#"{"limit":{"tif":"Gtc"}}"#;
    for (name, asset, px, t) in [
        (
            "trigger",
            0,
            "99",
            r#"{"trigger":{"isMarket":true,"triggerPx":"99","tpsl":"sl"}}"#,
        ),
        ("off-tick price", 0, "99.05", limit),
        ("unknown asset", 7, "99", limit),
        ("unknown tif", 0, "99", r#"{"limit":{"tif":"Nope"}}"#),
    ] {
        let action = format!(
            r#"{{"type":"order","orders":[{{"a":{asset},"b":true,"p":"{px}","s":"1","r":false,"t":{t}}}],"grouping":"na"}}"#
        );
        assert_eq!(next_oid(&g.assets, &[(1, tx("0xa", &action))]), 1, "{name}");
    }
    let valid = format!(
        r#"{{"type":"order","orders":[{{"a":0,"b":true,"p":"99","s":"1","r":false,"t":{limit}}}],"grouping":"na"}}"#
    );
    assert_eq!(next_oid(&g.assets, &[(1, tx("0xa", &valid))]), 2);
}
