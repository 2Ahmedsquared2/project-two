//! One untimed pass from native's full state at H: which blocks are equal to native's, and why the rest are not.
//! Blocks come on stdin. Usage: first_count GRIDS SEED NEXT_OID DIFFS OUT_TSV [END]
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};

use hl_node_convert::node::{BlockBatches, BookDiff};
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::engine::{bundle_lens, ActionResult, Engine};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid};
use p2_node::replay::{compare, ReplayBlock};
use serde_json::Value;

type Err = Box<dyn std::error::Error>;

fn class(v: &Value) -> String {
    let short = |s: &str| {
        s.chars()
            .map(|c| if c.is_ascii_digit() { '9' } else { c })
            .take(70)
            .collect::<String>()
    };
    let one = |s: &Value| match s {
        Value::String(s) => short(s),
        Value::Object(o) => o.iter().next().map_or(String::new(), |(k, v)| match v {
            Value::String(e) => format!("{k}: {}", short(e)),
            _ => k.clone(),
        }),
        _ => "?".into(),
    };
    if let Some(e) = v["response"].as_str() {
        return format!("err {}", short(e));
    }
    match v["response"]["data"]["statuses"].as_array() {
        Some(a) => {
            let mut k: Vec<String> = a.iter().map(one).collect();
            k.sort();
            k.dedup();
            k.join(" + ")
        }
        None => v["response"]["type"].as_str().unwrap_or("?").to_owned(),
    }
}

/// The first status that differs, as "native X, ours Y".
fn pair(n: &Value, o: &Value) -> String {
    if let (Some(a), Some(b)) = (
        n["response"]["data"]["statuses"].as_array(),
        o["response"]["data"]["statuses"].as_array(),
    ) {
        if let Some((x, y)) = a.iter().zip(b).find(|(x, y)| x != y) {
            let w = |s: &Value| class(&serde_json::json!({"response":{"data":{"statuses":[s]}}}));
            return format!("native {}, ours {}", w(x), w(y));
        }
    }
    format!("native {}, ours {}", class(n), class(o))
}

fn legs(action: &Value) -> Vec<&Value> {
    let own = action["orders"].as_array().map(|l| l.iter().collect());
    own.or_else(|| {
        action["modifies"]
            .as_array()
            .map(|l| l.iter().map(|m| &m["order"]).collect())
    })
    .unwrap_or_else(|| action.get("order").into_iter().collect())
}

/// Why we have no answer to an action, by what the action carries.
fn unsupported_cause(ty: &str, action: &Value, native: &Value) -> Vec<String> {
    if !matches!(ty, "order" | "modify" | "batchModify") {
        let refused = native["status"] == "err";
        return vec![format!(
            "action {ty}{}",
            if refused { " (native refuses)" } else { "" }
        )];
    }
    let l = legs(action);
    let mut c = Vec::new();
    if l.iter().any(|x| x["t"].get("trigger").is_some()) {
        c.push("trigger order".to_owned());
    }
    if l.iter()
        .any(|x| x["r"] == true && x["t"].get("trigger").is_none())
    {
        c.push("reduce-only order".to_owned());
    }
    if action.get("builder").is_some_and(|b| !b.is_null()) {
        c.push("builder approval".to_owned());
    }
    if c.is_empty() {
        c.push(format!("{ty} undecided (native: {})", class(native)));
    }
    c
}

/// Root causes of a different answer: a native refusal we did not give, or a
/// refusal of ours native did not give. Another oid, another fill or a cancel
/// of an order only one side has is a consequence.
fn difference_cause(ty: &str, native: &Value, ours: &Value) -> Vec<String> {
    if matches!(ty, "cancel" | "cancelByCloid") {
        return Vec::new();
    }
    let st = |v: &Value| -> Vec<Option<String>> {
        let one = |s: &Value| {
            s.get("error").and_then(Value::as_str).map(|e| {
                let e = e.split(" asset=").next().unwrap_or(e);
                let e = e.split(", bbo was").next().unwrap_or(e);
                e.to_owned()
            })
        };
        match v["response"]["data"]["statuses"].as_array() {
            Some(a) => a.iter().map(one).collect(),
            None => vec![v["response"].as_str().map(str::to_owned)],
        }
    };
    let mut out = Vec::new();
    for (n, o) in st(native).into_iter().zip(st(ours)) {
        match (n, o) {
            (Some(n), o) if o.as_ref() != Some(&n) => out.push(format!("refusal: {n}")),
            (None, Some(o)) => out.push(format!("we refuse, native accepts: {o}")),
            _ => {}
        }
    }
    out
}

fn top(name: &str, m: &BTreeMap<String, u64>, n: usize) {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1));
    println!("-- {name}");
    for (k, c) in v.into_iter().take(n) {
        println!("{c:>9}  {k}");
    }
}

fn main() -> Result<(), Err> {
    let a: Vec<String> = std::env::args().collect();
    let grids: Vec<AssetGrid> = serde_json::from_str(&std::fs::read_to_string(&a[1])?)?;
    let seed = L4Snapshot::from_json(&std::fs::read_to_string(&a[2])?)?;
    let h0 = seed.height;
    let next = NextOid {
        oid: a[3].parse()?,
        source: "native state file".into(),
    };
    let (mut e, rep) = HlExecEngine::from_snapshot(&grids, &seed, h0, &next)?;
    drop(seed);
    print!("{}", rep.to_text());
    let mut diffs = BlockBatches::<_, BookDiff>::new(BufReader::new(std::fs::File::open(&a[4])?));
    let mut tsv = std::io::BufWriter::new(std::fs::File::create(&a[5])?);
    let (mut exact, mut unsup, mut differ, mut before_first) = (0u64, 0u64, 0u64, None);
    let (mut acts_eq, mut acts_un, mut acts_diff) = (0u64, 0u64, 0u64);
    let (mut un_blocks, mut un_only) = (BTreeMap::new(), 0u64);
    let mut di_first: BTreeMap<String, u64> = BTreeMap::new();
    let mut di_blocks: BTreeMap<String, u64> = BTreeMap::new();
    let trace: u64 = std::env::var("TRACE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut h = h0;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        h += 1;
        let block = hl_block::decode_block(&line)?;
        if block.height != Some(h) {
            return Err(format!("expected height {h}, line has {:?}", block.height).into());
        }
        let d = diffs.next().ok_or("diffs ended")??;
        if d.block_number != h {
            return Err(format!("diffs at {} for block {h}", d.block_number).into());
        }
        let rb = ReplayBlock::new(h, block, Some((d.block_time_ms, d.events)))?;
        let acts = rb.user_actions();
        let out = e.execute_block_bundled(rb.block().time_ns, &acts, &bundle_lens(rb.block()));
        let mut un: HashMap<String, ()> = HashMap::new();
        let mut di: Vec<String> = Vec::new();
        let mut roots: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for ((x, n), o) in acts.iter().zip(rb.native_responses()).zip(&out.results) {
            match o {
                ActionResult::Unsupported => {
                    acts_un += 1;
                    roots.extend(unsupported_cause(x.action_type, x.action, n));
                    un.insert(format!("{} (native: {})", x.action_type, class(n)), ());
                }
                ActionResult::Response(v) if v == n => acts_eq += 1,
                ActionResult::Response(v) => {
                    acts_diff += 1;
                    roots.extend(difference_cause(x.action_type, n, v));
                    di.push(format!("{}: {}", x.action_type, pair(n, v)));
                }
            }
        }
        let (nd, od) = (rb.native_diffs(), out.book_diffs.as_slice());
        if di.is_empty() && un.is_empty() && nd != od {
            let i = nd
                .iter()
                .zip(od)
                .position(|(x, y)| x != y)
                .unwrap_or(nd.len().min(od.len()));
            let k = |d: Option<&BookDiff>| {
                d.map_or("none".to_owned(), |d| {
                    let s = format!("{:?}", d.raw_book_diff);
                    s.split([' ', '(', '{']).next().unwrap_or("").to_owned()
                })
            };
            di.push(format!(
                "book diffs only: native {}, ours {}, same oid {}",
                k(nd.get(i)),
                k(od.get(i)),
                nd.get(i).map(|d| d.oid) == od.get(i).map(|d| d.oid)
            ));
        }
        if h - h0 <= trace && nd != od {
            let i = nd
                .iter()
                .zip(od)
                .position(|(x, y)| x != y)
                .unwrap_or(nd.len().min(od.len()));
            writeln!(
                tsv,
                "{h}\tbook\t{i} of {} / {}\t{:?}\t{:?}",
                nd.len(),
                od.len(),
                nd.get(i),
                od.get(i)
            )?;
        }
        let miss = compare(&rb, &out);
        let verdict = if miss.is_none() {
            exact += 1;
            "exact"
        } else {
            before_first.get_or_insert(h);
            if un.is_empty() {
                differ += 1;
                "differs"
            } else {
                unsup += 1;
                if di.is_empty() {
                    un_only += 1;
                }
                "unsupported"
            }
        };
        for k in un.keys() {
            *un_blocks.entry(k.clone()).or_insert(0) += 1;
        }
        if let Some(k) = di.first() {
            *di_first.entry(k.clone()).or_insert(0) += 1;
        }
        let first = di.first().cloned().unwrap_or_default();
        di.sort();
        di.dedup();
        for k in di {
            *di_blocks.entry(k).or_insert(0) += 1;
        }
        if miss.is_some() && roots.is_empty() {
            roots.insert(if first.starts_with("book diffs") {
                "book changes only".into()
            } else {
                "no root cause found".into()
            });
        }
        // One distance between native's oids and ours through the whole block,
        // and nothing else wrong: the counter was off before the block began.
        let mut off: Vec<i128> = Vec::new();
        for (n, o) in rb.native_responses().iter().zip(&out.results) {
            let oids = |v: &Value| -> Vec<Option<u64>> {
                v["response"]["data"]["statuses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| {
                        s.get("resting")
                            .or_else(|| s.get("filled"))
                            .and_then(|s| s["oid"].as_u64())
                    })
                    .collect()
            };
            if let ActionResult::Response(o) = o {
                off.extend(
                    oids(n)
                        .into_iter()
                        .zip(oids(o))
                        .filter_map(|(a, b)| Some(i128::from(a?) - i128::from(b?))),
                );
            }
        }
        off.sort_unstable();
        off.dedup();
        let counter_off = roots.contains("no root cause found") && off.len() == 1 && off[0] != 0;
        let start = if e.resync_errors() > 0 {
            "start-wrong"
        } else if counter_off {
            "start-counter-wrong"
        } else {
            "start-right"
        };
        let roots: Vec<String> = roots.into_iter().collect();
        writeln!(tsv, "{h}\t{verdict}\t{start}\t{first}\t{}", roots.join("|"))?;
        if miss.is_some() {
            e.resync_block(&rb, &out);
            if let Some(why) = &e.last_resync_error {
                writeln!(tsv, "{h}\tcorrection failed\t{why}")?;
            }
            if h - h0 <= trace {
                for ((x, n), o) in acts.iter().zip(rb.native_responses()).zip(&out.results) {
                    if let ActionResult::Response(v) = o {
                        if v != n {
                            writeln!(
                                tsv,
                                "{h}\ttrace\t{}\t{}\t{}\t{}",
                                x.action_type, x.action, n, v
                            )?;
                        }
                    }
                }
            }
        }
    }
    let n = h - h0;
    println!("blocks {n}: exact {exact}, with an Unsupported answer {unsup} (of these {un_only} with no wrong answer), differ {differ}");
    println!(
        "first miss at {before_first:?}; blocks before it {}",
        before_first.map_or(n, |f| f - h0 - 1)
    );
    println!(
        "actions: equal {acts_eq}, Unsupported {acts_un}, different {acts_diff}; resync errors {}",
        e.resync_errors()
    );
    top("Unsupported, by blocks", &un_blocks, 40);
    top("first difference in the block, by blocks", &di_first, 40);
    top("every kind of difference, by blocks", &di_blocks, 40);
    let legs: BTreeMap<String, u64> = e.undecided_legs().map(|(k, v)| (k.to_owned(), v)).collect();
    top("undecided legs, by legs", &legs, 40);
    if let Some(p) = a.get(6) {
        let c = e.end_check(
            &L4Snapshot::from_json(&std::fs::read_to_string(p)?)?,
            Some(h),
        );
        print!("{}", c.to_text());
    }
    Ok(())
}
