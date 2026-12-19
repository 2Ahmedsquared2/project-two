//! Decoder tests against a hand-written fixture in the `replica_cmds` shape
//! (Dwellir `StreamBlocks` "Full Block Spec"). Synthetic values; the real
//! capture test lives in `real_capture.rs` and runs when data is present.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use hl_block::{decode_block, parse_time_ns, BlockError, Outcome, Reader};

const FIXTURE: &str = include_str!("data/three_blocks.jsonl");

fn lines() -> Vec<&'static str> {
    FIXTURE.lines().collect()
}

#[test]
fn decodes_header_fields() {
    let b = decode_block(lines()[0]).unwrap();
    assert_eq!(b.round, 992_814_678);
    assert_eq!(b.parent_round, 992_814_677);
    assert_eq!(b.hardfork_version, 57);
    assert_eq!(b.hardfork_round, 990_500_929);
    assert_eq!(b.proposer, "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a");
    // 2025-09-08T06:41:57.997372546 = 1757313717 s (date -u -d ... +%s)
    assert_eq!(b.time_ns, 1_757_313_717_997_372_546);
}

#[test]
fn pairs_actions_with_responses() {
    let b = decode_block(lines()[0]).unwrap();
    assert_eq!(b.bundles.len(), 1);
    let bundle = &b.bundles[0];
    assert_eq!(bundle.actions.len(), 2);
    assert_eq!(bundle.actions[0].action_type, "order");
    assert_eq!(bundle.actions[0].nonce, 1_757_313_597_362);
    assert_eq!(bundle.actions[1].action_type, "cancel");
    assert!(bundle.actions[1].vault_address.is_some());
    assert_eq!(
        bundle.actions[0].user.as_deref(),
        Some("0xecececececececececececececececececececec")
    );
    assert!(
        matches!(bundle.actions[0].outcome, Outcome::Ok { ref response_type, .. } if response_type == "order")
    );
}

#[test]
fn empty_block_and_err_response() {
    let b = decode_block(lines()[1]).unwrap();
    assert_eq!(b.bundles.len(), 0);
    let b = decode_block(lines()[2]).unwrap();
    let a = &b.bundles[0].actions[0];
    assert_eq!(a.action_type, "brandNewAction");
    assert_eq!(a.expires_after, Some(1_757_313_718_705));
    assert!(matches!(a.outcome, Outcome::Err(ref s) if s.starts_with("User or API Wallet")));
}

#[test]
fn unknown_envelope_field_is_an_error() {
    let bad = lines()[0].replacen("\"proposer\"", "\"surprise\":1,\"proposer\"", 1);
    assert!(matches!(decode_block(&bad), Err(BlockError::Json(_))));
    let bad = lines()[0].replacen("\"broadcaster\"", "\"extra\":true,\"broadcaster\"", 1);
    assert!(decode_block(&bad).is_err());
}

#[test]
fn response_count_mismatch_is_an_error() {
    // Drop the second response of the first bundle.
    let mut v: serde_json::Value = serde_json::from_str(lines()[0]).unwrap();
    v["resps"]["Full"][0][1].as_array_mut().unwrap().pop();
    let e = decode_block(&v.to_string()).unwrap_err();
    assert!(
        matches!(
            e,
            BlockError::ResponseCount {
                bundle: 0,
                actions: 2,
                responses: 1
            }
        ),
        "{e:?}"
    );
}

#[test]
fn bundle_hash_mismatch_is_an_error() {
    let mut v: serde_json::Value = serde_json::from_str(lines()[0]).unwrap();
    v["resps"]["Full"][0][0] = serde_json::json!("0xdead");
    assert!(matches!(
        decode_block(&v.to_string()),
        Err(BlockError::BundleHash { bundle: 0, .. })
    ));
}

#[test]
fn bundle_count_mismatch_is_an_error() {
    let mut v: serde_json::Value = serde_json::from_str(lines()[0]).unwrap();
    v["resps"]["Full"] = serde_json::json!([]);
    assert!(matches!(
        decode_block(&v.to_string()),
        Err(BlockError::BundleCount {
            bundles: 1,
            responses: 0
        })
    ));
}

#[test]
fn action_without_type_is_an_error() {
    let bad = lines()[0].replacen("\"type\":\"order\",\"orders\"", "\"orders\"", 1);
    assert!(matches!(
        decode_block(&bad),
        Err(BlockError::ActionType { .. })
    ));
}

#[test]
fn time_parsing() {
    assert_eq!(parse_time_ns("1970-01-01T00:00:00").unwrap(), 0);
    assert_eq!(
        parse_time_ns("1970-01-01T00:00:01.5").unwrap(),
        1_500_000_000
    );
    assert_eq!(
        parse_time_ns("2000-03-01T00:00:00.000000001").unwrap(),
        951_868_800_000_000_001
    );
    assert!(parse_time_ns("2025-13-01T00:00:00").is_err());
    assert!(parse_time_ns("2025-02-30T00:00:00").is_err());
    assert!(parse_time_ns("2025-01-01T00:00:00.1234567891").is_err());
    assert!(parse_time_ns("2025-01-01 00:00:00").is_err());
}

#[test]
fn reader_numbers_lines_and_reports_errors_with_line() {
    let mut input = String::from(FIXTURE);
    input.push_str("{not json}\n");
    let r = Reader::new(input.as_bytes());
    let got: Vec<_> = r.collect();
    assert_eq!(got.len(), 4);
    assert!(got[..3].iter().all(Result::is_ok));
    let e = got[3].as_ref().unwrap_err();
    assert_eq!(e.line, 4);
}

#[test]
fn reader_skips_blank_lines() {
    let input = format!("\n{}\n\n", lines()[1]);
    let got: Vec<_> = Reader::new(input.as_bytes()).collect();
    assert_eq!(got.len(), 1);
    assert!(got[0].is_ok());
}

#[test]
fn outcome_round_trips_to_the_native_json() {
    for l in lines() {
        let raw: serde_json::Value = serde_json::from_str(l).unwrap();
        let b = decode_block(l).unwrap();
        for (bi, bundle) in b.bundles.iter().enumerate() {
            for (ai, a) in bundle.actions.iter().enumerate() {
                assert_eq!(a.outcome.to_json(), raw["resps"]["Full"][bi][1][ai]["res"]);
            }
        }
    }
}

// Real capture (our node, block 1232430001 onwards, 2,000 blocks) showed three
// differences from the Dwellir spec; these tests pin each one.

#[test]
fn real_schema_top_level_height() {
    let mut v: serde_json::Value = serde_json::from_str(lines()[0]).unwrap();
    v["height"] = serde_json::json!(1_232_430_001_u64);
    let b = decode_block(&v.to_string()).unwrap();
    assert_eq!(b.height, Some(1_232_430_001));
    assert_eq!(decode_block(lines()[0]).unwrap().height, None);
}

#[test]
fn real_schema_is_frontend_flag() {
    let mut v: serde_json::Value = serde_json::from_str(lines()[0]).unwrap();
    v["abci_block"]["signed_action_bundles"][0][1]["signed_actions"][0]["isFrontend"] =
        serde_json::json!(true);
    let b = decode_block(&v.to_string()).unwrap();
    assert_eq!(b.bundles[0].actions[0].is_frontend, Some(true));
    assert_eq!(b.bundles[0].actions[1].is_frontend, None);
}

#[test]
fn real_schema_null_user_on_rejected_action() {
    let mut v: serde_json::Value = serde_json::from_str(lines()[2]).unwrap();
    v["resps"]["Full"][0][1][0]["user"] = serde_json::Value::Null;
    let b = decode_block(&v.to_string()).unwrap();
    assert_eq!(b.bundles[0].actions[0].user, None);
}

#[test]
fn real_schema_still_rejects_unknown_fields() {
    let mut v: serde_json::Value = serde_json::from_str(lines()[0]).unwrap();
    v["abci_block"]["signed_action_bundles"][0][1]["signed_actions"][0]["isFrontendX"] =
        serde_json::json!(true);
    assert!(decode_block(&v.to_string()).is_err());
}

/// CI/CD #9: a year past u64 ns range is an error, not an overflow panic.
#[test]
fn far_future_time_is_an_error() {
    assert!(parse_time_ns("9999-12-31T23:59:59.999999999").is_err());
    // u64::MAX ns after 1970 is 2554-07-21T23:34:33.709551615.
    assert_eq!(
        parse_time_ns("2554-07-21T23:34:33.709551615").unwrap(),
        u64::MAX
    );
    assert!(parse_time_ns("2554-07-21T23:34:33.709551616").is_err());
}

// Audit 2026-12-13, B11: a line that is not UTF-8 is one bad line, not the end
// of the file.

#[test]
fn reader_continues_after_a_line_that_is_not_utf8() {
    let l = lines();
    let mut input = format!("{}\n", l[0]).into_bytes();
    input.extend_from_slice(b"\xff\xfe\n");
    input.extend_from_slice(format!("{}\n{}\n", l[1], l[2]).as_bytes());
    let got: Vec<_> = Reader::new(input.as_slice()).collect();
    assert_eq!(got.len(), 4, "{got:?}");
    let e = got[1].as_ref().unwrap_err();
    assert_eq!(e.line, 2);
    assert!(matches!(e.error, BlockError::Utf8(_)), "{e}");
    for (i, want) in [(0, l[0]), (2, l[1]), (3, l[2])] {
        assert_eq!(got[i].as_ref().unwrap(), &decode_block(want).unwrap());
    }
}

#[test]
fn reader_reports_a_last_line_that_is_not_utf8_without_newline() {
    let mut input = format!("{}\n", lines()[0]).into_bytes();
    input.extend_from_slice(b"\xff");
    let got: Vec<_> = Reader::new(input.as_slice()).collect();
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].as_ref().unwrap_err().line, 2);
}

// Audit 2026-12-13, B12: a repeated key inside an action is an error, at any
// depth, not "the last one wins".

#[test]
fn duplicate_key_in_an_action_is_an_error() {
    for (from, to) in [
        (
            r#""type":"cancel","cancels""#,
            r#""type":"order","type":"cancel","cancels""#,
        ),
        // The same key with its first letter written as a JSON unicode escape.
        (
            r#""type":"cancel","cancels""#,
            r#""type":"order","\u0074ype":"cancel","cancels""#,
        ),
        // Below the top level: in an order, and in an object inside it.
        (r#""a":170,"#, r#""a":170,"a":170,"#),
        (r#"{"tif":"Ioc"}"#, r#"{"tif":"Alo","tif":"Ioc"}"#),
        // Apart from the first copy, and an empty key.
        (r#""a":170,"b":true,"#, r#""a":170,"b":true,"a":1,"#),
        (r#""grouping":"na""#, r#""":1,"grouping":"na","":2"#),
    ] {
        let bad = lines()[0].replacen(from, to, 1);
        assert_ne!(bad, lines()[0]);
        match decode_block(&bad) {
            Err(BlockError::Json(e)) => {
                assert!(e.to_string().contains("duplicate key"), "{to}: {e}");
            }
            other => panic!("{to}: {other:?}"),
        }
    }
}

/// The duplicate check changes nothing else: every JSON kind decodes to the
/// same value `serde_json` gives.
#[test]
fn action_payload_equals_the_plain_json_value() {
    let action = r#"{"type":"cancel","n":null,"t":true,"f":false,"u":18446744073709551615,
        "i":-9223372036854775808,"big":18446744073709551616,"frac":-0.038385,"exp":1e-7,
        "s":"a\"é😀","e":{},"l":[],"nest":[[{"k":[1,"2",null]},{"k":2}],{"a":{"a":1}}]}"#;
    let from = r#"{"type":"cancel","cancels":[{"a":3,"o":156190414000}]}"#;
    let line = lines()[0].replacen(from, action, 1);
    assert_ne!(line, lines()[0]);
    let b = decode_block(&line).unwrap();
    let want: serde_json::Value = serde_json::from_str(action).unwrap();
    assert_eq!(b.bundles[0].actions[1].action, want);
    assert_eq!(b.bundles[0].actions[1].action.to_string(), want.to_string());
}

// PR 103 security review: the native `response` is decoded as strictly as an
// action. `p2-node` and `hl-dataset` turn on serde_json's `raw_value`
// feature, which Cargo unifies into the node build; a plain `Value` then reads
// an object whose first key is the RawValue marker as a string, and had no
// depth limit of its own that the test below could rely on.

const OK_RESPONSE: &str = r#"{"type":"order","data":{"statuses":[{"filled":{"totalSz":"1514.0","avgPx":"0.038385","oid":156190414943,"cloid":"0x7192c49bcadb32d394e38617ea99cc09"}}]}}"#;

fn with_response(response: &str) -> String {
    let line = lines()[0];
    assert!(line.contains(OK_RESPONSE));
    line.replacen(OK_RESPONSE, response, 1)
}

const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

/// `serde_json` itself reads such an object as the JSON text in its value, so
/// the expected value is built by hand, not parsed.
fn marker_object(text: &str) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    m.insert(RAW_VALUE_KEY.to_owned(), serde_json::Value::from(text));
    serde_json::Value::Object(m)
}

#[test]
fn response_key_that_is_the_raw_value_marker_stays_a_plain_key() {
    for text in ["7", "[1,2"] {
        let resp = format!(r#"{{"type":"order","data":{{"{RAW_VALUE_KEY}":"{text}"}}}}"#);
        let b = decode_block(&with_response(&resp)).unwrap();
        let Outcome::Ok { data, .. } = &b.bundles[0].actions[0].outcome else {
            panic!("not ok");
        };
        assert_eq!(data.as_ref(), Some(&marker_object(text)), "{text}");
    }
}

/// The marker re-parses its text with a fresh depth count, so two layers of it
/// hold more levels than the limit allows in one.
#[test]
fn response_cannot_hide_depth_in_marker_text() {
    let inner = format!("{}1{}", "[".repeat(100), "]".repeat(100));
    let outer_text = format!(
        r#"{}{{\"{RAW_VALUE_KEY}\":\"{inner}\"}}{}"#,
        "[".repeat(100),
        "]".repeat(100)
    );
    let resp = format!(r#"{{"type":"order","data":{{"{RAW_VALUE_KEY}":"{outer_text}"}}}}"#);
    let b = decode_block(&with_response(&resp)).unwrap();
    let Outcome::Ok { data, .. } = &b.bundles[0].actions[0].outcome else {
        panic!("not ok");
    };
    let Some(serde_json::Value::Object(m)) = data else {
        panic!("not a plain object: {data:?}");
    };
    assert!(m[RAW_VALUE_KEY].is_string());
}

#[test]
fn response_nested_past_the_depth_limit_is_an_error() {
    for depth in [200, 2_420] {
        let deep = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        let resp = format!(r#"{{"type":"order","data":{deep}}}"#);
        assert!(
            matches!(
                decode_block(&with_response(&resp)),
                Err(BlockError::Json(_))
            ),
            "depth {depth}"
        );
    }
}

#[test]
fn duplicate_key_in_a_response_is_an_error() {
    for resp in [
        r#"{"type":"order","type":"cancel","data":{}}"#,
        r#"{"type":"order","data":{"a":1,"a":2}}"#,
        r#"{"type":"order","data":{"statuses":[{"x":1,"\u0078":2}]}}"#,
    ] {
        match decode_block(&with_response(resp)) {
            Err(BlockError::Json(e)) => {
                assert!(e.to_string().contains("duplicate key"), "{resp}: {e}");
            }
            other => panic!("{resp}: {other:?}"),
        }
    }
}
