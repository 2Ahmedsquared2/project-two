//! p2-node only checks signatures. It must never hold a key, so its sources
//! may not name `hl-order`'s `Signer`, nor take in names it does not list.

#![allow(clippy::unwrap_used)]

use std::path::Path;

/// The lines of `text` that name the type, comments left out.
fn offending(text: &str) -> Vec<&str> {
    let bad = |line: &&str| {
        let code = line.split("//").next().unwrap_or_default();
        let mut words = code.split(|c: char| !c.is_alphanumeric() && c != '_');
        words.any(|w| w == "Signer") || code.replace(' ', "").contains("hl_order::*")
    };
    text.lines().filter(bad).collect()
}

fn check(dir: &Path, seen: &mut usize) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check(&path, seen);
        } else if path.extension().is_some_and(|e| e == "rs") {
            *seen += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(offending(&text), [""; 0], "{}", path.display());
        }
    }
}

#[test]
fn no_source_names_the_signer() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut seen = 0;
    for dir in ["src", "examples", "benches"] {
        check(&root.join(dir), &mut seen);
    }
    assert!(seen > 10, "only {seen} files were read");
}

#[test]
fn the_check_sees_the_name_in_code_only() {
    for bad in [
        "use hl_order::{recover_l1, Signer};",
        "let s = hl_order::Signer::from_bytes(&k);",
        "use hl_order::*;",
    ] {
        assert_eq!(offending(bad), [bad]);
    }
    for fine in [
        "/// Signer address",
        "unknown_signer(a)",
        "enum SignerKind {}",
    ] {
        assert_eq!(offending(fine), [""; 0]);
    }
}
