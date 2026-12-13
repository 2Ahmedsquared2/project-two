//! The reader refuses records it would otherwise read as something else: an
//! unknown key (a misspelt `ops` used to mean "no ops"), and an `l2_book`
//! whose `depth` cannot describe its levels.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Cursor;

use hl_dataset::{
    AssetMeta, Block, BookState, Header, L2Book, L2Level, Reader, Writer, FORMAT_VERSION,
};

const HEADER: &str = r#"{"kind":"header","format_version":2,"chain":"m","first_height":1,"source":"s","assets":[{"asset_index":0,"name":"BTC","sz_decimals":5,"is_spot":false,"max_price_decimals":1}]}"#;
const BLOCK: &str = r#"{"kind":"block","height":1}"#;

/// Read a header followed by `lines`; the error text, or the number of steps.
fn read(lines: &[&str]) -> Result<usize, String> {
    let text = format!("{HEADER}\n{}\n", lines.join("\n"));
    let reader = Reader::new(Cursor::new(text)).map_err(|e| e.to_string())?;
    let steps: Result<Vec<_>, _> = reader.steps().collect();
    steps.map(|s| s.len()).map_err(|e| e.to_string())
}

/// `lines` must fail on the last one, naming `key` as an unknown field.
#[track_caller]
fn assert_unknown_key(lines: &[&str], key: &str) {
    let err = read(lines).expect_err(key);
    let line = format!("line {}: invalid record", lines.len() + 1);
    assert!(err.contains(&line), "{err}");
    assert!(err.contains(&format!("unknown field `{key}`")), "{err}");
}

#[test]
fn a_misspelt_block_key_is_an_error() {
    assert_unknown_key(
        &[
            r#"{"kind":"block","height":1,"opps":[{"asset":0,"op":"insert","oid":1,"side":"bid","px":1000,"sz":5}]}"#,
        ],
        "opps",
    );
    assert_unknown_key(&[r#"{"height":1,"tx":[],"kind":"block"}"#], "tx");
}

#[test]
fn a_misspelt_tx_key_is_an_error() {
    assert_unknown_key(
        &[
            r#"{"kind":"block","height":1,"txs":[{"user":"0x1","hash":"0x2","eror":"bad","action":{}}]}"#,
        ],
        "eror",
    );
    // `kind` is the record tag, not a key of the objects inside a record.
    assert_unknown_key(
        &[
            r#"{"kind":"block","height":1,"txs":[{"kind":"tx","user":"0x1","hash":"0x2","action":{}}]}"#,
        ],
        "kind",
    );
}

#[test]
fn an_unknown_op_key_is_an_error() {
    // An `insert` with a `before` would otherwise rest at the back of its level.
    for (op, key) in [
        (
            r#""op":"insert","oid":1,"side":"bid","px":1000,"sz":5,"before":7"#,
            "before",
        ),
        (
            r#""op":"insert_before","before":7,"order":{"oid":1,"side":"bid","px":1000,"sz":5,"x":1}"#,
            "x",
        ),
        (r#""op":"cancel","oid":1,"sz":5"#, "sz"),
        (r#""op":"resize","oid":1,"sz":5,"px":1000"#, "px"),
    ] {
        let line = format!(r#"{{"kind":"block","height":1,"ops":[{{"asset":0,{op}}}]}}"#);
        assert_unknown_key(&[&line], key);
    }
}

#[test]
fn a_misspelt_book_key_is_an_error() {
    for (line, key) in [
        (
            r#"{"kind":"l4_book","height":1,"asset":0,"time":5,"bids":[],"asks":[]}"#,
            "time",
        ),
        (
            r#"{"kind":"l4_book","height":1,"asset":0,"bids":[{"px_ticks":1000,"price":"1","orders":[]}],"asks":[]}"#,
            "price",
        ),
        (
            r#"{"kind":"l4_book","height":1,"asset":0,"bids":[{"px_ticks":1000,"orders":[{"oid":1,"sz_lots":5,"owner":"0x1"}]}],"asks":[]}"#,
            "owner",
        ),
        (
            r#"{"kind":"l2_book","height":1,"asset":0,"dept":1,"bids":[],"asks":[]}"#,
            "dept",
        ),
        (
            r#"{"kind":"l2_book","height":1,"asset":0,"bids":[{"px_ticks":1000,"sz_lots":5,"n":1,"size":"1"}],"asks":[]}"#,
            "size",
        ),
    ] {
        assert_unknown_key(&[BLOCK, line], key);
    }
}

#[test]
fn known_keys_are_read_wherever_the_kind_stands() {
    let action = r#"{"b": 1.50, "a":{"kind":"x"}, "unknown":[ ]}"#;
    let block = format!(
        r#"{{"height":1,"txs":[{{"time_ms":1,"user":"0x1","hash":"0x2","error":null,"action":{action}}}],"kind":"block","ops":[{{"op":"insert_before","before":7,"order":{{"oid":1,"side":"bid","px":1000,"sz":5}},"asset":0}}]}}"#
    );
    let text = format!("{HEADER}\n{block}\n");
    let steps: Vec<_> = Reader::new(Cursor::new(text))
        .unwrap()
        .steps()
        .collect::<Result<_, _>>()
        .unwrap();
    // The action stays byte for byte, whatever keys it holds.
    assert_eq!(steps[0].block.txs[0].action.get(), action);
    assert_eq!(steps[0].block.ops.len(), 1);
}

fn l2(depth: Option<u32>, bids: &[u64], asks: &[u64]) -> BookState {
    let levels = |pxs: &[u64]| {
        pxs.iter()
            .map(|&px_ticks| L2Level {
                px_ticks,
                sz_lots: 5,
                n: 1,
                px: None,
                sz: None,
            })
            .collect()
    };
    BookState::L2(L2Book {
        height: 1,
        asset: 0,
        time_ms: None,
        depth,
        bids: levels(bids),
        asks: levels(asks),
    })
}

/// The result of reading and of writing one `l2_book`.
fn both(book: &BookState) -> [Result<(), String>; 2] {
    let BookState::L2(b) = book else {
        unreachable!()
    };
    let body = serde_json::to_string(b).unwrap();
    let line = format!(r#"{{"kind":"l2_book",{}"#, &body[1..]);
    let header = Header {
        format_version: FORMAT_VERSION,
        chain: "m".to_owned(),
        first_height: 1,
        source: "s".to_owned(),
        assets: vec![AssetMeta::new(0, "BTC", 5, false).unwrap()],
        extra: std::collections::BTreeMap::default(),
    };
    let mut w = Writer::new(Vec::new(), &header).unwrap();
    w.write_block(&Block {
        height: 1,
        time_ms: None,
        hash: None,
        proposer: None,
        txs: vec![],
        ops: vec![],
    })
    .unwrap();
    [
        read(&[BLOCK, &line]).map(|_| ()),
        w.write_book(book).map_err(|e| e.to_string()),
    ]
}

#[test]
fn an_l2_book_of_depth_zero_is_an_error() {
    for r in both(&l2(Some(0), &[], &[])) {
        let err = r.unwrap_err();
        assert!(err.contains("depth 0"), "{err}");
    }
}

#[test]
fn an_l2_side_with_more_levels_than_its_depth_is_an_error() {
    for (book, side) in [
        (l2(Some(1), &[1000, 999], &[]), "bids"),
        (l2(Some(1), &[1000], &[1001, 1002]), "asks"),
    ] {
        for r in both(&book) {
            let err = r.unwrap_err();
            assert!(err.contains(&format!("{side} has 2 levels")), "{err}");
            assert!(err.contains("depth 1"), "{err}");
        }
    }
}

#[test]
fn an_l2_side_may_hold_up_to_its_depth() {
    for book in [
        l2(Some(2), &[1000, 999], &[1001]),
        l2(Some(1), &[], &[]),
        l2(None, &[1000, 999], &[]),
    ] {
        assert_eq!(both(&book), [Ok(()), Ok(())]);
    }
}
