//! The paced pass by load bin, next to native's times for the same heights
//! (docs/bench/METHOD.md, B1).
//!
//! Bins are cut on every block of the window, counted or not. A row's
//! percentiles come only from blocks that count and, when native's times are
//! given, that native timed too, so both columns hold the same heights.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::stats::{not_measured, Stats};

/// One block of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Height.
    pub height: u64,
    /// Block time, ns.
    pub time_ns: u64,
    /// Actions in the block: its load.
    pub actions: u32,
    /// Reproduced from a confirmed state, with no resync before it.
    pub counted: bool,
    /// How late the block was released, ns.
    pub lag_ns: u64,
    /// `execute_block` ns.
    pub exec_ns: u64,
    /// Decode + input + `execute_block` ns.
    pub parse_exec_ns: u64,
    /// Native's `apply_duration` for this height, ns.
    pub native_ns: Option<u64>,
}

/// One row of the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bin {
    /// Bin name.
    pub name: &'static str,
    /// Blocks in the bin.
    pub blocks: usize,
    /// Of them, blocks that count.
    pub counted: usize,
    /// Of those, blocks native has no time for.
    pub no_native: usize,
    /// Blocks behind the percentiles of every column.
    pub n: usize,
    /// Ours, decode included: the headline.
    pub parse_exec: Option<Stats>,
    /// Ours, `execute_block` alone.
    pub exec: Option<Stats>,
    /// Native's `apply_duration`.
    pub native: Option<Stats>,
}

/// All rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// idle, expected, peak, burst, all.
    pub bins: Vec<Bin>,
    /// Native's times were given.
    pub with_native: bool,
    /// The whole-book end check of the run: passed or not, `None` = not run.
    pub end_state: Option<bool>,
}

/// Cuts the window into the load bins. Sizes round down, so a window too small
/// for a bin leaves it empty.
#[must_use]
pub fn table(window: &[Sample], with_native: bool) -> Table {
    let mut v: Vec<&Sample> = window.iter().collect();
    v.sort_unstable_by_key(|s| (s.actions, s.height));
    let n = v.len();
    let bins = vec![
        bin("idle", &v[..n / 10], with_native),
        bin("expected", &v[n * 2 / 5..n * 3 / 5], with_native),
        bin("peak", &v[n - n / 100..], with_native),
        bin("burst", &burst(&v), with_native),
        bin("all", &v, with_native),
    ];
    Table {
        bins,
        with_native,
        end_state: None,
    }
}

/// Blocks inside the busiest 1 % of the whole seconds that hold a block, by
/// total actions; the earlier second wins a tie.
fn burst<'a>(window: &[&'a Sample]) -> Vec<&'a Sample> {
    let second = |s: &Sample| s.time_ns / 1_000_000_000;
    let mut load: BTreeMap<u64, u64> = BTreeMap::new();
    for s in window {
        *load.entry(second(s)).or_default() += u64::from(s.actions);
    }
    let mut by_load: Vec<(u64, u64)> = load.into_iter().collect();
    by_load.sort_by_key(|&(_, actions)| std::cmp::Reverse(actions));
    by_load.truncate(by_load.len() / 100);
    window
        .iter()
        .filter(|s| by_load.iter().any(|&(sec, _)| sec == second(s)))
        .copied()
        .collect()
}

fn bin(name: &'static str, blocks: &[&Sample], with_native: bool) -> Bin {
    let counted: Vec<&Sample> = blocks.iter().filter(|s| s.counted).copied().collect();
    let used: Vec<&Sample> = counted
        .iter()
        .filter(|s| !with_native || s.native_ns.is_some())
        .copied()
        .collect();
    let n = used.len();
    let stats = |pick: fn(&Sample) -> u64| Stats::of(used.iter().map(|s| pick(s)).collect(), n);
    Bin {
        name,
        blocks: blocks.len(),
        counted: counted.len(),
        no_native: counted.len() - n,
        n,
        parse_exec: stats(|s| s.parse_exec_ns),
        exec: stats(|s| s.exec_ns),
        native: if with_native {
            Stats::of(used.iter().filter_map(|s| s.native_ns).collect(), n)
        } else {
            None
        },
    }
}

impl Table {
    /// The table with the result of the run's end check. Until it is given the
    /// check counts as not run.
    #[must_use]
    pub fn with_end_state(mut self, end_state: Option<bool>) -> Self {
        self.end_state = end_state;
        self
    }

    /// The report: coverage for every bin, percentiles where there are enough
    /// blocks. It never claims "faster": it names what was not checked here.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut s = String::from("execution only, input from native's block file; ns\n");
        for b in &self.bins {
            let _ = write!(
                s,
                "{:<9} blocks {}, counted {}, counted without a native time {}, n {}",
                b.name, b.blocks, b.counted, b.no_native, b.n
            );
            let (Some(ours), Some(exec)) = (b.parse_exec, b.exec) else {
                let _ = writeln!(s, ": {}", not_measured(b.n));
                continue;
            };
            let _ = writeln!(s, "\n  ours, parse+execute    {ours}");
            let _ = writeln!(s, "  ours, execute_block    {exec}");
            if let Some(native) = b.native {
                let _ = writeln!(s, "  native, apply_duration {native}");
            }
        }
        for why in self.not_comparable() {
            let _ = writeln!(s, "NOT a like-for-like claim: {why}");
        }
        s.push_str(
            "not checked by this tool: fills against node_fills, what apply_duration covers, \
             native's build and flags (METHOD.md, B1)\n",
        );
        s
    }

    /// Why the two columns cannot be held against each other.
    fn not_comparable(&self) -> Vec<String> {
        let mut why = Vec::new();
        if !self.with_native {
            why.push("no --native-times, so nothing to compare with".to_owned());
        }
        match self.end_state {
            None => why.push("no end check, so the final book is not confirmed".to_owned()),
            Some(false) => why.push("the end check failed".to_owned()),
            Some(true) => {}
        }
        for b in self.bins.iter().filter(|b| b.name == "all") {
            if b.blocks == 0 || b.n * 100 < b.blocks * 99 {
                why.push(format!(
                    "{} of {} blocks compared, under 99 %: this is a coverage report",
                    b.n, b.blocks
                ));
            }
        }
        why
    }
}

/// Per-block CSV of the window.
#[must_use]
pub fn to_csv(window: &[Sample]) -> String {
    let mut s = String::from(
        "height,block_time_ns,actions,counted,lag_ns,exec_ns,parse_exec_ns,native_apply_ns\n",
    );
    for b in window {
        let native = b.native_ns.map_or_else(String::new, |x| x.to_string());
        let _ = writeln!(
            s,
            "{},{},{},{},{},{},{},{native}",
            b.height,
            b.time_ns,
            b.actions,
            u8::from(b.counted),
            b.lag_ns,
            b.exec_ns,
            b.parse_exec_ns
        );
    }
    s
}
