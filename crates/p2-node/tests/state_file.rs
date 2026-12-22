//! The state-file reader on made-up files: tables come back cell for cell, a
//! damaged file is an error with a byte offset, and no address reaches stdout
//! unless asked for. Every address here is invented.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::process::Command;

use p2_node::state_file::{extract, paths, Cell, Error, Found, Layout, Table};
use proptest::prelude::*;

/// A `MessagePack` value to encode with `rmp`, which the reader does not use to decode.
enum V {
    U(u64),
    I(i64),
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
        V::I(n) => drop(rmp::encode::write_sint(out, *n).unwrap()),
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
const BUILDER: [u8; 20] = [0x33; 20];

fn hex(a: [u8; 20]) -> String {
    a.iter().fold("0x".to_owned(), |mut text, b| {
        write!(text, "{b:02x}").unwrap();
        text
    })
}

fn position(size: i64, entry: u64, lev_kind: &str, lev: u64) -> V {
    map(vec![
        ("s", V::I(size)),
        ("e", V::U(entry)),
        ("l", map(vec![(lev_kind, V::U(lev))])),
    ])
}

fn balance(total: u64, hold: u64) -> V {
    map(vec![("t", V::U(total)), ("e", V::U(hold))])
}

/// Two users in the layout `Layout::guess` assumes. `keyed` writes the user
/// collections as maps with 20-byte keys, otherwise as lists of pairs with
/// `0x` strings: the reader must take both.
fn two_users(keyed: bool) -> V {
    let user = |a: [u8; 20]| {
        if keyed {
            V::B(a.to_vec())
        } else {
            V::S(hex(a))
        }
    };
    let coll = |entries: Vec<(V, V)>| if keyed { V::M(entries) } else { pairs(entries) };
    let perp = |positions: Vec<(V, V)>| map(vec![("p", map(vec![("p", pairs(positions))]))]);
    let dex = map(vec![(
        "user_states",
        map(vec![
            (
                "user_to_state",
                coll(vec![
                    (
                        user(A1),
                        perp(vec![
                            (V::U(0), position(5, 1000, "C", 20)),
                            (V::U(3), position(-2, 77, "I", 5)),
                        ]),
                    ),
                    (user(A2), perp(vec![])),
                ]),
            ),
            (
                "asset_to_oi_szi",
                pairs(vec![(V::U(0), V::U(5)), (V::U(3), V::U(2))]),
            ),
        ]),
    )]);
    let spot = coll(vec![
        (
            user(A1),
            map(vec![("b", pairs(vec![(V::U(0), balance(100, 10))]))]),
        ),
        (
            user(A2),
            map(vec![(
                "b",
                pairs(vec![(V::U(0), balance(7, 0)), (V::U(1), balance(9, 9))]),
            )]),
        ),
    ]);
    let approvals = coll(vec![(
        user(A1),
        pairs(vec![(V::S(hex(BUILDER)), V::U(10))]),
    )]);
    map(vec![(
        "exchange",
        map(vec![(
            "locus",
            map(vec![
                ("ctx", map(vec![("height", V::U(700)), ("time", s("t0"))])),
                ("cls", V::A(vec![dex])),
                ("scl", map(vec![("user_states", spot)])),
                ("made_up_builders", approvals),
            ]),
        )]),
    )])
}

fn layout() -> Layout {
    let mut layout = Layout::guess();
    layout
        .set(
            "builders",
            "exchange/locus/made_up_builders/{user}/{builder} ; max_fee=.",
        )
        .unwrap();
    layout
}

fn rows<'a>(tables: &'a [(String, Found)], name: &str) -> &'a Table {
    match tables.iter().find(|(n, _)| n == name) {
        Some((_, Found::Rows(table))) => table,
        other => panic!("{name}: {:?}", other.map(|(_, f)| f)),
    }
}

fn flat(table: &Table) -> Vec<Vec<Cell>> {
    table
        .rows
        .iter()
        .map(|r| r.binds.iter().chain(&r.cells).cloned().collect())
        .collect()
}

#[test]
fn two_users_round_trip_to_cells() {
    for keyed in [false, true] {
        let file = bytes(&two_users(keyed));
        let tables = extract(file.as_slice(), &layout()).unwrap();
        let (d, a1, a2) = (Cell::Uint(0), Cell::Addr(A1), Cell::Addr(A2));
        assert_eq!(
            flat(rows(&tables, "context")),
            vec![vec![Cell::Uint(700), Cell::Str("t0".into())]]
        );
        assert_eq!(
            flat(rows(&tables, "users")),
            vec![vec![d.clone(), a1.clone()], vec![d.clone(), a2.clone()]]
        );
        let positions = rows(&tables, "positions");
        assert_eq!(positions.binds, ["dex", "user", "asset"]);
        assert_eq!(positions.cols, ["size", "entry_ntl"]);
        assert_eq!(
            flat(positions),
            vec![
                vec![
                    d.clone(),
                    a1.clone(),
                    Cell::Uint(0),
                    Cell::Uint(5),
                    Cell::Uint(1000)
                ],
                vec![
                    d.clone(),
                    a1.clone(),
                    Cell::Uint(3),
                    Cell::Int(-2),
                    Cell::Uint(77)
                ],
            ]
        );
        assert_eq!(
            flat(rows(&tables, "leverage")),
            vec![
                vec![
                    d.clone(),
                    a1.clone(),
                    Cell::Uint(0),
                    Cell::Uint(20),
                    Cell::Missing
                ],
                vec![
                    d.clone(),
                    a1.clone(),
                    Cell::Uint(3),
                    Cell::Missing,
                    Cell::Uint(5)
                ],
            ]
        );
        assert_eq!(
            flat(rows(&tables, "spot")),
            vec![
                vec![a1.clone(), Cell::Uint(0), Cell::Uint(100), Cell::Uint(10)],
                vec![a2.clone(), Cell::Uint(0), Cell::Uint(7), Cell::Uint(0)],
                vec![a2.clone(), Cell::Uint(1), Cell::Uint(9), Cell::Uint(9)],
            ]
        );
        assert_eq!(
            flat(rows(&tables, "builders")),
            vec![vec![a1.clone(), Cell::Str(hex(BUILDER)), Cell::Uint(10)]]
        );
        assert_eq!(
            flat(rows(&tables, "open_interest")),
            vec![
                vec![d.clone(), Cell::Uint(0), Cell::Uint(5)],
                vec![d.clone(), Cell::Uint(3), Cell::Uint(2)],
            ]
        );
    }
}

#[test]
fn truncated_file_fails_loudly() {
    let file = bytes(&two_users(false));
    for cut in 0..file.len() {
        let at = u64::try_from(cut).unwrap();
        for result in [
            extract(&file[..cut], &layout()).map(drop),
            paths(&file[..cut], 8).map(drop),
        ] {
            let err = result.expect_err("a cut file must not give a result");
            assert_eq!(err, Error::Truncated { offset: at }, "cut at {cut}");
            assert!(
                err.to_string().contains(&format!("byte offset {cut}")),
                "{err}"
            );
        }
    }
}

#[test]
fn bytes_after_the_value_fail() {
    let mut file = bytes(&two_users(false));
    let end = u64::try_from(file.len()).unwrap();
    file.push(0xc0);
    assert_eq!(
        extract(file.as_slice(), &layout()).unwrap_err(),
        Error::Trailing { offset: end }
    );
    assert_eq!(
        paths(file.as_slice(), 2).unwrap_err(),
        Error::Trailing { offset: end }
    );
}

#[test]
fn missing_path_is_not_found_and_an_empty_collection_is_found() {
    let file = bytes(&map(vec![(
        "exchange",
        map(vec![(
            "locus",
            map(vec![("scl", map(vec![("user_states", pairs(vec![]))]))]),
        )]),
    )]));
    let tables = extract(file.as_slice(), &Layout::guess()).unwrap();
    let get = |name: &str| &tables.iter().find(|(n, _)| n == name).unwrap().1;
    assert_eq!(*get("positions"), Found::NotFound);
    assert_eq!(*get("users"), Found::NotFound);
    assert_eq!(*get("builders"), Found::NoPath);
    assert_eq!(rows(&tables, "spot").rows, []);
}

#[test]
fn an_empty_collection_does_not_hide_a_wrong_path() {
    let mut layout = Layout::guess();
    layout
        .set("positions", "d/{dex}/{user}/wrong/{asset} ; size=.")
        .unwrap();
    let user = pairs(vec![(s(&hex(A1)), map(vec![("right", V::U(1))]))]);
    let find = |dexes: Vec<V>| {
        let file = bytes(&map(vec![("d", V::A(dexes))]));
        let tables = extract(file.as_slice(), &layout).unwrap();
        tables
            .into_iter()
            .find(|(n, _)| n == "positions")
            .unwrap()
            .1
    };
    assert_eq!(find(vec![pairs(vec![]), user]), Found::NotFound);
    assert!(matches!(find(vec![pairs(vec![])]), Found::Rows(t) if t.rows.is_empty()));
}

#[test]
fn a_user_key_that_is_no_address_is_an_error() {
    let file = bytes(&map(vec![(
        "u",
        pairs(vec![(s("not an address"), V::U(1))]),
    )]));
    let mut layout = Layout::guess();
    layout.set("users", "u/{user}").unwrap();
    let err = extract(file.as_slice(), &layout).unwrap_err();
    assert!(
        matches!(err, Error::NotAnAddress { offset: 5, .. }),
        "{err:?}"
    );
    let not_pairs = bytes(&map(vec![("u", V::A(vec![V::U(1)]))]));
    let err = extract(not_pairs.as_slice(), &layout).unwrap_err();
    assert!(matches!(err, Error::NotAPair { offset: 4, .. }), "{err:?}");
}

#[test]
fn a_bad_spec_is_refused() {
    let mut layout = Layout::guess();
    for bad in [
        "a/{user}/{user}",
        "a ; x",
        "a ; x=*",
        "a/#z",
        "a/{}",
        "a;a=b;a=c",
    ] {
        assert!(layout.set("users", bad).is_err(), "{bad}");
    }
    assert!(layout.set("no_such_table", "a").is_err());
}

#[test]
fn a_layout_file_sets_tables_by_name() {
    let mut layout = Layout::guess();
    layout
        .set_all("# a comment\n\nusers: u/{user}\nspot: s/{token} ; total=#1\n")
        .unwrap();
    assert_eq!(layout.spec("users"), Some("u/{user}"));
    let file = bytes(&map(vec![(
        "s",
        V::M(vec![(V::U(4), V::A(vec![V::U(8), V::U(9)]))]),
    )]));
    let tables = extract(file.as_slice(), &layout).unwrap();
    assert_eq!(
        flat(rows(&tables, "spot")),
        vec![vec![Cell::Uint(4), Cell::Uint(9)]]
    );
    assert!(layout.set_all("users u").is_err());
    assert!(layout.set_all("users: a\nusers: b").is_err());
}

#[test]
fn a_key_twice_in_one_map_is_an_error() {
    let mut layout = Layout::guess();
    layout.set("users", "u/{user} ; a=a").unwrap();
    let file = bytes(&map(vec![("u", pairs(vec![])), ("u", pairs(vec![]))]));
    let err = extract(file.as_slice(), &layout).unwrap_err();
    assert_eq!(err, Error::DuplicateKey { offset: 4 });
}

#[test]
fn an_address_written_as_twenty_numbers_is_an_address() {
    let list = |a: [u8; 20]| V::A(a.iter().map(|b| V::U((*b).into())).collect());
    let mut layout = Layout::guess();
    layout.set("users", "u/{user} ; a=.").unwrap();
    let file = bytes(&map(vec![("u", pairs(vec![(list(A1), V::U(1))]))]));
    let tables = extract(file.as_slice(), &layout).unwrap();
    assert_eq!(
        flat(rows(&tables, "users")),
        vec![vec![Cell::Addr(A1), Cell::Uint(1)]]
    );
}

#[test]
fn wanted_text_over_the_limit_is_an_error() {
    let mut layout = Layout::guess();
    layout.set("context", "c ; time=.").unwrap();
    let file = bytes(&map(vec![("c", s(&"x".repeat(5000)))]));
    let err = extract(file.as_slice(), &layout).unwrap_err();
    assert_eq!(
        err,
        Error::TooLong {
            offset: 3,
            len: 5000
        }
    );
    // The same text where nothing wants it is skipped.
    assert!(extract(file.as_slice(), &Layout::guess()).is_ok());
}

#[test]
fn paths_list_types_and_counts_without_addresses() {
    let file = bytes(&two_users(true));
    let listing = paths(file.as_slice(), 6).unwrap();
    let line = |path: &str| {
        listing
            .iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("no {path} in {listing:?}"))
            .to_string()
    };
    assert_eq!(
        line("exchange/locus/ctx/height"),
        "exchange/locus/ctx/height uint seen 1"
    );
    assert_eq!(
        line("exchange/locus/cls"),
        "exchange/locus/cls array seen 1 len 1..1"
    );
    assert_eq!(
        line("exchange/locus/scl/user_states/<addr>"),
        "exchange/locus/scl/user_states/<addr> map seen 2 len 1..1"
    );
    let all = listing
        .iter()
        .fold(String::new(), |all, r| format!("{all}{r}\n"));
    assert!(!all.contains("1111") && !all.contains("2222"), "{all}");
    let shallow = paths(file.as_slice(), 1).unwrap();
    let got: Vec<&str> = shallow.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(got, [".", "exchange"]);
    assert!(paths(file.as_slice(), 10_000).is_err(), "depth is bounded");
}

#[test]
fn length_fields_do_not_allocate_or_recurse() {
    // An array, a map, a string and a byte string that each claim 4 GiB.
    for head in [0xdd_u8, 0xdf, 0xdb, 0xc6] {
        let file = [head, 0xff, 0xff, 0xff, 0xff, 0x01];
        for result in [
            extract(file.as_slice(), &layout()).map(drop),
            paths(file.as_slice(), 8).map(drop),
        ] {
            assert!(
                matches!(result, Err(Error::Truncated { .. })),
                "{head:#x}: {result:?}"
            );
        }
    }
    // A million arrays inside each other.
    let deep = vec![0x91_u8; 1_000_000];
    assert!(extract(deep.as_slice(), &layout()).is_err());
    assert!(paths(deep.as_slice(), 64).is_err());
    assert_eq!(
        extract([0xc1_u8].as_slice(), &layout()).unwrap_err(),
        Error::Reserved { offset: 0 }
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
fn no_address_on_stdout_by_default() {
    let dir = std::env::temp_dir().join(format!("p2n-state-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("700.rmp");
    std::fs::write(&file, bytes(&two_users(false))).unwrap();
    let file = file.to_str().unwrap();
    let secret = |text: &str| {
        let lower = text.to_lowercase();
        ["1111", "2222", "3333"].iter().any(|a| lower.contains(a))
    };

    let (code, stdout, stderr) = run(&["state-file", file]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!secret(&stdout) && !secret(&stderr), "{stdout}{stderr}");
    assert!(
        stdout.contains("positions: found, 2 rows, 4 cells"),
        "{stdout}"
    );
    assert!(stdout.contains("spot: found, 3 rows, 6 cells"), "{stdout}");
    assert!(stdout.contains("builders: no path given"), "{stdout}");

    let (code, stdout, stderr) = run(&["state-file", file, "--paths", "9"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!secret(&stdout) && !secret(&stderr), "{stdout}{stderr}");
    assert!(
        stdout.contains("exchange/locus/scl/user_states/*/#1/b"),
        "{stdout}"
    );

    let out = dir.join("tables");
    let (code, stdout, stderr) = run(&["state-file", file, "--out", out.to_str().unwrap()]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!secret(&stdout), "{stdout}");
    let spot = std::fs::read_to_string(out.join("spot.jsonl")).unwrap();
    assert_eq!(
        spot.lines().next().unwrap(),
        format!(
            r#"{{"user":"{}","token":0,"total":100,"hold":10}}"#,
            hex(A1)
        )
    );

    let (code, stdout, _) = run(&["state-file", file, "--show-addresses"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains(&hex(A1)), "{stdout}");

    std::fs::write(dir.join("cut.rmp"), &bytes(&two_users(false))[..40]).unwrap();
    let (code, stdout, stderr) = run(&["state-file", dir.join("cut.rmp").to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(
        stdout.is_empty(),
        "a damaged file prints no table: {stdout}"
    );
    assert!(stderr.contains("byte offset 40"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any bytes at all: an answer or an error, never a panic or a hang.
    #[test]
    fn random_bytes_never_panic(file in proptest::collection::vec(any::<u8>(), 0..300)) {
        let _ = extract(file.as_slice(), &layout());
        let _ = paths(file.as_slice(), 16);
    }

    /// A good file with some bytes changed: the same.
    #[test]
    fn corrupted_file_never_panics(
        changes in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..6),
        cut in any::<prop::sample::Index>(),
    ) {
        let mut file = bytes(&two_users(false));
        for (at, byte) in changes {
            let i = at.index(file.len());
            file[i] = byte;
        }
        let _ = extract(file.as_slice(), &layout());
        let _ = paths(file.as_slice(), 16);
        let end = cut.index(file.len());
        let _ = extract(&file[..end], &layout());
    }
}
