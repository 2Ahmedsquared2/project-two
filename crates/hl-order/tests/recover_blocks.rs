//! Signer recovery on recorded mainnet blocks. Runs only with `HL_BLOCKS` set to
//! a `replica_cmds` file (one block per line); prints counts per action kind.
//! `HL_LINES` stops after that many blocks.
#![allow(clippy::unwrap_used, clippy::too_many_lines, clippy::manual_let_else)]

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};

use hl_order::{
    connection_id_of, parse_json, recover_evm_tx, recover_l1, recover_multisig_inner,
    recover_multisig_outer, recover_typed, Json, Signature, Source,
};

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.strip_prefix("0x")?;
    if s.len() > 2 * N || s.is_empty() {
        return None;
    }
    let padded = format!("{s:0>width$}", width = 2 * N);
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(padded.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

fn unhex_vec(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix("0x")?;
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn uint(j: Option<&Json>) -> Option<u64> {
    match j {
        Some(Json::Uint(n)) => Some(*n),
        _ => None,
    }
}

/// One recovered action: its kind, who recovery named, whom native named (the
/// response's `user`) and, when native's refusal names the signer, that address.
struct Rec {
    kind: usize,
    signer: [u8; 20],
    user: Option<[u8; 20]>,
    named: Option<[u8; 20]>,
}

#[derive(Default, Debug)]
struct Count {
    total: u64,
    /// No signature could be recovered at all.
    none: u64,
    /// The signer is native's `user`.
    is_user: u64,
    /// Native's refusal names this very address.
    named: u64,
    /// Neither, but the address signed more than one action in the file.
    repeats: u64,
    /// None of the above: recovery probably hashed the wrong bytes.
    unexplained: u64,
}

#[test]
fn counts_on_recorded_blocks() {
    let Ok(path) = std::env::var("HL_BLOCKS") else {
        return;
    };
    let limit: usize = std::env::var("HL_LINES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    let mut kinds: Vec<String> = Vec::new();
    let mut totals: BTreeMap<usize, Count> = BTreeMap::new();
    let mut recs: Vec<Rec> = Vec::new();
    // multiSig inner signatures: how many, how many did not recover, who signed.
    let (mut inner_total, mut inner_none) = (0u64, 0u64);
    let mut inner: HashMap<[u8; 20], u32> = HashMap::new();
    let mut inner_by_kind: Vec<(String, [u8; 20])> = Vec::new();
    // evmRawTx: transactions whose own signature recovers a sender, and who.
    let (mut evm_total, mut evm_ok) = (0u64, 0u64);
    let mut evm_senders: HashMap<[u8; 20], u32> = HashMap::new();
    let file = BufReader::with_capacity(1 << 20, std::fs::File::open(path).unwrap());
    for line in file.lines().take(limit) {
        let line = line.unwrap();
        let block = parse_json(&line).unwrap();
        let bundles = match block
            .get("abci_block")
            .and_then(|b| b.get("signed_action_bundles"))
        {
            Some(Json::Arr(b)) => b,
            _ => continue,
        };
        let resps: BTreeMap<&str, &Json> = match block.get("resps").and_then(|r| r.get("Full")) {
            Some(Json::Arr(r)) => r
                .iter()
                .filter_map(|p| match p {
                    Json::Arr(p) if p.len() == 2 => Some((p[0].as_str()?, &p[1])),
                    _ => None,
                })
                .collect(),
            _ => BTreeMap::new(),
        };
        for bundle in bundles {
            let Json::Arr(pair) = bundle else { continue };
            let (Some(hash), Some(Json::Arr(sas))) =
                (pair[0].as_str(), pair[1].get("signed_actions"))
            else {
                continue;
            };
            let rs = match resps.get(hash) {
                Some(Json::Arr(r)) => r.as_slice(),
                _ => &[],
            };
            for (i, sa) in sas.iter().enumerate() {
                let action = sa.get("action").unwrap();
                let kind_name = action.get("type").and_then(Json::as_str).unwrap_or("?");
                let kind = kinds
                    .iter()
                    .position(|k| k == kind_name)
                    .unwrap_or_else(|| {
                        kinds.push(kind_name.to_owned());
                        kinds.len() - 1
                    });
                let c = totals.entry(kind).or_default();
                c.total += 1;
                if kind_name == "evmRawTx" {
                    evm_total += 1;
                    let tx = action
                        .get("data")
                        .and_then(Json::as_str)
                        .and_then(unhex_vec);
                    if let Some(a) = tx.as_deref().and_then(recover_evm_tx) {
                        evm_ok += 1;
                        *evm_senders.entry(a).or_default() += 1;
                    }
                }
                let sig = sa.get("signature").unwrap();
                let rec = (|| {
                    let sig = Signature {
                        r: unhex(sig.get("r")?.as_str()?)?,
                        s: unhex(sig.get("s")?.as_str()?)?,
                        v: u8::try_from(uint(sig.get("v"))?).ok()?,
                    };
                    // Typed data first; a kind with no field list falls through
                    // to the L1 hash, as before.
                    if let Some(signer) = recover_typed(action, &sig) {
                        return Some(signer);
                    }
                    let vault = match sa.get("vaultAddress") {
                        Some(v) => Some(unhex::<20>(v.as_str()?)?),
                        None => None,
                    };
                    if kind_name == "multiSig" {
                        let (nonce, exp) = (uint(sa.get("nonce"))?, uint(sa.get("expiresAfter")));
                        for s in recover_multisig_inner(action, nonce, vault.as_ref(), exp)? {
                            inner_total += 1;
                            match s {
                                Some(a) => {
                                    *inner.entry(a).or_default() += 1;
                                    let wrapped = action
                                        .get("payload")
                                        .and_then(|p| p.get("action"))
                                        .and_then(|a| a.get("type"))
                                        .and_then(Json::as_str)
                                        .unwrap_or("?");
                                    inner_by_kind.push((wrapped.to_owned(), a));
                                }
                                None => inner_none += 1,
                            }
                        }
                        return recover_multisig_outer(action, nonce, vault.as_ref(), exp, &sig);
                    }
                    let cid = connection_id_of(
                        action,
                        uint(sa.get("nonce"))?,
                        vault.as_ref(),
                        uint(sa.get("expiresAfter")),
                    )
                    .ok()?;
                    recover_l1(Source::Mainnet, &cid, &sig)
                })();
                let Some(signer) = rec else {
                    c.none += 1;
                    continue;
                };
                let resp = rs.get(i);
                let user = resp
                    .and_then(|r| r.get("user"))
                    .and_then(Json::as_str)
                    .and_then(unhex::<20>);
                let text = resp
                    .and_then(|r| r.get("res"))
                    .and_then(|r| r.get("response"))
                    .and_then(Json::as_str);
                let named = text.filter(|t| t.contains("does not exist")).and_then(|t| {
                    t.split_whitespace()
                        .find(|w| w.starts_with("0x"))
                        .and_then(|w| unhex::<20>(w.trim_end_matches('.')))
                });
                recs.push(Rec {
                    kind,
                    signer,
                    user,
                    named,
                });
            }
        }
    }
    let mut seen: HashMap<[u8; 20], u32> = HashMap::new();
    for r in &recs {
        *seen.entry(r.signer).or_default() += 1;
    }
    for r in &recs {
        let c = totals.entry(r.kind).or_default();
        if Some(r.signer) == r.user {
            c.is_user += 1;
        } else if Some(r.signer) == r.named {
            c.named += 1;
        } else if seen[&r.signer] > 1 {
            c.repeats += 1;
        } else {
            c.unexplained += 1;
        }
    }
    let mut out = String::new();
    for (k, c) in &totals {
        writeln!(out, "{:36} {c:?}", kinds[*k]).unwrap();
    }
    let all = |f: fn(&Count) -> u64| totals.values().map(f).sum::<u64>();
    writeln!(
        out,
        "ALL total {} none {} is_user {} named {} repeats {} unexplained {}",
        all(|c| c.total),
        all(|c| c.none),
        all(|c| c.is_user),
        all(|c| c.named),
        all(|c| c.repeats),
        all(|c| c.unexplained)
    )
    .unwrap();
    writeln!(
        out,
        "MULTISIG inner signatures {inner_total} unrecovered {inner_none} distinct signers {} seen once {}",
        inner.len(),
        inner.values().filter(|&&n| n == 1).count()
    )
    .unwrap();
    let mut by_kind: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for (k, a) in &inner_by_kind {
        let e = by_kind.entry(k).or_default();
        e.0 += 1;
        e.1 += u64::from(inner[a] == 1);
    }
    for (k, (n, once)) in &by_kind {
        writeln!(
            out,
            "MULTISIG inner of {k}: {n} signatures, {once} by a signer seen once"
        )
        .unwrap();
    }
    writeln!(
        out,
        "EVMRAWTX transactions {evm_total} sender recovered {evm_ok} distinct senders {}",
        evm_senders.len()
    )
    .unwrap();
    print!("{out}");
    // `HL_OUT` names a file for the counts, so a run leaves them behind.
    if let Ok(path) = std::env::var("HL_OUT") {
        std::fs::write(path, out).unwrap();
    }
}
