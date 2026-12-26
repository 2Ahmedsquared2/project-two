//! Timed replay passes.
//!
//! Each counted pass starts from a fresh engine and replays every block. Per
//! block, two monotonic (`Instant`) intervals:
//! - `exec`: around `execute_block` only;
//! - `parse_exec`: from the raw `replica_cmds` line through decode, building
//!   the engine input, and `execute_block`.
//!
//! The comparison with native runs after both stamps and is not timed. A
//! block's samples count only when the gate is open AND the block was
//! reproduced in that pass. Before the counted passes, `prewarm_passes` full
//! passes run untimed (code pages, caches, branch predictors, lazy statics);
//! inside each counted pass a [`WarmGate`] keeps the first `window_blocks`
//! blocks out. After a resync a pass takes no more samples: our state is then
//! native's word, not our own work, until a snapshot confirms it.
//!
//! [`paced_pass`] is the headline: one run over blocks this process has not
//! executed, each released at its recorded block-time distance from the first
//! one. The schedule is absolute, as in wrk2: a late block does not move the
//! ones after it, and how late each one was is kept (`lag_ns`) instead of
//! hidden. Waiting, comparing and recording are all outside the two intervals.
//! The counted passes of [`run_passes`] are the second row. Pinning and memory locking are the caller's (binary's) steps.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use hl_warm::{GateConfig, Phase, WarmGate};

use crate::engine::{Engine, UserAction};
use crate::replay::{validate, Replay, ReplayBlock, ReplayError};
use crate::source::{same_as_scan, Slices, Source, SourceError};
use crate::stats::{not_measured, Stats};

/// Pass settings.
#[derive(Clone, Copy, Debug)]
pub struct TimingConfig {
    /// Counted passes (at least 5, so the worst case is a range).
    pub passes: u32,
    /// Untimed full passes before the first counted one.
    pub prewarm_passes: u32,
    /// Blocks at the start of each counted pass that are warm-up.
    pub window_blocks: u64,
}

/// How the thread waits for the next block of a paced pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Busy-wait: the core stays awake.
    Spin,
    /// Sleep until the release time: the core may go idle and wake late.
    Sleep,
}

/// Why passes could not run.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TimingError {
    /// Fewer than 5 passes.
    #[error("need at least 5 passes, got {0}")]
    TooFewPasses(u32),
    /// Raw lines and replay blocks differ in number.
    #[error("{lines} lines but {blocks} blocks")]
    Length {
        /// Lines.
        lines: usize,
        /// Blocks.
        blocks: usize,
    },
    /// F1/F2 refusal of the input.
    #[error(transparent)]
    Input(#[from] ReplayError),
    /// F1: the raw line executed is not the block compared against.
    #[error("line {index}: decoded line (block time {line_ns} ns) is not the block compared (height {height}, block time {block_ns} ns)")]
    Mismatch {
        /// Index.
        index: usize,
        /// Height compared.
        height: u64,
        /// Block time of the executed line.
        line_ns: u64,
        /// Block time of the compared block.
        block_ns: u64,
    },
    /// A paced pass without warm-up, or with nothing after it.
    #[error("a paced pass needs at least 1 warm-up block and 1 block after them, got {warmup} warm-up of {blocks} blocks")]
    Warmup {
        /// Warm-up blocks asked for.
        warmup: u64,
        /// Blocks given.
        blocks: usize,
    },
    /// A paced pass over block times that go back.
    #[error("height {0}: block time is before the previous block's, so there is no gap to keep")]
    TimeOrder(u64),
    /// A streamed source could not give a block.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// A line failed to decode during a timed pass.
    #[error("line {0} failed to decode in a timed pass: {1}")]
    Decode(usize, String),
}

/// One timed block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// Height.
    pub height: u64,
    /// Gate phase.
    pub phase: Phase,
    /// Reproduced in this pass.
    pub reproduced: bool,
    /// Its samples count: after the warm-up, reproduced, no resync before it.
    pub counted: bool,
    /// How late a paced block was released, ns (0 in the other passes).
    pub lag_ns: u64,
    /// Actions in the block.
    pub actions: u32,
    /// `execute_block` ns.
    pub exec_ns: u64,
    /// Decode + input + `execute_block` ns.
    pub parse_exec_ns: u64,
}

/// One counted pass.
#[derive(Clone, Debug, Default)]
pub struct Pass {
    /// Blocks reproduced.
    pub reproduced: u64,
    /// Blocks dropped as warm-up.
    pub excluded_warmup: u64,
    /// `exec` samples of measured, reproduced blocks.
    pub exec_ns: Vec<u64>,
    /// `parse_exec` samples of the same blocks.
    pub parse_exec_ns: Vec<u64>,
    /// Every block, for the per-block CSV.
    pub rows: Vec<Row>,
    /// The pass's replay report.
    pub replay: Replay,
}

/// All counted passes.
#[derive(Clone, Debug)]
pub struct Timed {
    /// Passes in run order.
    pub passes: Vec<Pass>,
    /// (min over passes of blocks whose outputs matched, blocks). Per-block
    /// outputs only: never a "state identical" claim (see
    /// [`crate::replay::verdict_label`]).
    pub outputs_matched: (u64, u64),
}

fn ns(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Runs `prewarm_passes` untimed and then `passes` counted passes, each with a
/// fresh engine from `new_engine`.
pub fn run_passes<E: Engine>(
    new_engine: &mut impl FnMut() -> E,
    lines: &[String],
    blocks: &[ReplayBlock],
    snapshot: u64,
    cfg: &TimingConfig,
) -> Result<Timed, TimingError> {
    if cfg.passes < 5 {
        return Err(TimingError::TooFewPasses(cfg.passes));
    }
    check(lines, blocks, snapshot)?;
    run_passes_from(new_engine, &Slices::new(lines, blocks), snapshot, cfg)
}

/// [`run_passes`] over any [`Source`] the caller has already checked.
pub fn run_passes_from<E: Engine>(
    new_engine: &mut impl FnMut() -> E,
    src: &dyn Source,
    snapshot: u64,
    cfg: &TimingConfig,
) -> Result<Timed, TimingError> {
    if cfg.passes < 5 {
        return Err(TimingError::TooFewPasses(cfg.passes));
    }
    prewarm_from(new_engine, src, snapshot, cfg)?;
    let mut passes = Vec::new();
    for _ in 0..cfg.passes {
        let mut engine = new_engine();
        passes.push(one_pass(
            &mut engine,
            src,
            snapshot,
            cfg.window_blocks,
            None,
        )?);
    }
    let min = passes.iter().map(|p| p.reproduced).min().unwrap_or(0);
    Ok(Timed {
        passes,
        outputs_matched: (min, u64::try_from(src.len()).unwrap_or(u64::MAX)),
    })
}

/// Checks the input and runs only the `prewarm_passes` untimed passes, for a
/// caller that reports the prewarm as a step of its own.
pub fn prewarm<E: Engine>(
    new_engine: &mut impl FnMut() -> E,
    lines: &[String],
    blocks: &[ReplayBlock],
    snapshot: u64,
    cfg: &TimingConfig,
) -> Result<(), TimingError> {
    check(lines, blocks, snapshot)?;
    prewarm_from(new_engine, &Slices::new(lines, blocks), snapshot, cfg)
}

/// [`prewarm`] over any [`Source`] the caller has already checked.
pub fn prewarm_from<E: Engine>(
    new_engine: &mut impl FnMut() -> E,
    src: &dyn Source,
    snapshot: u64,
    cfg: &TimingConfig,
) -> Result<(), TimingError> {
    for _ in 0..cfg.prewarm_passes {
        let mut engine = new_engine();
        one_pass(&mut engine, src, snapshot, cfg.window_blocks, None)?;
    }
    Ok(())
}

fn check(lines: &[String], blocks: &[ReplayBlock], snapshot: u64) -> Result<(), TimingError> {
    if lines.len() != blocks.len() {
        return Err(TimingError::Length {
            lines: lines.len(),
            blocks: blocks.len(),
        });
    }
    Ok(validate(blocks, snapshot)?)
}

/// Runs every block once through `engine`, released at the recorded gaps. The
/// first `warmup` blocks are the warm-up and leave no sample. Run it before
/// any other pass: the blocks must be new to this process.
pub fn paced_pass<E: Engine>(
    engine: &mut E,
    lines: &[String],
    blocks: &[ReplayBlock],
    snapshot: u64,
    warmup: u64,
    wait: Wait,
) -> Result<Pass, TimingError> {
    check(lines, blocks, snapshot)?;
    paced_pass_from(engine, &Slices::new(lines, blocks), snapshot, warmup, wait)
}

/// [`paced_pass`] over any [`Source`] the caller has already checked.
pub fn paced_pass_from<E: Engine>(
    engine: &mut E,
    src: &dyn Source,
    snapshot: u64,
    warmup: u64,
    wait: Wait,
) -> Result<Pass, TimingError> {
    if warmup == 0 || usize::try_from(warmup).map_or(true, |w| w >= src.len()) {
        return Err(TimingError::Warmup {
            warmup,
            blocks: src.len(),
        });
    }
    if let Some(h) = src.first_time_regression() {
        return Err(TimingError::TimeOrder(h));
    }
    one_pass(engine, src, snapshot, warmup, Some(wait))
}

/// Returns once `release` has passed, with how long ago that was.
fn wait_until(release: Instant, wait: Wait) -> u64 {
    loop {
        let now = Instant::now();
        let left = release.saturating_duration_since(now);
        if left.is_zero() {
            return u64::try_from((now - release).as_nanos()).unwrap_or(u64::MAX);
        }
        match wait {
            Wait::Spin => std::hint::spin_loop(),
            Wait::Sleep => std::thread::sleep(left),
        }
    }
}

/// One pass over `src`. The next line and native's diffs for it are read right
/// after the current block's timers stop (a read-ahead of one). The line is not
/// decoded there: its first decode in the pass is the timed one, and the block
/// it is compared as is built from that decode after the stamps.
fn one_pass<E: Engine>(
    engine: &mut E,
    src: &dyn Source,
    snapshot: u64,
    window: u64,
    pace: Option<Wait>,
) -> Result<Pass, TimingError> {
    let mut gate = WarmGate::new(GateConfig {
        steps: vec!["fresh-engine"],
        min_window_ns: 0,
        min_window_events: window,
    });
    let _ = gate.pass("fresh-engine", 0);
    let mut pass = Pass {
        replay: Replay::starting_at(snapshot),
        rows: Vec::with_capacity(src.len()),
        ..Pass::default()
    };
    let mut items = src.open_raw()?;
    let mut cur = items.next().transpose()?;
    let first_ns = src.id(0).map_or(0, |id| id.1);
    let start = Instant::now();
    let mut i = 0usize;
    while let Some(item) = cur.take() {
        let line = &item.line;
        // From the scan: this pass has not decoded the line yet.
        let due_ns = src.id(i).map_or(first_ns, |id| id.1);
        let lag_ns = pace.map_or(0, |wait| {
            let offset = due_ns.saturating_sub(first_ns);
            wait_until(start + Duration::from_nanos(offset), wait)
        });
        let t_parse = Instant::now();
        let block = hl_block::decode_block(&line[..])
            .map_err(|e| TimingError::Decode(i + 1, e.to_string()))?;
        let acts: Vec<UserAction<'_>> = block.actions().map(UserAction::from_signed).collect();
        let lens = crate::engine::bundle_lens(&block);
        let t_exec = Instant::now();
        let out = engine.execute_block_bundled(block.time_ns, &acts, &lens);
        let exec_ns = ns(t_exec);
        let parse_exec_ns = ns(t_parse);
        drop(acts);
        // Read-ahead of one: line i + 1 is read here, after the stamps and
        // before its release, so no span holds a read. It is not decoded: the
        // span would then time a line that was decoded a moment before.
        cur = items.next().transpose()?;
        // F1 / CI/CD #3: the executed line must be the compared block in full
        // (every action, nonce, signer and native response), checked after
        // the timers stop so the check is not in the timed span; a mismatch
        // aborts the pass, so its time is never recorded. A streamed line has
        // no such block; it must have the height and time the scan saw.
        let line_ns = block.time_ns;
        let held = item.held();
        let Some(item) = item.prepare(block)? else {
            return Err(TimingError::Mismatch {
                index: i,
                height: held.map_or(0, ReplayBlock::height),
                line_ns,
                block_ns: held.map_or(0, |b| b.block().time_ns),
            });
        };
        let rb: &ReplayBlock = &item.rb;
        same_as_scan(src, i, Some((rb.height(), line_ns)))?;
        let phase = gate.on_event(0);
        let before = pass.replay.reproduced;
        pass.replay.record(rb, &out, engine);
        let reproduced = pass.replay.reproduced > before;
        let counted = phase != Phase::Warmup && reproduced && pass.replay.resynced == 0;
        if phase == Phase::Warmup {
            pass.excluded_warmup += 1;
        }
        if counted {
            pass.exec_ns.push(exec_ns);
            pass.parse_exec_ns.push(parse_exec_ns);
        }
        pass.rows.push(Row {
            height: rb.height(),
            phase,
            reproduced,
            counted,
            lag_ns,
            actions: u32::try_from(rb.native_responses().len()).unwrap_or(u32::MAX),
            exec_ns,
            parse_exec_ns,
        });
        i += 1;
    }
    same_as_scan(src, i, None)?;
    pass.reproduced = pass.replay.reproduced;
    Ok(pass)
}

/// One column of the pooled table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Column {
    /// Over all counted samples.
    pub stats: Stats,
    /// Smallest per-pass maximum.
    pub worst_min: u64,
    /// Largest per-pass maximum.
    pub worst_max: u64,
}

fn column(passes: &[Pass], blocks: usize, pick: impl Fn(&Pass) -> &Vec<u64>) -> Option<Column> {
    let all = passes.iter().flat_map(|p| pick(p).iter().copied());
    let maxes = || passes.iter().filter_map(|p| pick(p).iter().max().copied());
    Some(Column {
        stats: Stats::of(all.collect(), blocks)?,
        worst_min: maxes().min()?,
        worst_max: maxes().max()?,
    })
}

/// The table's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    /// Counted samples (all passes).
    pub samples: u64,
    /// Passes.
    pub passes: u64,
    /// Different blocks behind them (the smallest count of any pass).
    pub blocks: usize,
    /// `execute_block` only; `None` under the sample floor.
    pub exec: Option<Column>,
    /// Decode + `execute_block`; `None` under the sample floor.
    pub parse_exec: Option<Column>,
    /// (blocks whose outputs matched in the worst pass, blocks).
    pub outputs_matched: (u64, u64),
}

impl Timed {
    /// Pools the passes into the report table.
    #[must_use]
    pub fn summary(&self) -> Summary {
        let counted = self.passes.iter().map(|p| p.exec_ns.len());
        let blocks = counted.min().unwrap_or(0);
        Summary {
            samples: self
                .passes
                .iter()
                .map(|p| u64::try_from(p.exec_ns.len()).unwrap_or(0))
                .sum(),
            passes: u64::try_from(self.passes.len()).unwrap_or(0),
            blocks,
            exec: column(&self.passes, blocks, |p| &p.exec_ns),
            parse_exec: column(&self.passes, blocks, |p| &p.parse_exec_ns),
            outputs_matched: self.outputs_matched,
        }
    }

    /// Per-block CSV over all counted passes.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut s = String::from("pass,height,phase,reproduced,actions,exec_ns,parse_exec_ns\n");
        for (i, p) in self.passes.iter().enumerate() {
            for r in &p.rows {
                let ph = if r.phase == Phase::Measured {
                    "measured"
                } else {
                    "warmup"
                };
                let _ = writeln!(
                    s,
                    "{i},{},{ph},{},{},{},{}",
                    r.height,
                    u8::from(r.reproduced),
                    r.actions,
                    r.exec_ns,
                    r.parse_exec_ns
                );
            }
        }
        s
    }
}

impl Summary {
    /// The pooled table, ns.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = write!(
            s,
            "pooled passes (second row: the same blocks again and again, warmer than native ever runs them): \
             samples {} of {} blocks over {} passes",
            self.samples, self.blocks, self.passes
        );
        if let (Some(exec), Some(parse)) = (self.exec, self.parse_exec) {
            for (name, c) in [("parse+execute", parse), ("execute_block", exec)] {
                let _ = write!(
                    s,
                    "\n  ours, {name}    {} worst (range/pass) {}..{}",
                    c.stats, c.worst_min, c.worst_max
                );
            }
            s.push('\n');
        } else {
            let _ = writeln!(s, ": {}", not_measured(self.blocks));
        }
        let _ = writeln!(
            s,
            "per-block outputs matched {}/{} in the pass with the fewest matches; the verdict line above says whether the run is like-for-like",
            self.outputs_matched.0, self.outputs_matched.1
        );
        s
    }
}
