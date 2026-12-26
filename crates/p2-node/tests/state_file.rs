//! The state-file reader on made-up files: every path is listed, a
//! damaged file is an error with a byte offset, and no address or possible
//! account name is listed. Every address and name here is invented.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::process::Command;

use p2_node::state_file::{paths, Error, Names, PathRow};
use proptest::prelude::*;

/// A `MessagePack` value to encode with `rmp`, which the reader does not use to decode.
enum V {
    U(u64),
    S(String),
    B(Vec<u8>),
    A(Vec<V>),
    M(Vec<(V, V)>),
}

fn s(text: &str) -> V {
    V::S(text.to_owned())
}

fn map(entries: Vec<(&str, V)>) -> V {
    V::M(entries.into_iter().map(|(k, v)| (s(k), v)).collect())
}

fn pairs(entries: Vec<(V, V)>) -> V {
    V::A(entries.into_iter().map(|(k, v)| V::A(vec![k, v])).collect())
}

fn enc(v: &V, out: &mut Vec<u8>) {
    let len = |n: usize| u32::try_from(n).unwrap();
    match v {
        V::U(n) => drop(rmp::encode::write_uint(out, *n).unwrap()),
        V::S(text) => rmp::encode::write_str(out, text).unwrap(),
        V::B(bytes) => rmp::encode::write_bin(out, bytes).unwrap(),
        V::A(items) => {
            rmp::encode::write_array_len(out, len(items.len())).unwrap();
            for i in items {
                enc(i, out);
            }
        }
        V::M(entries) => {
            rmp::encode::write_map_len(out, len(entries.len())).unwrap();
            for (k, val) in entries {
                enc(k, out);
                enc(val, out);
            }
        }
    }
}

fn bytes(v: &V) -> Vec<u8> {
    let mut out = Vec::new();
    enc(v, &mut out);
    out
}

const A1: [u8; 20] = [0x11; 20];
const A2: [u8; 20] = [0x22; 20];

fn hex(a: [u8; 20]) -> String {
    a.iter().fold("0x".to_owned(), |mut text, b| {
        write!(text, "{b:02x}").unwrap();
        text
    })
}

/// Two users, once as a map with 20-byte keys and once as a list of pairs with `0x` text.
fn two_users() -> V {
    let user = || map(vec![("size", V::U(5)), ("entry", V::U(1000))]);
    map(vec![
        ("height", V::U(700)),
        (
            "keyed",
            V::M(vec![
                (V::B(A1.to_vec()), user()),
                (V::B(A2.to_vec()), user()),
            ]),
        ),
        (
            "listed",
            pairs(vec![(s(&hex(A1)), user()), (s(&hex(A2)), user())]),
        ),
        (
            "texts",
            V::M(vec![(s(&hex(A1)), user()), (s(&hex(A2)[2..]), user())]),
        ),
    ])
}

fn list(v: &V, names: Names) -> Vec<PathRow> {
    paths(bytes(v).as_slice(), 16, names).unwrap()
}

fn lines(rows: &[PathRow]) -> Vec<String> {
    rows.iter().map(ToString::to_string).collect()
}

/// `n` records in a list, the `i`th built by `record`.
fn records(n: u64, record: impl Fn(u64) -> V) -> V {
    V::A((0..n).map(record).collect())
}

#[test]
fn every_path_is_listed_with_types_and_counts() {
    let user = |at: &str| {
        [
            format!("{at} map seen 2 len 2..2"),
            format!("{at}/size uint seen 2"),
            format!("{at}/entry uint seen 2"),
        ]
    };
    let mut want = vec![
        ". map seen 1 len 4..4".to_owned(),
        "height uint seen 1".to_owned(),
        "keyed map seen 1 len 2..2".to_owned(),
    ];
    want.extend(user("keyed/<addr>"));
    want.push("listed array seen 1 len 2..2".to_owned());
    want.push("listed/* array seen 2 len 2..2".to_owned());
    want.push("listed/*/#0 str seen 2".to_owned());
    want.extend(user("listed/*/#1"));
    want.push("texts map seen 1 len 2..2".to_owned());
    want.extend(user("texts/<addr>"));
    assert_eq!(lines(&list(&two_users(), Names::All)), want);

    let shallow = paths(bytes(&two_users()).as_slice(), 0, Names::All).unwrap();
    assert_eq!(lines(&shallow), [". map seen 1 len 4..4"]);
    assert_eq!(
        paths(bytes(&two_users()).as_slice(), 65, Names::All),
        Err(Error::Depth { depth: 65 })
    );
}

#[test]
fn a_field_of_many_records_is_shown_and_a_rare_key_is_not() {
    // "size" is in all 40 maps, "note" in half, "friends" in 19: a popular code, not a field.
    let file = records(40, |i| {
        let mut entries = vec![("size", V::U(i))];
        if i < 20 {
            entries.push(("note", V::U(i)));
        }
        if i < 19 {
            entries.push(("friends", V::U(i)));
        }
        map(entries)
    });
    let want = [
        ". array seen 1 len 40..40",
        "* map seen 40 len 1..3",
        "*/size uint seen 40",
        "*/note uint seen 20",
        "*/<str> uint seen 19",
    ];
    assert_eq!(lines(&list(&file, Names::Common)), want);
}

#[test]
fn a_key_needs_sixteen_maps() {
    let shown = |n: u64| {
        let rows = list(&records(n, |i| map(vec![("size", V::U(i))])), Names::Common);
        rows.iter().any(|r| r.path == "*/size")
    };
    assert!(!shown(15));
    assert!(shown(16));
}

#[test]
fn a_key_that_is_no_plain_field_name_is_hidden_however_common() {
    for key in [
        "ALPHA7",
        "Bob",
        "bob-smith",
        "bob.eth",
        "bob smith",
        "7up",
        "_x",
        "\u{e9}t\u{e9}",
        "",
    ] {
        let rows = list(&records(40, |i| map(vec![(key, V::U(i))])), Names::Common);
        assert_eq!(rows.last().unwrap().path, "*/<str>", "{key:?}");
    }
}

#[test]
fn hidden_keys_are_one_path_and_what_is_below_them_adds_up() {
    // One map of 20 made-up accounts, each a record: the names go, the fields stay.
    let accounts: Vec<(V, V)> = (0..20)
        .map(|i| (s(&format!("account{i}")), map(vec![("size", V::U(i))])))
        .collect();
    let file = V::M(accounts);
    let want = [
        ". map seen 1 len 20..20",
        "<str> map seen 20 len 1..1",
        "<str>/size uint seen 20",
    ];
    assert_eq!(lines(&list(&file, Names::Common)), want);
    assert!(list(&file, Names::All)
        .iter()
        .any(|r| r.path == "account7/size"));
}

#[test]
fn a_big_collection_hides_its_keys_even_when_all_are_asked_for() {
    let one_map = V::M(
        (0..257)
            .map(|i| (s(&format!("code{i}")), V::U(i)))
            .collect(),
    );
    let rows = list(&one_map, Names::All);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].to_string(), "<str> uint seen 257");

    // Many small maps with a new key each: no more than 256 keys are kept apart.
    let many = records(5000, |i| map(vec![(&format!("code{i}"), V::U(i))]));
    let rows = list(&many, Names::All);
    assert_eq!(rows.len(), 2 + 257);
    assert_eq!(rows.last().unwrap().to_string(), "*/<str> uint seen 4744");
}

#[test]
fn a_long_key_is_skipped_and_twenty_numbers_are_an_address() {
    let numbers = V::A(A1.iter().map(|b| V::U((*b).into())).collect());
    let others = V::A((0..20).map(|_| V::U(256)).collect());
    let file = V::M(vec![
        (s(&"x".repeat(5000)), V::U(1)),
        (numbers, V::U(1)),
        (others, V::U(1)),
        (V::U(9), V::U(1)),
    ]);
    let rows = list(&file, Names::All);
    let got: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(got, [".", "<str>", "<addr>", "<array>", "<int>"]);
}

#[test]
fn truncated_file_fails_loudly() {
    let file = bytes(&two_users());
    for cut in 0..file.len() {
        let err = paths(&file[..cut], 8, Names::Common).unwrap_err();
        let offset = u64::try_from(cut).unwrap();
        assert_eq!(err, Error::Truncated { offset });
        assert!(
            err.to_string().contains(&format!("byte offset {cut}")),
            "{err}"
        );
    }
}

#[test]
fn bytes_after_the_value_fail() {
    let mut file = bytes(&two_users());
    let offset = u64::try_from(file.len()).unwrap();
    file.push(0xc0);
    assert_eq!(
        paths(file.as_slice(), 2, Names::Common),
        Err(Error::Trailing { offset })
    );
}

#[test]
fn length_fields_do_not_allocate_or_recurse() {
    // An array, a map, a string and a byte string that each claim 4 GiB, as a value and as a key.
    for head in [0xdd_u8, 0xdf, 0xdb, 0xc6] {
        let value = [head, 0xff, 0xff, 0xff, 0xff, 0x01];
        let key = [&[0x81][..], &value].concat();
        for file in [&value[..], &key] {
            let result = paths(file, 8, Names::Common);
            assert!(matches!(result, Err(Error::Truncated { .. })), "{result:?}");
        }
    }
    // A million arrays inside each other.
    let deep = vec![0x91_u8; 1_000_000];
    assert!(paths(deep.as_slice(), 64, Names::Common).is_err());
    assert_eq!(
        paths([0xc1_u8].as_slice(), 8, Names::Common),
        Err(Error::Reserved { offset: 0 })
    );
}

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_p2-node"))
        .args(args)
        .output()
        .unwrap();
    (
        o.status.code(),
        String::from_utf8(o.stdout).unwrap(),
        String::from_utf8(o.stderr).unwrap(),
    )
}

#[test]
fn no_address_or_rare_name_on_stdout() {
    let dir = std::env::temp_dir().join(format!("p2n-state-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("700.rmp");
    let cut = dir.join("cut.rmp");
    std::fs::write(&good, bytes(&two_users())).unwrap();
    std::fs::write(&cut, &bytes(&two_users())[..40]).unwrap();
    let (good, cut) = (good.to_str().unwrap(), cut.to_str().unwrap());

    let (code, stdout, stderr) = run(&["state-file", good, "--paths", "9"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains("<str>/<addr>/<str> uint seen"), "{stdout}");
    assert!(!stdout.contains("height"), "{stdout}");
    let (code, named, stderr) = run(&["state-file", good, "--paths", "9", "--show-names"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(named.contains("height uint seen 1"), "{named}");
    for text in [stdout, named] {
        assert!(!text.contains("1111") && !text.contains("2222"), "{text}");
    }

    let (code, stdout, stderr) = run(&["state-file", cut, "--paths", "9"]);
    assert_eq!(code, Some(1));
    assert!(
        stdout.is_empty(),
        "a damaged file prints no listing: {stdout}"
    );
    assert!(stderr.contains("byte offset 40"), "{stderr}");
    let (code, _, _) = run(&["state-file", good]);
    assert_eq!(code, Some(2), "--paths is needed");
    let _ = std::fs::remove_dir_all(&dir);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any bytes at all: a listing or an error, never a panic or a hang.
    #[test]
    fn random_bytes_never_panic(file in proptest::collection::vec(any::<u8>(), 0..300)) {
        let _ = paths(file.as_slice(), 16, Names::Common);
    }

    /// A good file with some bytes changed: the same.
    #[test]
    fn corrupted_file_never_panics(
        changes in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..6),
    ) {
        let mut file = bytes(&two_users());
        for (at, byte) in changes {
            let i = at.index(file.len());
            file[i] = byte;
        }
        let _ = paths(file.as_slice(), 16, Names::Common);
    }
}
