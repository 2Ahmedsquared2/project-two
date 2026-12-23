//! One untimed pass from native's full state at H: which blocks are equal to native's, and why the rest are not.
//! Blocks come on stdin. Usage: `first_count GRIDS SEED NEXT_OID DIFFS OUT_TSV [END]`
//! `FILLS=<file>` also compares native's fills file; `TRACE=n` writes the differences of the first n blocks;
//! `AT=h,h,..` writes everything of those blocks. Traces hold user addresses: keep them on the machine.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};

use hl_node_convert::node::{BlockBatches, BookDiff};
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::engine::{bundle_lens, ActionResult, BlockOutcome, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, FillText, HlExecEngine, NextOid};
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

/// Native's matches in one line of its fills file: the two events of a match
/// share a `tid`. `None` for a match without exactly one taker and one maker.
fn native_fills(line: &Value) -> Vec<Option<FillText>> {
    let mut at: HashMap<u64, usize> = HashMap::new();
    let mut sides: Vec<[Vec<&Value>; 2]> = Vec::new();
    for e in line["events"].as_array().into_iter().flatten() {
        let tid = e[1]["tid"].as_u64().unwrap_or(u64::MAX);
        let i = *at.entry(tid).or_insert_with(|| {
            sides.push([Vec::new(), Vec::new()]);
            sides.len() - 1
        });
        sides[i][usize::from(e[1]["crossed"] != true)].push(&e[1]);
    }
    let text = |v: &Value| v.as_str().map(str::to_owned);
    sides
        .iter()
        .map(|s| match (s[0].as_slice(), s[1].as_slice()) {
            ([t], [m]) => Some(FillText {
                coin: text(&t["coin"])?,
                px: text(&t["px"])?,
                sz: text(&t["sz"])?,
                taker: t["oid"].as_u64()?,
                maker: m["oid"].as_u64()?,
            }),
            _ => None,
        })
        .collect()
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
        if matches!(ty, "cancel" | "cancelByCloid") {
            return vec!["cancel of an order in doubt (trigger or unknown cloid)".into()];
        }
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

/// One block after our run of it.
struct Run<'a> {
    height: u64,
    acts: &'a [UserAction<'a>],
    block: &'a ReplayBlock,
    out: &'a BlockOutcome,
}

/// Why a block is not equal.
#[derive(Default)]
struct Causes {
    unsupported: BTreeSet<String>,
    different: Vec<String>,
    roots: BTreeSet<String>,
}

#[derive(Default)]
struct Totals {
    exact: u64,
    unsupported: u64,
    unsupported_only: u64,
    differ: u64,
    first_miss: Option<u64>,
    acts_equal: u64,
    acts_unsupported: u64,
    acts_different: u64,
    exact_with_fills: u64,
    exact_other_fills: u64,
    unsupported_blocks: BTreeMap<String, u64>,
    first_difference: BTreeMap<String, u64>,
    all_differences: BTreeMap<String, u64>,
}

impl Run<'_> {
    fn answers(&self) -> impl Iterator<Item = (&UserAction<'_>, &Value, &ActionResult)> {
        let both = self.acts.iter().zip(self.block.native_responses());
        both.zip(&self.out.results).map(|((x, n), o)| (x, n, o))
    }

    /// The place of the first book change that differs.
    fn first_change(&self) -> usize {
        let (native, ours) = (self.block.native_diffs(), &self.out.book_diffs);
        let at = native.iter().zip(ours).position(|(x, y)| x != y);
        at.unwrap_or(native.len().min(ours.len()))
    }

    fn causes(&self, totals: &mut Totals) -> Causes {
        let mut c = Causes::default();
        for (x, n, o) in self.answers() {
            match o {
                ActionResult::Unsupported => {
                    totals.acts_unsupported += 1;
                    c.roots
                        .extend(unsupported_cause(x.action_type, x.action, n));
                    c.unsupported
                        .insert(format!("{} (native: {})", x.action_type, class(n)));
                }
                ActionResult::Response(v) if v == n => totals.acts_equal += 1,
                ActionResult::Response(v) => {
                    totals.acts_different += 1;
                    c.roots.extend(difference_cause(x.action_type, n, v));
                    c.different
                        .push(format!("{}: {}", x.action_type, pair(n, v)));
                }
            }
        }
        let (native, ours) = (self.block.native_diffs(), self.out.book_diffs.as_slice());
        if c.different.is_empty() && c.unsupported.is_empty() && native != ours {
            let i = self.first_change();
            let kind = |d: Option<&BookDiff>| {
                d.map_or("none".to_owned(), |d| {
                    let text = format!("{:?}", d.raw_book_diff);
                    text.split([' ', '(', '{']).next().unwrap_or("").to_owned()
                })
            };
            c.different.push(format!(
                "book diffs only: native {}, ours {}, same oid {}",
                kind(native.get(i)),
                kind(ours.get(i)),
                native.get(i).map(|d| d.oid) == ours.get(i).map(|d| d.oid)
            ));
        }
        c
    }

    /// (native, ours) for every leg to which both print an oid.
    fn oid_pairs(&self) -> Vec<(u64, u64)> {
        let oids = |v: &Value| -> Vec<Option<u64>> {
            let list = v["response"]["data"]["statuses"].as_array();
            let of = |s: &Value| {
                let placed = s.get("resting").or_else(|| s.get("filled"));
                placed.and_then(|s| s["oid"].as_u64())
            };
            list.into_iter().flatten().map(of).collect()
        };
        let mut pairs = Vec::new();
        for (_, n, o) in self.answers() {
            if let ActionResult::Response(o) = o {
                let both = oids(n).into_iter().zip(oids(o));
                pairs.extend(both.filter_map(|(a, b)| Some((a?, b?))));
            }
        }
        pairs
    }

    /// Everything of the block, for a reader.
    fn dump(
        &self,
        tsv: &mut impl Write,
        native: &[Option<FillText>],
        ours: &[FillText],
    ) -> Result<(), Err> {
        let h = self.height;
        for (x, n, o) in self.answers() {
            let user = x.user.unwrap_or("none");
            writeln!(
                tsv,
                "{h}\taction\t{}\t{user}\t{}\t{n}\t{o:?}",
                x.action_type, x.action
            )?;
        }
        for d in self.block.native_diffs() {
            writeln!(tsv, "{h}\tnative diff\t{d:?}")?;
        }
        for d in &self.out.book_diffs {
            writeln!(tsv, "{h}\tour diff\t{d:?}")?;
        }
        writeln!(tsv, "{h}\tfills\t{native:?}\t{ours:?}")?;
        Ok(())
    }

    fn trace_book(&self, tsv: &mut impl Write) -> Result<(), Err> {
        let (native, ours) = (self.block.native_diffs(), self.out.book_diffs.as_slice());
        if native != ours {
            let i = self.first_change();
            writeln!(
                tsv,
                "{}\tbook\t{i} of {} / {}\t{:?}\t{:?}",
                self.height,
                native.len(),
                ours.len(),
                native.get(i),
                ours.get(i)
            )?;
        }
        Ok(())
    }

    fn trace_answers(&self, tsv: &mut impl Write) -> Result<(), Err> {
        for (x, n, o) in self.answers() {
            match o {
                ActionResult::Response(v) if v != n => writeln!(
                    tsv,
                    "{}\ttrace\t{}\t{}\t{n}\t{v}",
                    self.height, x.action_type, x.action
                )?,
                _ => {}
            }
        }
        Ok(())
    }
}

impl Totals {
    /// Counts the block and names its verdict and first difference.
    fn count(
        &mut self,
        h: u64,
        equal: bool,
        fills: &str,
        c: &mut Causes,
    ) -> (&'static str, String) {
        let verdict = if equal {
            self.exact += 1;
            self.exact_with_fills += u64::from(fills == "fills equal");
            self.exact_other_fills += u64::from(fills == "fills differ");
            "exact"
        } else {
            self.first_miss.get_or_insert(h);
            if c.unsupported.is_empty() {
                self.differ += 1;
                "differs"
            } else {
                self.unsupported += 1;
                self.unsupported_only += u64::from(c.different.is_empty());
                "unsupported"
            }
        };
        for k in &c.unsupported {
            *self.unsupported_blocks.entry(k.clone()).or_insert(0) += 1;
        }
        let first = c.different.first().cloned();
        if let Some(k) = &first {
            *self.first_difference.entry(k.clone()).or_insert(0) += 1;
        }
        let first = first.unwrap_or_default();
        for k in c.different.drain(..).collect::<BTreeSet<_>>() {
            *self.all_differences.entry(k).or_insert(0) += 1;
        }
        if !equal && c.roots.is_empty() {
            c.roots.insert(if first.starts_with("book diffs") {
                "book changes only".into()
            } else {
                "no root cause found".into()
            });
        }
        (verdict, first)
    }

    fn print(&self, blocks: u64, h0: u64, e: &HlExecEngine) {
        println!(
            "blocks {blocks}: exact {}, with an Unsupported answer {} (of these {} with no wrong answer), differ {}",
            self.exact, self.unsupported, self.unsupported_only, self.differ
        );
        println!(
            "first miss at {:?}; blocks before it {}",
            self.first_miss,
            self.first_miss.map_or(blocks, |f| f - h0 - 1)
        );
        println!(
            "actions: equal {}, Unsupported {}, different {}; resync errors {}",
            self.acts_equal,
            self.acts_unsupported,
            self.acts_different,
            e.resync_errors()
        );
        println!(
            "exact blocks with native's fills too {}, with other fills {}",
            self.exact_with_fills, self.exact_other_fills
        );
        top("Unsupported, by blocks", &self.unsupported_blocks, 40);
        top(
            "first difference in the block, by blocks",
            &self.first_difference,
            40,
        );
        top(
            "every kind of difference, by blocks",
            &self.all_differences,
            40,
        );
        let legs = e.undecided_legs().map(|(k, v)| (k.to_owned(), v));
        top("undecided legs, by legs", &legs.collect(), 40);
    }
}

/// Which start the block had, and the distance of the counters at the first
/// oid both sides print.
fn start_group(pairs: &[(u64, u64)], no_cause: bool, book_wrong: bool) -> (&'static str, i128) {
    let distance = |&(n, o): &(u64, u64)| i128::from(n) - i128::from(o);
    let at_first = pairs.iter().min().map_or(0, distance);
    // One distance through the whole block, and nothing else wrong: the
    // counter was off before the block began.
    let one = pairs.iter().all(|x| distance(x) == at_first);
    let group = if book_wrong {
        "start-wrong"
    } else if no_cause && one && at_first != 0 {
        "start-counter-wrong"
    } else if at_first != 0 {
        // The counter was wrong, or an earlier leg of this block spent oids
        // we did not.
        "start-counter-unsure"
    } else {
        "start-right"
    };
    (group, at_first)
}

/// Native's matches of block `h`, the next line of its fills file.
fn next_fills(
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    h: u64,
) -> Result<Vec<Option<FillText>>, Err> {
    let v: Value = serde_json::from_str(&lines.next().ok_or("fills ended")??)?;
    if v["block_number"].as_u64() != Some(h) {
        return Err(format!("fills at {} for block {h}", v["block_number"]).into());
    }
    Ok(native_fills(&v))
}

/// The files and switches of one pass.
struct Pass<W> {
    tsv: W,
    fills: Option<std::io::Lines<BufReader<std::fs::File>>>,
    trace_to: u64,
    at: Vec<u64>,
    totals: Totals,
}

impl<W: Write> Pass<W> {
    fn block(&mut self, e: &mut HlExecEngine, h: u64, rb: &ReplayBlock) -> Result<(), Err> {
        let acts = rb.user_actions();
        let out = e.execute_block_bundled(rb.block().time_ns, &acts, &bundle_lens(rb.block()));
        let run = Run {
            height: h,
            acts: &acts,
            block: rb,
            out: &out,
        };
        let ours = e.last_fills();
        let mut fills = "not compared";
        let mut native = Vec::new();
        if let Some(lines) = self.fills.as_mut() {
            native = next_fills(lines, h)?;
            let same = native.iter().map(Option::as_ref).eq(ours.iter().map(Some));
            fills = if same { "fills equal" } else { "fills differ" };
        }
        if self.at.contains(&h) {
            run.dump(&mut self.tsv, &native, &ours)?;
        }
        if h <= self.trace_to {
            run.trace_book(&mut self.tsv)?;
        }
        let mut causes = run.causes(&mut self.totals);
        let equal = compare(rb, &out).is_none();
        let (verdict, first) = self.totals.count(h, equal, fills, &mut causes);
        let no_cause = causes.roots.contains("no root cause found");
        let (start, distance) = start_group(&run.oid_pairs(), no_cause, e.resync_errors() > 0);
        let roots: Vec<String> = causes.roots.into_iter().collect();
        writeln!(
            self.tsv,
            "{h}\t{verdict}\t{start}\t{first}\t{}\t{}\t{}\t{}\t{}\t{fills}\t{distance}",
            roots.join("|"),
            acts.len(),
            acts.iter().map(|x| legs(x.action).len()).sum::<usize>(),
            rb.native_diffs().len(),
            native.len()
        )?;
        if !equal {
            e.resync_block(rb, &out);
            if let Some(why) = &e.last_resync_error {
                writeln!(self.tsv, "{h}\tcorrection failed\t{why}")?;
            }
            if h <= self.trace_to {
                run.trace_answers(&mut self.tsv)?;
            }
        }
        Ok(())
    }
}

fn main() -> Result<(), Err> {
    let args: Vec<String> = std::env::args().collect();
    let grids: Vec<AssetGrid> = serde_json::from_str(&std::fs::read_to_string(&args[1])?)?;
    let seed = L4Snapshot::from_json(&std::fs::read_to_string(&args[2])?)?;
    let h0 = seed.height;
    let next = NextOid {
        oid: args[3].parse()?,
        source: "native state file".into(),
    };
    let (mut e, report) = HlExecEngine::from_snapshot(&grids, &seed, h0, &next)?;
    drop(seed);
    print!("{}", report.to_text());
    let open = |p: &str| std::fs::File::open(p).map(BufReader::new);
    let mut diffs = BlockBatches::<_, BookDiff>::new(open(&args[4])?);
    let env = |k: &str| std::env::var(k).ok();
    let trace = env("TRACE").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut pass = Pass {
        tsv: std::io::BufWriter::new(std::fs::File::create(&args[5])?),
        fills: env("FILLS")
            .map(|p| open(&p))
            .transpose()?
            .map(BufRead::lines),
        trace_to: h0 + trace,
        at: env("AT")
            .map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect())
            .unwrap_or_default(),
        totals: Totals::default(),
    };
    let mut h = h0;
    for line in std::io::stdin().lock().lines() {
        h += 1;
        let block = hl_block::decode_block(&line?)?;
        if block.height != Some(h) {
            return Err(format!("expected height {h}, line has {:?}", block.height).into());
        }
        let d = diffs.next().ok_or("diffs ended")??;
        if d.block_number != h {
            return Err(format!("diffs at {} for block {h}", d.block_number).into());
        }
        let rb = ReplayBlock::new(h, block, Some((d.block_time_ms, d.events)))?;
        pass.block(&mut e, h, &rb)?;
    }
    pass.tsv.flush()?;
    pass.totals.print(h - h0, h0, &e);
    let mut bad = e.resync_errors() > 0;
    if let Some(p) = args.get(6) {
        let end = L4Snapshot::from_json(&std::fs::read_to_string(p)?)?;
        let check = e.end_check(&end, Some(h));
        print!("{}", check.to_text());
        bad |= !check.passed();
    } else {
        println!("end check: not run");
    }
    if bad {
        return Err("a correction or the end check failed".into());
    }
    Ok(())
}
