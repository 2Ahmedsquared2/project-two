//! One untimed pass from native's full state at H: which blocks are equal to native's, and why the rest are not.
//! Blocks come on stdin. Usage: `first_count GRIDS SEED NEXT_OID DIFFS OUT_TSV [END]`
//! `FILLS=<file>` also compares native's fills file; `TRACE=n` writes the differences of the first n blocks;
//! `ACCOUNTS=<file>` seeds account facts (`p2_node::accounts::AccountSeed`).
//! `ADDRESSES=<file>` seeds every address of the state file (`p2_node::signer::KnownAddresses`).
//! `MARGIN_DUMP=<file>` writes the margin state of the followed accounts after the last block. The tsv has a
//! row `margin` for every leg whose margin answer is not native's and a row `margin legs` with the block's counts.
//! `CEILING=account` is a diagnostic, not a count: legs native refuses for the account's margin, spot balance, number of
//! open orders or open interest cap get native's refusal as given, everything else is computed. Never report it as exact.
//! `AT=h,h,..` writes everything of those blocks. Traces hold user addresses: keep them on the machine.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};

use hl_node_convert::node::{BlockBatches, BookDiff};
use hl_node_convert::snapshot::L4Snapshot;
use p2_node::accounts::NativeFill;
use p2_node::checks::FillAmounts;
use p2_node::engine::{bundle_lens, ActionResult, BlockOutcome, Engine, UserAction};
use p2_node::hl_exec_engine::{AssetGrid, FillText, HlExecEngine, NextOid};
use p2_node::replay::{compare, ReplayBlock};
use p2_node::signer::KnownAddresses;
use p2_node::twap::SliceCheck;
use serde::Deserialize;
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
/// share a `tid`. On an outcome market a match with a maker on the partner
/// coin has two tids, the maker's event and the taker's next to each other
/// (794 of 794 recorded): it is told in the taker's coin at the taker's
/// price. `None` for a match without exactly one taker and one maker.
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
    let told = |t: &Value, m: &Value| {
        Some(FillText {
            coin: text(&t["coin"])?,
            px: text(&t["px"])?,
            sz: text(&t["sz"])?,
            taker: t["oid"].as_u64()?,
            maker: m["oid"].as_u64()?,
        })
    };
    let outcome = |v: &Value| v["coin"].as_str().is_some_and(|c| c.starts_with('#'));
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(s) = sides.get(i) {
        i += 1;
        let next = sides.get(i).map(|n| (n[0].as_slice(), n[1].as_slice()));
        let pair = match (s[0].as_slice(), s[1].as_slice(), next) {
            ([t], [m], _) => {
                out.push(told(t, m));
                continue;
            }
            ([t], [], Some(([], [m]))) | ([], [m], Some(([t], []))) => Some((t, m)),
            _ => None,
        };
        let across = |(t, m): &(&&Value, &&Value)| {
            outcome(t)
                && outcome(m)
                && t["coin"] != m["coin"]
                && t["sz"] == m["sz"]
                && t["hash"] == m["hash"]
        };
        match pair.filter(across) {
            Some((t, m)) => {
                out.push(told(t, m));
                i += 1;
            }
            None => out.push(None),
        }
    }
    out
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

/// The refusals that need the account's state, by a part of native's text.
const ACCOUNT_CHECKS: [&str; 4] = [
    "Insufficient margin",
    "Insufficient spot balance",
    "Too many open orders",
    "open interest is at cap",
];

fn account_refusal(status: &Value) -> bool {
    let text = status["error"]
        .as_str()
        .or_else(|| status["response"].as_str());
    text.is_some_and(|t| ACCOUNT_CHECKS.iter().any(|c| t.contains(c)))
}

/// Native spends two order ids on these refusals and one on the open interest
/// cap (order legs of blocks 1232430001 to 1232440000).
fn spends_two(status: &Value) -> bool {
    status["error"]
        .as_str()
        .is_some_and(|t| account_refusal(status) && !t.contains("open interest is at cap"))
}

/// What an answer says of one leg, for the margin refusal's own count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LegSays {
    Margin,
    Placed,
    Other,
}

/// One entry per leg of an `order`, `modify` or `batchModify`.
fn leg_says(response: &Value, legs: usize) -> Vec<LegSays> {
    let of_text = |t: &str| {
        if t.contains("Insufficient margin") {
            LegSays::Margin
        } else {
            LegSays::Other
        }
    };
    if let Some(t) = response["response"].as_str() {
        return vec![of_text(t); legs];
    }
    let list = listed(response);
    if list.is_empty() {
        // A single `modify` that went through answers `default`.
        let ok = response["status"] == "ok";
        return vec![if ok { LegSays::Placed } else { LegSays::Other }; legs];
    }
    let one = |s: &Value| match s["error"].as_str() {
        Some(t) => of_text(t),
        None if s.get("resting").or_else(|| s.get("filled")).is_some() => LegSays::Placed,
        None => LegSays::Other,
    };
    list.iter().map(one).collect()
}

/// The margin refusal leg by leg, in the run as it is: our own answers stay
/// in the state until native's block corrects them.
#[derive(Default)]
struct MarginCount {
    /// Native refused for margin and so did we.
    refused: u64,
    /// Native refused for margin, we answered something else.
    missed: u64,
    /// Native placed the leg, we refused it for margin.
    wrong: u64,
    /// Native placed the leg, and we did not refuse it for margin.
    placed: u64,
    /// We refused for margin where native refused for another reason.
    other: u64,
    /// Legs native refused for margin in actions we gave no answer to.
    unanswered_refused: u64,
    /// Legs native placed in actions we gave no answer to.
    unanswered_placed: u64,
    /// This block's legs answered otherwise than native: what, whose, asset,
    /// native's and our answer.
    notes: Vec<(&'static str, String, u64, String)>,
    /// This block's own counts, in the order of the fields above.
    block: [u64; 7],
}

impl MarginCount {
    /// Writes the block's rows and adds its counts to the totals.
    fn flush(&mut self, h: u64, tsv: &mut impl Write) -> Result<(), Err> {
        for (what, who, asset, texts) in self.notes.drain(..) {
            writeln!(tsv, "{h}\tmargin\t{what}\t{who}\t{asset}\t{texts}")?;
        }
        let block = std::mem::take(&mut self.block);
        if block != [0; 7] {
            let [refused, missed, wrong, placed, other, no_refused, no_placed] = block;
            self.refused += refused;
            self.missed += missed;
            self.wrong += wrong;
            self.placed += placed;
            self.other += other;
            self.unanswered_refused += no_refused;
            self.unanswered_placed += no_placed;
            writeln!(
                tsv,
                "{h}\tmargin legs\t{refused}\t{missed}\t{wrong}\t{placed}\t{other}\t{no_refused}\t{no_placed}"
            )?;
        }
        Ok(())
    }

    fn add(&mut self, x: &UserAction<'_>, native: &Value, ours: &ActionResult) {
        if !matches!(x.action_type, "order" | "modify" | "batchModify") {
            return;
        }
        let n = legs(x.action).len();
        let says = leg_says(native, n);
        let ActionResult::Response(ours) = ours else {
            for s in says {
                self.block[5] += u64::from(s == LegSays::Margin);
                self.block[6] += u64::from(s == LegSays::Placed);
            }
            return;
        };
        let who = x.vault_address.or(x.user).unwrap_or_default();
        let assets = legs(x.action).into_iter().map(|l| l["a"].as_u64());
        let text = |v: &Value, i: usize| {
            let leg = listed(v).get(i).unwrap_or(&v["response"]);
            let t = leg["error"].as_str().or_else(|| leg.as_str());
            let t = t.map_or_else(|| leg.to_string(), str::to_owned);
            let kind = t.split(" asset=").next().unwrap_or_default();
            kind.chars().take(60).collect::<String>()
        };
        let both = says.into_iter().zip(leg_says(ours, n)).zip(assets);
        for (i, ((n, o), a)) in both.enumerate() {
            let (at, note) = match (n, o) {
                (LegSays::Margin, LegSays::Margin) => (0, None),
                (LegSays::Margin, _) => (1, Some("missed")),
                (LegSays::Placed, LegSays::Margin) => (2, Some("wrong")),
                (LegSays::Placed, _) => (3, None),
                (LegSays::Other, LegSays::Margin) => (4, Some("other")),
                (LegSays::Other, _) => continue,
            };
            self.block[at] += 1;
            if let Some(note) = note {
                let texts = format!("{} / {}", text(native, i), text(ours, i));
                let asset = a.unwrap_or(u64::MAX);
                self.notes.push((note, who.to_owned(), asset, texts));
            }
        }
    }
}

/// Order legs on the coins of outcomes (asset 100,000,000 and up), by how
/// our answer compares with native's. The answer only: fills and diffs are
/// compared by block.
#[derive(Default)]
struct OutcomeLegs {
    right: u64,
    /// Wrong only in the order id.
    oid_only: u64,
    wrong: u64,
    unanswered: u64,
    kinds: BTreeMap<String, u64>,
    /// This block's wrong legs.
    notes: Vec<String>,
}

impl OutcomeLegs {
    fn add(&mut self, x: &UserAction<'_>, native: &Value, ours: &ActionResult) {
        if !matches!(x.action_type, "order" | "modify" | "batchModify") {
            return;
        }
        let on_outcome = |l: &&Value| l["a"].as_u64().is_some_and(|a| a >= 100_000_000);
        // A leg's own status, or the action's answer when it lists none.
        let said = |v: &Value, i: usize| listed(v).get(i).unwrap_or(&v["response"]).clone();
        let kind = |s: &Value| match s {
            Value::Object(o) if o.contains_key("type") => "default".to_owned(),
            Value::String(e) => class(&serde_json::json!({ "response": e })),
            s => class(&serde_json::json!({"response":{"data":{"statuses":[s]}}})),
        };
        let no_oid = |mut s: Value| {
            for k in ["resting", "filled"] {
                if let Some(o) = s.get_mut(k).and_then(Value::as_object_mut) {
                    o.remove("oid");
                }
            }
            s
        };
        for (i, _) in legs(x.action)
            .iter()
            .enumerate()
            .filter(|(_, l)| on_outcome(l))
        {
            let ActionResult::Response(ours) = ours else {
                self.unanswered += 1;
                continue;
            };
            let (n, o) = (said(native, i), said(ours, i));
            if n == o {
                self.right += 1;
                continue;
            }
            let texts = format!("native {}, ours {}", kind(&n), kind(&o));
            if no_oid(n) == no_oid(o) {
                self.oid_only += 1;
            } else {
                self.wrong += 1;
                *self.kinds.entry(texts.clone()).or_default() += 1;
                self.notes.push(texts);
            }
        }
    }

    fn flush(&mut self, h: u64, tsv: &mut impl Write) -> Result<(), Err> {
        for note in self.notes.drain(..) {
            writeln!(tsv, "{h}\toutcome leg\t{note}")?;
        }
        Ok(())
    }
}

fn listed(response: &Value) -> &[Value] {
    let list = response["response"]["data"]["statuses"].as_array();
    list.map_or(&[], Vec::as_slice)
}

/// Turns a leg into one that is refused after it took its oid, in the same
/// pass: a post-only bid far above the market or an IOC ask far above it.
fn refuse_leg(leg: &mut Value) {
    let post_only = leg["t"]["limit"]["tif"] == "Alo";
    leg["b"] = post_only.into();
    leg["p"] = "90000000".into();
    leg["r"] = false.into();
    leg["t"] = serde_json::json!({"limit":{"tif": if post_only { "Alo" } else { "Ioc" }}});
    leg["c"] = Value::Null;
}

/// An action with every leg native refused on an account check made harmless,
/// and the places of the legs added to spend the second id. A modify gets no
/// second leg, so our counter stays one behind there.
struct Given {
    action: Value,
    added: Vec<usize>,
}

/// `None` when native refused no leg on an account check.
fn without_refused(x: &UserAction<'_>, native: &Value) -> Option<Given> {
    let mut action = x.action.clone();
    let mut added = Vec::new();
    match x.action_type {
        "modify" if account_refusal(native) => refuse_leg(&mut action["order"]),
        "batchModify" if listed(native).iter().any(account_refusal) => {
            for (i, _) in refused(native) {
                refuse_leg(&mut action["modifies"][i]["order"]);
            }
        }
        "order" if listed(native).iter().any(account_refusal) => {
            let legs = action["orders"].as_array_mut()?;
            for (i, status) in refused(native) {
                let at = i + added.len();
                refuse_leg(legs.get_mut(at)?);
                if spends_two(status) {
                    legs.insert(at + 1, legs[at].clone());
                    added.push(at + 1);
                }
            }
        }
        _ => return None,
    }
    Some(Given { action, added })
}

fn refused(native: &Value) -> impl Iterator<Item = (usize, &Value)> {
    let legs = listed(native).iter().enumerate();
    legs.filter(|(_, s)| account_refusal(s))
}

/// Puts native's account refusals into our answer where we refused as well.
fn give_refusals(native: &Value, added: &[usize], ours: &mut Value) {
    if account_refusal(native) && ours["status"] == "err" {
        *ours = native.clone();
        return;
    }
    let Some(list) = ours
        .pointer_mut("/response/data/statuses")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for &i in added.iter().rev() {
        list.remove(i);
    }
    for (n, o) in listed(native).iter().zip(list) {
        if account_refusal(n) && o.get("error").is_some() {
            *o = n.clone();
        }
    }
}

fn refusal_text(s: &Value) -> Option<String> {
    let text = s["error"].as_str().or_else(|| s["response"].as_str())?;
    let text = text.split(" asset=").next()?.split(", bbo was").next()?;
    Some(
        text.chars()
            .map(|c| if c.is_ascii_digit() { '9' } else { c })
            .collect(),
    )
}

/// What differs in an answer, at its first leg that differs.
fn first_leg(ty: &str, native: &Value, ours: &Value) -> String {
    let legs = listed(native).iter().zip(listed(ours));
    let (n, o) = legs
        .into_iter()
        .find(|(n, o)| n != o)
        .unwrap_or((native, ours));
    let oid = |s: &Value| {
        s.get("resting")
            .or_else(|| s.get("filled"))
            .and_then(|s| s["oid"].as_u64())
    };
    let kind = |s: &Value| s.as_object().and_then(|m| m.keys().next().cloned());
    match (refusal_text(n), refusal_text(o)) {
        (Some(n), _) => format!("{ty}: native refuses: {n}"),
        (None, Some(o)) => format!("{ty}: we refuse, native does not: {o}"),
        (None, None) => match (oid(n), oid(o)) {
            (Some(a), Some(b)) if a > b && kind(n) == kind(o) => {
                format!("{ty}: our order id is behind")
            }
            (Some(a), Some(b)) if a < b && kind(n) == kind(o) => {
                format!("{ty}: our order id is ahead")
            }
            _ => format!("{ty}: other answer: native {}, ours {}", class(n), class(o)),
        },
    }
}

/// The pass of native's three inside a bundle in which an action runs.
fn pass_of(x: &UserAction<'_>) -> u8 {
    if matches!(x.action_type, "cancel" | "cancelByCloid") {
        return 1;
    }
    u8::from(
        legs(x.action)
            .iter()
            .any(|l| l["t"]["limit"]["tif"] != "Alo"),
    ) * 2
}

/// The refusals of `hl_exec::checks`, by a part of native's text.
const RULES: [&str; 4] = [
    "Too many open orders",
    "Cannot increase position when open interest is at cap",
    "Cannot flip position when open interest is at cap",
    "Insufficient spot balance",
];

/// Legs of one rule: what native said against what we said.
#[derive(Clone, Copy, Default)]
struct RuleLegs {
    native: u64,
    same: u64,
    other_answer: u64,
    no_answer: u64,
    wrong_accepted: u64,
    wrong_other_refusal: u64,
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
    /// Blocks with more than 25 actions, and those of them that are equal.
    busy: u64,
    busy_equal: u64,
    slices: SliceCheck,
    margin: MarginCount,
    outcome: OutcomeLegs,
    first_wrong: BTreeMap<String, u64>,
    unsupported_blocks: BTreeMap<String, u64>,
    first_difference: BTreeMap<String, u64>,
    all_differences: BTreeMap<String, u64>,
    rules: [RuleLegs; 4],
    rule_misses: BTreeMap<String, u64>,
}

impl Run<'_> {
    fn answers(&self) -> impl Iterator<Item = (&UserAction<'_>, &Value, &ActionResult)> {
        let both = self.acts.iter().zip(self.block.native_responses());
        both.zip(&self.out.results).map(|((x, n), o)| (x, n, o))
    }

    /// Counts, per rule, the legs native refused for it and the legs we did.
    fn rule_legs(
        &self,
        rules: &mut [RuleLegs; 4],
        misses: &mut BTreeMap<String, u64>,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let text = |s: &Value| s["error"].as_str().map(str::to_owned);
        // The answer without the asset, or the kind of an accepted leg.
        let kind = |s: Option<&Value>| -> String {
            let Some(s) = s else {
                return "nothing".to_owned();
            };
            let e = s["error"]
                .as_str()
                .map(|e| e.split(" asset=").next().unwrap_or(e).to_owned());
            let key = s.as_object().and_then(|o| o.keys().next().cloned());
            e.or(key).unwrap_or_else(|| s.to_string())
        };
        for (_, n, o) in self.answers() {
            let native = listed(n);
            let ours = match o {
                ActionResult::Response(v) => Some(listed(v)),
                ActionResult::Unsupported => None,
            };
            for (i, s) in native.iter().enumerate() {
                let theirs = text(s);
                let our = ours.and_then(|l| l.get(i)).and_then(text);
                for (rule, t) in RULES.iter().zip(rules.iter_mut()) {
                    let refused = theirs.as_ref().is_some_and(|e| e.contains(rule));
                    let we = our.as_ref().is_some_and(|e| e.contains(rule));
                    t.native += u64::from(refused);
                    t.same += u64::from(refused && we);
                    t.other_answer += u64::from(refused && !we && ours.is_some());
                    t.no_answer += u64::from(refused && ours.is_none());
                    t.wrong_accepted += u64::from(we && theirs.is_none());
                    t.wrong_other_refusal += u64::from(we && !refused && theirs.is_some());
                    if ours.is_some() && refused != we {
                        let o = kind(ours.and_then(|l| l.get(i)));
                        let line = format!("native: {}; ours: {o}", kind(Some(s)));
                        *misses.entry(line.clone()).or_default() += 1;
                        lines.push(line);
                    }
                }
            }
        }
        lines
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

    /// The first action, in the order native runs them, that we answer wrong
    /// or not at all.
    fn first_wrong(&self) -> String {
        let mut order: Vec<(usize, u8, usize)> = Vec::new();
        for (j, &len) in bundle_lens(self.block.block()).iter().enumerate() {
            for _ in 0..len {
                let i = order.len();
                order.push((j, pass_of(&self.acts[i]), i));
            }
        }
        order.sort_unstable();
        for (_, _, i) in order {
            let (x, n) = (&self.acts[i], &self.block.native_responses()[i]);
            match &self.out.results[i] {
                ActionResult::Unsupported => {
                    let why = unsupported_cause(x.action_type, x.action, n);
                    return format!("Unsupported: {}", why.join(" + "));
                }
                ActionResult::Response(v) if v != n => return first_leg(x.action_type, n, v),
                ActionResult::Response(_) => {}
            }
        }
        if self.block.native_diffs() == self.out.book_diffs {
            return "none".into();
        }
        "book changes only".into()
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

    fn print(&self, blocks: u64, h0: u64, e: &HlExecEngine, ceiling: bool) {
        let m = &self.margin;
        println!(
            "margin legs in answered actions: native refused {} (we too {}, missed {}), native placed {} (we refused {}); we refused where native refused otherwise {}; in unanswered actions: native refused {}, placed {}",
            m.refused + m.missed, m.refused, m.missed, m.placed + m.wrong, m.wrong, m.other,
            m.unanswered_refused, m.unanswered_placed
        );
        let oc = &self.outcome;
        println!(
            "outcome legs (answer only): right {}, wrong {}, wrong in the order id only {}, unanswered {}",
            oc.right, oc.wrong, oc.oid_only, oc.unanswered
        );
        top(
            "outcome legs answered otherwise than native, by legs",
            &oc.kinds,
            20,
        );
        let name = if ceiling {
            println!("CEILING, NOT A RESULT: native's account refusals were taken as given");
            "equal with native's refusals given"
        } else {
            "exact"
        };
        println!(
            "blocks {blocks}: {name} {}, with an Unsupported answer {} (of these {} with no wrong answer), differ {}",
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
            "{name}: blocks with native's fills too {}, with other fills {}",
            self.exact_with_fills, self.exact_other_fills
        );
        println!(
            "blocks with more than 25 actions {}: {name} {}",
            self.busy, self.busy_equal
        );
        let s = &self.slices;
        println!(
            "TWAP slices: equal {}, sent and unfilled {}, other size {}, only native {}, only ours {}",
            s.equal,
            s.unfilled,
            s.other_size.len(),
            s.only_native.len(),
            s.only_ours.len()
        );
        top(
            "first wrong action of the block, right starts only, by blocks",
            &self.first_wrong,
            40,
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
        for (rule, t) in RULES.iter().zip(&self.rules) {
            println!(
                "rule {rule}: native refused {} legs: same answer {}, another answer of ours {}, no answer {}; \
                 our refusals native did not give: {} where it accepted, {} where it refused otherwise",
                t.native, t.same, t.other_answer, t.no_answer, t.wrong_accepted, t.wrong_other_refusal
            );
        }
        top(
            "legs of the account rules answered otherwise than native, by legs",
            &self.rule_misses,
            40,
        );
        let legs = e.abstained_legs().map(|(k, v)| (k.to_owned(), v));
        top(
            "legs an account rule left unanswered, by legs",
            &legs.collect(),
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

/// The matches of a block as text, each side of them, and their amounts.
type BlockFills = (Vec<Option<FillText>>, Vec<NativeFill>, Vec<FillAmounts>);

/// Native's matches of block `h`, the next line of its fills file, and
/// each side of them.
fn next_fills(
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    h: u64,
) -> Result<BlockFills, Err> {
    let v: Value = serde_json::from_str(&lines.next().ok_or("fills ended")??)?;
    if v["block_number"].as_u64() != Some(h) {
        return Err(format!("fills at {} for block {h}", v["block_number"]).into());
    }
    let mut sides = Vec::new();
    let mut amounts = Vec::new();
    for x in v["events"].as_array().into_iter().flatten() {
        let mut f = NativeFill::deserialize(&x[1])?;
        x[0].as_str().unwrap_or_default().clone_into(&mut f.user);
        let mut a = FillAmounts::deserialize(&x[1])?;
        a.user.clone_from(&f.user);
        sides.push(f);
        amounts.push(a);
    }
    Ok((native_fills(&v), sides, amounts))
}

/// The files and switches of one pass.
struct Pass<W> {
    tsv: W,
    fills: Option<std::io::Lines<BufReader<std::fs::File>>>,
    trace_to: u64,
    at: Vec<u64>,
    ceiling: bool,
    totals: Totals,
    /// The engine's abstentions before this block.
    abstained: BTreeMap<&'static str, u64>,
}

impl<W: Write> Pass<W> {
    /// The rows of the account rules for one block: answers that are not
    /// native's, and the legs left without one.
    fn rule_rows(&mut self, e: &HlExecEngine, h: u64, run: &Run<'_>) -> Result<(), Err> {
        for line in run.rule_legs(&mut self.totals.rules, &mut self.totals.rule_misses) {
            writeln!(self.tsv, "{h}\trule miss\t{line}")?;
        }
        let now: BTreeMap<&'static str, u64> = e.abstained_legs().collect();
        let new: Vec<String> = now
            .iter()
            .filter_map(|(k, n)| {
                let d = n - self.abstained.get(k).copied().unwrap_or(0);
                (d > 0).then(|| format!("{k} = {d}"))
            })
            .collect();
        if !new.is_empty() {
            writeln!(self.tsv, "{h}\tabstained\t{}", new.join("; "))?;
        }
        self.abstained = now;
        Ok(())
    }

    fn block(&mut self, e: &mut HlExecEngine, h: u64, rb: &ReplayBlock) -> Result<(), Err> {
        let acts = rb.user_actions();
        let natives = rb.native_responses();
        let both = acts.iter().zip(natives);
        let given: Vec<Option<Given>> = both
            .map(|(x, n)| self.ceiling.then(|| without_refused(x, n)).flatten())
            .collect();
        let mut input = acts.clone();
        for (x, given) in input.iter_mut().zip(&given) {
            if let Some(g) = given {
                x.action = &g.action;
            }
        }
        let mut out = e.execute_block_bundled(rb.block().time_ns, &input, &bundle_lens(rb.block()));
        for ((g, n), o) in given.iter().zip(natives).zip(&mut out.results) {
            if let (Some(g), ActionResult::Response(o)) = (g, o) {
                give_refusals(n, &g.added, o);
            }
        }
        for ((x, n), o) in acts.iter().zip(natives).zip(&out.results) {
            self.totals.margin.add(x, n, o);
            self.totals.outcome.add(x, n, o);
        }
        self.totals.margin.flush(h, &mut self.tsv)?;
        self.totals.outcome.flush(h, &mut self.tsv)?;
        let run = Run {
            height: h,
            acts: &acts,
            block: rb,
            out: &out,
        };
        let ours = e.last_fills();
        let mut fills = "not compared";
        let mut native = Vec::new();
        let mut sides = Vec::new();
        let mut amounts = Vec::new();
        if let Some(lines) = self.fills.as_mut() {
            (native, sides, amounts) = next_fills(lines, h)?;
            let same = native.iter().map(Option::as_ref).eq(ours.iter().map(Some));
            fills = if same { "fills equal" } else { "fills differ" };
            let c = e.compare_slices(&sides);
            self.totals.slices.equal += c.equal;
            self.totals.slices.unfilled += c.unfilled;
            if !(c.other_size.is_empty() && c.only_native.is_empty() && c.only_ours.is_empty()) {
                writeln!(self.tsv, "{h}\tslices\t{c:?}")?;
            }
            self.totals.slices.other_size.extend(c.other_size);
            self.totals.slices.only_native.extend(c.only_native);
            self.totals.slices.only_ours.extend(c.only_ours);
        }
        if self.at.contains(&h) {
            run.dump(&mut self.tsv, &native, &ours)?;
        }
        if h <= self.trace_to {
            run.trace_book(&mut self.tsv)?;
        }
        self.rule_rows(e, h, &run)?;
        let mut causes = run.causes(&mut self.totals);
        let equal = compare(rb, &out).is_none();
        let (verdict, first) = self.totals.count(h, equal, fills, &mut causes);
        let no_cause = causes.roots.contains("no root cause found");
        let (start, distance) = start_group(&run.oid_pairs(), no_cause, e.resync_errors() > 0);
        let wrong = run.first_wrong();
        if start == "start-right" && !equal {
            *self.totals.first_wrong.entry(wrong.clone()).or_insert(0) += 1;
        }
        self.totals.busy += u64::from(acts.len() > 25);
        self.totals.busy_equal += u64::from(acts.len() > 25 && equal);
        let verdict = if self.ceiling && equal {
            "equal-refusals-given"
        } else {
            verdict
        };
        let roots: Vec<String> = causes.roots.into_iter().collect();
        writeln!(
            self.tsv,
            "{h}\t{verdict}\t{start}\t{first}\t{}\t{}\t{}\t{}\t{}\t{fills}\t{distance}\t{wrong}",
            roots.join("|"),
            acts.len(),
            acts.iter().map(|x| legs(x.action).len()).sum::<usize>(),
            rb.native_diffs().len(),
            native.len()
        )?;
        if equal && self.fills.is_some() {
            e.learn_fees(&amounts, fills == "fills equal");
        }
        if !equal {
            e.resync_block(rb, &out);
            if self.fills.is_some() {
                e.learn_fills(&sides);
                e.learn_amounts(&amounts);
            }
            if let Some(why) = &e.last_resync_error {
                writeln!(self.tsv, "{h}\tcorrection failed\t{why}")?;
            }
            if h <= self.trace_to {
                run.trace_answers(&mut self.tsv)?;
            }
        }
        e.learn_block(rb, self.fills.is_some().then_some(&sides[..]), !equal);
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
    let mut followed = Vec::new();
    if let Ok(p) = std::env::var("ACCOUNTS") {
        let seed: p2_node::accounts::AccountSeed =
            serde_json::from_str(&std::fs::read_to_string(p)?)?;
        e.seed_accounts(&seed)?;
        let users = seed.margin.map(|m| m.users).unwrap_or_default();
        followed = users.into_iter().map(|(user, _)| user).collect();
    }
    if let Ok(p) = std::env::var("ADDRESSES") {
        e.seed_addresses(KnownAddresses::from_bytes(&std::fs::read(p)?)?)?;
    }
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
        ceiling: match env("CEILING").as_deref() {
            None => false,
            Some("account") => true,
            Some(x) => return Err(format!("unknown CEILING {x}").into()),
        },
        totals: Totals::default(),
        abstained: BTreeMap::new(),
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
    if let Some(p) = env("MARGIN_DUMP") {
        std::fs::write(p, e.margin_dump(&followed).join("\n"))?;
    }
    pass.totals.print(h - h0, h0, &e, pass.ceiling);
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
