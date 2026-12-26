//! `p2-node replay` and `p2-node gen`; see `--help` text in `USAGE`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use hl_warm::{lock_memory, pin_current_thread, GateConfig, LockOutcome, WarmGate};
use p2_node::engine::Engine;
use p2_node::engines::{EchoEngine, NullEngine};
use p2_node::hl_exec_engine::{AssetGrid, HlExecEngine, NextOid, SeedReport};
use p2_node::replay::{height_at, load_native_diffs, Misaligned, ReplayError};
use p2_node::source::{Files, Source};
use p2_node::timing::{
    paced_pass_from, prewarm_from, run_passes_from, Pass, Timed, TimingConfig, Wait,
};

const USAGE: &str = "usage:
  p2-node replay --blocks <replica_cmds file> --diffs <node_raw_book_diffs batch file> --snapshot-height <H>
                 --engine null|echo|hl-exec [--grids FILE [--seed-snapshot FILE [--seed-next-oid N]] [--end-snapshot FILE]]
                 [--passes N>=5] [--prewarm-passes N] [--window-blocks N]
                 [--paced spin|sleep [--native-times <node_fast_block_times file>]]
                 [--core C] [--require-mlock] [--out DIR]
  p2-node gen --blocks N --actions K --seed S --out-blocks F --out-diffs F
  p2-node warm-trial --config cold|warm|warm-no-pin|warm-no-arena|warm-no-prewarm
                 --blocks F --diffs F --prewarm-blocks F --prewarm-diffs F --n N [--prewarm R] [--core C]
                 [--snapshot-height H] [--prewarm-snapshot-height H]
                 (one trial per process; prints one CSV line per block: config,event,ns,...;
                 each file's first block is height H+1, H is 0 when not given)
  p2-node grids --meta F --spot-meta F --perp-dexs F [--dex-meta NAME=F,NAME=F] [--check-snapshot F] --out FILE
                 (builds the --grids file from saved info answers: info type meta, spotMeta,
                 perpDexs and, for each dex it lists, meta with dex=NAME; a missing
                 answer is an error; --check-snapshot fails when a book in an l4 snapshot has no grid)
  p2-node native-times <node_fast_block_times file>
                 (native's own apply_duration per block: median/p90/p99/max/mean, ns)
  p2-node state-file <periodic_abci_states .rmp file> --paths DEPTH [--show-names]
                 (every key path down to DEPTH with its types and element counts, never a value or an
                 address; a text key is <str> unless it is a common field name, see docs/STATE_FILE.md;
                 --show-names shows the rare ones too, which may be account names or referral codes)
--paced runs every block once first, released at the recorded block-time gaps, and prints it by load
bin (idle, expected, peak, burst) next to native's apply_duration for the same heights. Its first
--window-blocks blocks are the warm-up and are in no bin. A row under 200 blocks is \"not measured\".
--seed-snapshot starts hl-exec from a native l4Snapshots file at --snapshot-height (the oid counter is
--seed-next-oid, else derived from the first block's native data, and the report says which);
--end-snapshot compares the whole final book with a native snapshot at the last height: exit 1 on a
difference or when no book was compared. Only a seeded run with a passing end check, no resync and
no unsupported block is labelled like-for-like.
engines: null = executes nothing (driver overhead, honest coverage); echo = returns native's
answers (harness oracle). Neither is an execution engine: no speed claim comes from them.
exit: 0 ok, 1 run error, 2 usage";

/// The arguments of one command, all of them known to it.
#[derive(Default)]
struct Args {
    values: HashMap<String, String>,
    switches: HashSet<String>,
    files: Vec<String>,
}

impl Args {
    /// Reads `args` for a command that takes the `valued` flags (one value
    /// each), the `switches` and at most `files` bare arguments. Anything
    /// else is an error: an option that is ignored changes what is measured.
    fn parse(
        args: &[String],
        valued: &[&str],
        switches: &[&str],
        files: usize,
    ) -> Result<Self, String> {
        let mut out = Self::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let fresh = if valued.contains(&a.as_str()) {
                match it.next() {
                    Some(v) if !v.starts_with("--") => {
                        out.values.insert(a.clone(), v.clone()).is_none()
                    }
                    _ => return Err(format!("{a} needs a value")),
                }
            } else if switches.contains(&a.as_str()) {
                out.switches.insert(a.clone())
            } else if a.starts_with('-') {
                return Err(format!("unknown flag {a}"));
            } else if out.files.len() == files {
                return Err(format!("unexpected argument {a}"));
            } else {
                out.files.push(a.clone());
                true
            };
            if !fresh {
                return Err(format!("{a} given twice"));
            }
        }
        Ok(out)
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.values.get(k).map(String::as_str)
    }
    fn num(&self, k: &str, default: Option<u64>) -> Result<u64, String> {
        match self.get(k) {
            Some(v) => v.parse().map_err(|_| format!("{k}: not a number: {v}")),
            None => default.ok_or_else(|| format!("missing {k}")),
        }
    }
}

fn usage(e: &str) -> ExitCode {
    eprintln!("{e}\n{USAGE}");
    ExitCode::from(2)
}

fn now_ns(t0: Instant) -> u64 {
    u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

type Command = fn(&Args) -> ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        return usage("no command");
    };
    let (run, valued, switches, files): (Command, &[&str], &[&str], usize) = match command.as_str()
    {
        "replay" => (
            replay,
            &[
                "--blocks",
                "--diffs",
                "--snapshot-height",
                "--engine",
                "--grids",
                "--seed-snapshot",
                "--seed-next-oid",
                "--end-snapshot",
                "--passes",
                "--prewarm-passes",
                "--window-blocks",
                "--paced",
                "--native-times",
                "--core",
                "--out",
            ],
            &["--require-mlock"],
            0,
        ),
        "gen" => (
            gen,
            &[
                "--blocks",
                "--actions",
                "--seed",
                "--out-blocks",
                "--out-diffs",
            ],
            &[],
            0,
        ),
        "warm-trial" => (
            warm_trial,
            &[
                "--config",
                "--blocks",
                "--diffs",
                "--snapshot-height",
                "--prewarm-blocks",
                "--prewarm-diffs",
                "--prewarm-snapshot-height",
                "--n",
                "--prewarm",
                "--core",
            ],
            &[],
            0,
        ),
        "native-times" => (native_times, &[], &[], 1),
        "state-file" => (state_file, &["--paths"], &["--show-names"], 1),
        "grids" => (
            grids,
            &[
                "--meta",
                "--spot-meta",
                "--perp-dexs",
                "--dex-meta",
                "--check-snapshot",
                "--out",
            ],
            &[],
            0,
        ),
        _ => return usage(&format!("unknown command {command}")),
    };
    match Args::parse(rest, valued, switches, files) {
        Ok(a) => run(&a),
        Err(e) => usage(&e),
    }
}

#[allow(clippy::many_single_char_names)]
fn gen(a: &Args) -> ExitCode {
    let (Ok(n), Ok(k), Ok(seed)) = (
        a.num("--blocks", None),
        a.num("--actions", None),
        a.num("--seed", Some(1)),
    ) else {
        return usage("gen needs --blocks and --actions");
    };
    let (Some(ob), Some(od)) = (a.get("--out-blocks"), a.get("--out-diffs")) else {
        return usage("gen needs --out-blocks and --out-diffs");
    };
    let (b, d) = p2_node::gen::generate(n, k, seed);
    if std::fs::write(ob, b)
        .and_then(|()| std::fs::write(od, d))
        .is_err()
    {
        eprintln!("write failed");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Prewarms, passes that gate step once it is done, and runs the counted
/// passes only if the gate then opens.
fn gated_passes<E: Engine>(
    new_engine: &mut impl FnMut() -> E,
    (src, snapshot): (&dyn Source, u64),
    cfg: TimingConfig,
    gate: &mut WarmGate,
    t0: Instant,
) -> Result<Timed, String> {
    if cfg.prewarm_passes > 0 {
        prewarm_from(new_engine, src, snapshot, &cfg).map_err(|e| e.to_string())?;
        let _ = gate.pass("prewarm", now_ns(t0));
    }
    if gate.on_event(now_ns(t0)) != hl_warm::Phase::Measured {
        return Err(format!("warm gate closed:\n{}", gate.report()));
    }
    let counted = TimingConfig {
        prewarm_passes: 0,
        ..cfg
    };
    run_passes_from(new_engine, src, snapshot, &counted).map_err(|e| e.to_string())
}

#[allow(clippy::too_many_lines)]
fn replay(a: &Args) -> ExitCode {
    let (Some(bpath), Some(dpath)) = (a.get("--blocks"), a.get("--diffs")) else {
        return usage("replay needs --blocks and --diffs");
    };
    let parsed = (|| -> Result<_, String> {
        Ok((
            a.num("--snapshot-height", None)?,
            a.num("--passes", Some(10))?,
            a.num("--prewarm-passes", Some(2))?,
            a.num("--window-blocks", Some(0))?,
            a.get("--core")
                .map(str::parse::<usize>)
                .transpose()
                .map_err(|e| format!("--core: {e}"))?,
        ))
    })();
    let (snapshot, passes, prewarm, window, core) = match parsed {
        Ok(v) => v,
        Err(e) => return usage(&e),
    };
    let Ok(passes) = u32::try_from(passes) else {
        return usage("--passes too large");
    };
    if passes < 5 {
        return usage("--passes must be >= 5");
    }
    let Ok(prewarm) = u32::try_from(prewarm) else {
        return usage("--prewarm-passes too large");
    };
    // No default: a run that picks the engine for you reports on an engine
    // you did not choose (the old default executed nothing).
    let Some(engine) = a.get("--engine") else {
        return usage("replay needs --engine null|echo|hl-exec");
    };
    if !matches!(engine, "null" | "echo" | "hl-exec") {
        return usage("--engine must be null, echo or hl-exec");
    }
    if engine != "hl-exec" {
        let only = [
            "--grids",
            "--seed-snapshot",
            "--seed-next-oid",
            "--end-snapshot",
        ];
        if let Some(flag) = only.iter().find(|f| a.get(f).is_some()) {
            return usage(&format!("{flag} needs --engine hl-exec"));
        }
    }
    let wait = match a.get("--paced") {
        None => None,
        Some("spin") => Some(Wait::Spin),
        Some("sleep") => Some(Wait::Sleep),
        Some(_) => return usage("--paced must be spin or sleep"),
    };
    if wait.is_none() && a.get("--native-times").is_some() {
        return usage("--native-times needs --paced: native ran each block once, at these gaps");
    }
    if wait.is_some() && window == 0 {
        return usage("--paced needs --window-blocks: the warm-up blocks before the window");
    }
    let grids: Vec<AssetGrid> = if engine == "hl-exec" {
        let Some(path) = a.get("--grids") else {
            return usage(
                "--engine hl-exec needs --grids <JSON array of {asset,coin,pxDecimals,szDecimals}>",
            );
        };
        match std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
            .and_then(|g: Vec<AssetGrid>| p2_node::hl_exec_engine::validate_grids(&g).map(|()| g))
        {
            Ok(g) => g,
            Err(e) => return usage(&format!("--grids {path}: {e}")),
        }
    } else {
        Vec::new()
    };

    // Warm-up steps; the gate stays closed (and nothing is timed) until all pass.
    // A step this run was not asked for is not a gate step: `not_steps` says
    // so in the report, which never calls it passed.
    let require_mlock = a.switches.contains("--require-mlock");
    let mut steps = vec!["load"];
    let mut not_steps = String::new();
    if core.is_some() {
        steps.push("pin");
    } else {
        not_steps.push_str("pin not requested (no --core)\n");
    }
    if require_mlock {
        steps.push("mlock");
    }
    if prewarm > 0 {
        steps.push("prewarm");
    } else {
        not_steps.push_str("prewarm not requested (--prewarm-passes 0)\n");
    }
    let t0 = Instant::now();
    let mut gate = WarmGate::new(GateConfig {
        steps,
        min_window_ns: 0,
        min_window_events: 0,
    });
    let mut failed = false;
    if let Some(c) = core {
        match pin_current_thread(c) {
            Ok(()) => drop(gate.pass("pin", now_ns(t0))),
            Err(e) => {
                gate.fail("pin", &e.to_string(), now_ns(t0));
                failed = true;
            }
        }
    }
    let mut warm = String::new();
    let _ = writeln!(warm, "pin core: {core:?}");

    // The window is read as a stream: one scan checks it and keeps one
    // (height, block time) pair per block, and every pass reads the files
    // again, so memory does not grow with the number of blocks. The echo
    // engine replays native's own data and so alone holds all of it.
    let files = match Files::scan(bpath, dpath, snapshot, engine == "echo") {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    if files.is_empty() {
        eprintln!("{bpath}: no blocks");
        return ExitCode::from(1);
    }
    let _ = gate.pass("load", now_ns(t0));
    // Locked after loading. Refused on a host without unlimited RLIMIT_MEMLOCK;
    // recorded here, REQUIRED on the bench host (docs/bench/METHOD.md: the run
    // passes --require-mlock there).
    let lock = lock_memory();
    let _ = writeln!(warm, "{lock}");
    if !require_mlock {
        let _ = writeln!(not_steps, "mlock not required: {lock}");
    } else if matches!(lock, LockOutcome::Refused(_)) {
        gate.fail("mlock", &lock.to_string(), now_ns(t0));
        failed = true;
    } else {
        let _ = gate.pass("mlock", now_ns(t0));
    }
    if failed {
        eprintln!("warm gate closed:\n{}{not_steps}", gate.report());
        return ExitCode::from(1);
    }
    let native = files.natives();
    let cfg = TimingConfig {
        passes,
        prewarm_passes: prewarm,
        window_blocks: window,
    };
    let src: &dyn Source = &files;
    let input = (src, snapshot);
    let seed = match seed_setup(a, &grids, &files, snapshot) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let mut seed_text = String::new();
    if let Some((_, rep)) = &seed {
        seed_text.push_str(&rep.to_text());
    }
    // The seed was loaded once above, so loading it again cannot fail.
    let new_hl = || match &seed {
        Some((snap, rep)) => HlExecEngine::from_snapshot(
            &grids,
            snap,
            snapshot,
            &NextOid {
                oid: rep.next_oid,
                source: rep.next_oid_source.clone(),
            },
        )
        .map_or_else(|_| HlExecEngine::new(&grids), |(e, _)| e),
        None => HlExecEngine::new(&grids),
    };
    // Before any other pass: the process must not have executed these blocks.
    // (Loading decoded them, to check that they line up with native's files.)
    let paced = match wait.map(|w| {
        let (native_ns, twice) = native_column(a.get("--native-times"), files.ids())?;
        let pass = match engine {
            "echo" => paced_pass_from(
                &mut EchoEngine::new(native.to_vec()),
                &files,
                snapshot,
                window,
                w,
            ),
            "hl-exec" => paced_pass_from(&mut new_hl(), &files, snapshot, window, w),
            _ => paced_pass_from(&mut NullEngine, &files, snapshot, window, w),
        };
        // Only a whole native snapshot is a confirmed state to start from.
        let confirmed = engine == "hl-exec" && seed.as_ref().is_some_and(|s| s.1.skipped() == 0);
        let pass = pass.map_err(|e| e.to_string())?;
        let samples = paced_window(&pass, files.ids(), &native_ns, confirmed, window)?;
        Ok::<_, String>((samples, twice))
    }) {
        None => None,
        Some(Ok(samples)) => Some(samples),
        Some(Err(e)) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let timed = match engine {
        "echo" => gated_passes(
            &mut || EchoEngine::new(native.to_vec()),
            input,
            cfg,
            &mut gate,
            t0,
        ),
        "hl-exec" => gated_passes(&mut || new_hl(), input, cfg, &mut gate, t0),
        _ => gated_passes(&mut || NullEngine, input, cfg, &mut gate, t0),
    };
    let timed = match timed {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let _ = write!(warm, "{}{not_steps}", gate.report());
    let mut first = timed.passes[0].replay.clone();
    // One more pass, untimed, from the same start: its final book is what the
    // end check compares (the timed passes drop their engines).
    let mut end_text = String::new();
    let mut end_failed = false;
    if engine == "hl-exec" {
        first.seeded = seed.is_some();
        first.seed_skipped = seed.as_ref().map_or(0, |s| s.1.skipped());
        if let Some(path) = a.get("--end-snapshot") {
            let mut e = new_hl();
            if let Err(err) = p2_node::replay::Replay::run_from(&mut e, &files, snapshot) {
                eprintln!("{err}");
                return ExitCode::from(1);
            }
            match std::fs::read_to_string(path)
                .map_err(|e| e.to_string())
                .and_then(|t| {
                    hl_node_convert::snapshot::L4Snapshot::from_json(&t).map_err(|e| e.to_string())
                }) {
                Ok(snap) => {
                    let c = e.end_check(&snap, first.last_height);
                    first.end_state = Some(c.passed());
                    first.compared = (c.books, c.orders);
                    end_failed = !c.passed();
                    end_text = c.to_text();
                }
                Err(err) => {
                    eprintln!("--end-snapshot {path}: {err}");
                    return ExitCode::from(1);
                }
            }
        }
    }
    let mut report = String::new();
    let _ = writeln!(report, "engine {engine}  blocks {}  passes {passes}  prewarm {prewarm}  window {window}  core {core:?}", files.len());
    report.push_str(&seed_text);
    report.push_str(&first.to_text());
    report.push_str(&end_text);
    if let Some((samples, twice)) = &paced {
        let late = samples.iter().filter(|s| s.lag_ns > 1_000_000).count();
        let _ = writeln!(
            report,
            "paced pass: each block once, wait {}, warm-up {window} blocks before the window, \
             {late} of {} released more than 1 ms late, worst {} ns",
            a.get("--paced").unwrap_or_default(),
            samples.len(),
            samples.iter().map(|s| s.lag_ns).max().unwrap_or(0)
        );
        let with_native = a.get("--native-times").is_some();
        let table = p2_node::bins::table(samples, with_native).with_end_state(first.end_state);
        report.push_str(&table.to_text());
        let twice: Vec<String> = samples
            .iter()
            .filter(|s| twice.contains(&s.height))
            .map(|s| s.height.to_string())
            .collect();
        if !twice.is_empty() {
            let _ = writeln!(
                report,
                "heights native wrote twice, so without a native time: {}",
                twice.join(", ")
            );
        }
    }
    report.push_str(&timed.summary().to_text());
    if engine != "hl-exec" || timed.outputs_matched.0 != timed.outputs_matched.1 {
        let _ = writeln!(
            report,
            "NOT a like-for-like speed claim: engine {engine}, actions executed {}/{}",
            first.actions_executed, first.actions
        );
    }
    print!("{report}");
    if let Some(out) = a.get("--out").map(PathBuf::from) {
        let w = std::fs::create_dir_all(&out)
            .and_then(|()| std::fs::write(out.join("report.txt"), &report))
            .and_then(|()| std::fs::write(out.join("blocks.csv"), timed.to_csv()))
            .and_then(|()| std::fs::write(out.join("warm.txt"), &warm))
            .and_then(|()| match &paced {
                Some((samples, _)) => {
                    std::fs::write(out.join("paced.csv"), p2_node::bins::to_csv(samples))
                }
                None => Ok(()),
            });
        if let Err(e) = w {
            eprintln!("{}: {e}", out.display());
            return ExitCode::from(1);
        }
    }
    if matches!(lock, LockOutcome::Refused(_)) {
        eprintln!("note: {lock}");
    }
    if end_failed {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Native's `apply_duration` for each block, all `None` without a file, and the
/// heights native wrote twice.
fn native_column(
    path: Option<&str>,
    ids: &[(u64, u64)],
) -> Result<(Vec<Option<u64>>, BTreeSet<u64>), String> {
    let Some(path) = path else {
        return Ok((vec![None; ids.len()], BTreeSet::new()));
    };
    std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|t| p2_node::native_times::by_height(&t))
        .and_then(|(m, twice)| Ok((p2_node::native_times::join(ids, &m)?, twice)))
        .map_err(|e| format!("--native-times {path}: {e}"))
}

/// The paced pass after its `warmup` blocks. No block counts when the engine
/// did not start from a `confirmed` state. An error when the three lists are
/// not one entry per block of the scan, in the scan's order.
fn paced_window(
    pass: &Pass,
    ids: &[(u64, u64)],
    native_ns: &[Option<u64>],
    confirmed: bool,
    warmup: u64,
) -> Result<Vec<p2_node::bins::Sample>, String> {
    let heights = pass.rows.iter().map(|r| r.height);
    if native_ns.len() != ids.len() || !heights.eq(ids.iter().map(|id| id.0)) {
        return Err(format!(
            "the paced pass ran {} blocks, not the {} of the scan with {} native times, or other heights",
            pass.rows.len(),
            ids.len(),
            native_ns.len()
        ));
    }
    Ok(pass
        .rows
        .iter()
        .zip(ids)
        .zip(native_ns)
        .skip(usize::try_from(warmup).unwrap_or(usize::MAX))
        .map(|((r, &(_, time_ns)), &native_ns)| p2_node::bins::Sample {
            height: r.height,
            time_ns,
            actions: r.actions,
            counted: r.counted && confirmed,
            lag_ns: r.lag_ns,
            exec_ns: r.exec_ns,
            parse_exec_ns: r.parse_exec_ns,
            native_ns,
        })
        .collect())
}

/// Reads `--seed-snapshot` and picks the oid counter. `None` without the flag.
fn seed_setup(
    a: &Args,
    grids: &[AssetGrid],
    files: &Files,
    snapshot: u64,
) -> Result<Option<(hl_node_convert::snapshot::L4Snapshot, SeedReport)>, String> {
    let Some(path) = a.get("--seed-snapshot") else {
        if a.get("--seed-next-oid").is_some() {
            return Err("--seed-next-oid needs --seed-snapshot".into());
        }
        return Ok(None);
    };
    let snap = std::fs::read_to_string(path)
        .map_err(|e| format!("--seed-snapshot {path}: {e}"))
        .and_then(|t| {
            hl_node_convert::snapshot::L4Snapshot::from_json(&t)
                .map_err(|e| format!("--seed-snapshot {path}: {e}"))
        })?;
    let next = match a.get("--seed-next-oid") {
        Some(v) => NextOid::given(
            v.parse()
                .map_err(|_| format!("--seed-next-oid: not a number: {v}"))?,
        ),
        None => NextOid::derive_from(
            files
                .open()
                .map_err(|e| e.to_string())?
                .map_while(Result::ok),
        )
        .ok_or("no oid in the blocks' native data: give --seed-next-oid")?,
    };
    let (_, rep) = HlExecEngine::from_snapshot(grids, &snap, snapshot, &next)?;
    Ok(Some((snap, rep)))
}

/// A blocks file with native's diffs, one entry per block in each list.
struct Pair {
    path: String,
    lines: Vec<String>,
    diffs: Vec<Vec<hl_node_convert::node::BookDiff>>,
    /// (height, block time of the diffs in ms).
    ids: Vec<(u64, u64)>,
}

impl Pair {
    /// Reads the two files; the first block is height `snapshot + 1`, as in
    /// `replay`. Refuses no blocks and a height with no native diffs. Decodes
    /// nothing: that would warm the code a cold trial measures.
    fn load(bp: &str, dp: &str, snapshot: u64) -> Result<Self, String> {
        let lines: Vec<String> = std::fs::read_to_string(bp)
            .map_err(|e| format!("{bp}: {e}"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect();
        if lines.is_empty() {
            return Err(format!("{bp}: no blocks"));
        }
        let f = std::fs::File::open(dp).map_err(|e| format!("{dp}: {e}"))?;
        let mut native = load_native_diffs(BufReader::new(f)).map_err(|e| format!("{dp}: {e}"))?;
        let mut diffs = Vec::with_capacity(lines.len());
        let mut ids = Vec::with_capacity(lines.len());
        for i in 0..lines.len() {
            let height = height_at(snapshot, i).map_err(|e| format!("{bp}: {e}"))?;
            let (ms, d) = native
                .remove(&height)
                .ok_or_else(|| format!("{dp}: {}", ReplayError::NoNativeDiffs { height }))?;
            diffs.push(d);
            ids.push((height, ms));
        }
        Ok(Self {
            path: bp.to_owned(),
            lines,
            diffs,
            ids,
        })
    }

    fn no_time(&self, i: usize, e: &dyn std::fmt::Display) -> String {
        format!("{}: height {}: {e}", self.path, self.ids[i].0)
    }

    /// Every line decodes and has the block time of its diffs. Decodes the
    /// whole file, so it runs after the measured blocks.
    fn check_aligned(&self) -> Result<(), String> {
        for (i, (line, &(height, diffs_ms))) in self.lines.iter().zip(&self.ids).enumerate() {
            let block = hl_block::decode_block(line).map_err(|e| self.no_time(i, &e))?;
            let block_ms = block.time_ns / 1_000_000;
            if block_ms != diffs_ms {
                let e = Misaligned {
                    height,
                    block_ms,
                    diffs_ms,
                };
                return Err(format!("{}: {e}", self.path));
            }
        }
        Ok(())
    }
}

/// One cold-or-warm trial in this (fresh) process.
fn warm_trial(a: &Args) -> ExitCode {
    match run_trial(a) {
        Ok(csv) => {
            print!("{csv}");
            ExitCode::SUCCESS
        }
        Err((1, e)) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
        Err((_, e)) => usage(&e),
    }
}

/// Minor faults, major faults and involuntary switches between two readings.
/// Off Linux there is no per-thread getrusage: "na", never zeros.
fn usage_columns(
    before: Option<hl_warm::ThreadUsage>,
    after: Option<hl_warm::ThreadUsage>,
) -> String {
    match (before, after) {
        (Some(b), Some(n)) => {
            let d = n.since(&b);
            format!(
                "{},{},{}",
                d.minor_faults, d.major_faults, d.involuntary_switches
            )
        }
        _ => "na,na,na".to_owned(),
    }
}

/// The trial's CSV rows, or (exit code, why there are none).
fn run_trial(a: &Args) -> Result<String, (u8, String)> {
    use p2_node::warmbench::{hot, steps};
    let usage = |e: &str| Err((2, e.to_owned()));
    let run_error = |e: String| (1, e);
    let Some(config) = a.get("--config") else {
        return usage("--config");
    };
    let Some((pin, arena_on, prewarm_on)) = steps(config) else {
        return usage("unknown --config");
    };
    let (Some(bp), Some(dp), Some(pbp), Some(pdp)) = (
        a.get("--blocks"),
        a.get("--diffs"),
        a.get("--prewarm-blocks"),
        a.get("--prewarm-diffs"),
    ) else {
        return usage("warm-trial needs --blocks --diffs --prewarm-blocks --prewarm-diffs");
    };
    let num = |k, default| a.num(k, default).map_err(|e| (2, e));
    let n = num("--n", None)?;
    let rounds = num("--prewarm", Some(20))?;
    let core = num("--core", Some(0))?;
    let snapshot = num("--snapshot-height", Some(0))?;
    let prewarm_snapshot = num("--prewarm-snapshot-height", Some(0))?;
    if n == 0 {
        return usage("--n must be at least 1");
    }
    if prewarm_on && rounds == 0 {
        return usage("--prewarm 0 does not prewarm: use --config cold or warm-no-prewarm");
    }
    let Ok(core) = usize::try_from(core) else {
        return usage("--core");
    };
    // Loading input is not part of any configuration: every trial reads its
    // files before the first measured block.
    let measured = Pair::load(bp, dp, snapshot).map_err(run_error)?;
    let n = usize::try_from(n)
        .unwrap_or(usize::MAX)
        .min(measured.lines.len());
    let mut times = Vec::with_capacity(n);
    let mut pin_state = "off".to_owned();
    if pin {
        pin_state = match pin_current_thread(core) {
            Ok(()) => format!("core{core}"),
            Err(e) => format!("failed:{e}"),
        };
    }
    let mut arena = if arena_on {
        hl_warm::Arena::new(8 << 20).ok()
    } else {
        None
    };
    let backing = arena
        .as_ref()
        .map_or("none".to_owned(), |x| format!("{:?}", x.backing()));
    let mut sink = 0u64;
    if prewarm_on {
        let set = Pair::load(pbp, pdp, prewarm_snapshot).map_err(run_error)?;
        for _ in 0..rounds {
            let mut book = hl_book_ref::Book::new();
            for (i, (l, d)) in set.lines.iter().zip(&set.diffs).enumerate() {
                sink ^= hot(
                    l,
                    d,
                    &mut book,
                    arena.as_mut().map(hl_warm::Arena::as_mut_slice),
                )
                .map_err(|e| (1, set.no_time(i, &e)))?
                .1;
            }
        }
    }
    let mut book = hl_book_ref::Book::new();
    let before = hl_warm::ThreadUsage::now().ok();
    for (i, (l, d)) in measured
        .lines
        .iter()
        .zip(&measured.diffs)
        .take(n)
        .enumerate()
    {
        let (ns, c) = hot(
            l,
            d,
            &mut book,
            arena.as_mut().map(hl_warm::Arena::as_mut_slice),
        )
        .map_err(|e| (1, measured.no_time(i, &e)))?;
        sink ^= c;
        times.push(ns);
    }
    let usage = usage_columns(before, hl_warm::ThreadUsage::now().ok());
    // Checked after the measured blocks, the prewarm set read again for it, so
    // that the check changes neither the code nor the heap they ran on.
    measured.check_aligned().map_err(run_error)?;
    if prewarm_on {
        Pair::load(pbp, pdp, prewarm_snapshot)
            .and_then(|set| set.check_aligned())
            .map_err(run_error)?;
    }
    let mut out = String::new();
    for (i, t) in times.iter().enumerate() {
        let _ = writeln!(out, "{config},{i},{t},{pin_state},{backing},{usage},{sink}");
    }
    Ok(out)
}

/// Refuses an output that is one of the inputs: the same file, also by a link or
/// another spelling of its path. An output that does not exist yet is fine.
fn refuse_input_as_output<'a>(
    out: &str,
    inputs: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    match std::fs::metadata(out) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("--out {out}: {e}")),
    }
    for input in inputs {
        if same_file::is_same_file(input, out).map_err(|e| format!("{input}: {e}"))? {
            return Err(format!("--out {out} is the input {input}"));
        }
    }
    Ok(())
}

/// `grids`: the `--grids` file from saved info answers (see `p2_node::grids`).
fn grids(a: &Args) -> ExitCode {
    let mut paths = Vec::new();
    for f in ["--meta", "--spot-meta", "--perp-dexs", "--out"] {
        match a.get(f) {
            Some(p) => paths.push(p),
            None => return usage(&format!("grids needs {f}")),
        }
    }
    let read = |p: &str| std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"));
    let run = || -> Result<(), String> {
        let mut dex_metas = Vec::new();
        for item in a.get("--dex-meta").into_iter().flat_map(|v| v.split(',')) {
            let (name, file) = item
                .split_once('=')
                .filter(|(n, f)| !n.is_empty() && !f.is_empty())
                .ok_or_else(|| format!("--dex-meta {item}: want NAME=FILE"))?;
            if dex_metas.iter().any(|(n, _)| n == name) {
                return Err(format!("--dex-meta {name} given twice"));
            }
            dex_metas.push((name.to_owned(), read(file)?));
        }
        let dex_files = a.get("--dex-meta").into_iter().flat_map(|v| v.split(','));
        let inputs = paths[..3]
            .iter()
            .copied()
            .chain(dex_files.filter_map(|i| i.split_once('=').map(|(_, f)| f)))
            .chain(a.get("--check-snapshot"));
        refuse_input_as_output(paths[3], inputs)?;
        let mut g = p2_node::grids::build(
            &read(paths[0])?,
            &read(paths[1])?,
            &read(paths[2])?,
            &dex_metas,
        )?;
        g.sort_by_key(|x| x.asset);
        if let Some(path) = a.get("--check-snapshot") {
            let snap = hl_node_convert::snapshot::L4Snapshot::from_json(&read(path)?)
                .map_err(|e| format!("--check-snapshot {path}: {e}"))?;
            let gone = p2_node::grids::missing(&g, snap.books.iter().map(|b| b.coin.as_str()));
            if !gone.is_empty() {
                return Err(format!(
                    "--check-snapshot {path}: books with no grid: {}",
                    gone.join(", ")
                ));
            }
        }
        let text = serde_json::to_string_pretty(&g).map_err(|e| e.to_string())?;
        std::fs::write(paths[3], text).map_err(|e| format!("{}: {e}", paths[3]))?;
        println!("{} grids written to {}", g.len(), paths[3]);
        Ok(())
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

/// Every key path of a periodic state file.
fn state_file(a: &Args) -> ExitCode {
    use p2_node::state_file::{paths, Names};
    let Some(path) = a.files.first() else {
        return usage("state-file needs a file");
    };
    let Ok(Ok(depth)) = a.num("--paths", None).map(usize::try_from) else {
        return usage("state-file needs --paths and a number");
    };
    let names = if a.switches.contains("--show-names") {
        Names::All
    } else {
        Names::Common
    };
    let listing = std::fs::File::open(path)
        .map_err(|e| e.to_string())
        .and_then(|file| paths(file, depth, names).map_err(|e| e.to_string()));
    match listing {
        Ok(rows) => {
            for row in rows {
                println!("{row}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{path}: {e}");
            ExitCode::from(1)
        }
    }
}

/// Native's own per-block `apply_duration` (from `node_fast_block_times`).
fn native_times(a: &Args) -> ExitCode {
    let Some(path) = a.files.first() else {
        return usage("native-times needs a file");
    };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::from(1);
        }
    };
    let mut v: Vec<_> = match p2_node::native_times::by_height(&text) {
        Ok((m, twice)) if twice.is_empty() => m.into_values().collect(),
        // This command counts samples and compares nothing, so it has no gap
        // to print a height in: it refuses.
        Ok((_, twice)) => {
            for h in twice {
                eprintln!("{path}: height {h} twice");
            }
            return ExitCode::from(1);
        }
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::from(1);
        }
    };
    v.sort_unstable_by_key(|t| t.height);
    if v.is_empty() {
        eprintln!("{path}: no blocks");
        return ExitCode::from(1);
    }
    let contiguous = v
        .windows(2)
        .all(|w| w[0].height.checked_add(1) == Some(w[1].height));
    println!(
        "blocks {}, heights {}..={}, contiguous {}",
        v.len(),
        v.first().map_or(0, |t| t.height),
        v.last().map_or(0, |t| t.height),
        if contiguous { "yes" } else { "NO" }
    );
    let ns: Vec<u64> = v.iter().map(|t| t.apply_ns).collect();
    match p2_node::stats::Stats::of(ns, v.len()) {
        Some(stats) => println!("apply_duration ns: {stats}"),
        None => println!("apply_duration: {}", p2_node::stats::not_measured(v.len())),
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::{paced_window, Pass};
    use p2_node::timing::{paced_pass, Wait};

    #[test]
    fn a_paced_pass_over_other_blocks_than_the_scan_has_no_window() {
        let (b, d) = p2_node::gen::generate(3, 1, 5);
        let mut diffs = p2_node::replay::load_native_diffs(d.as_bytes()).unwrap();
        let lines: Vec<String> = b.lines().map(str::to_owned).collect();
        let blocks: Vec<_> = (1..)
            .zip(&lines)
            .map(|(h, l)| {
                let block = hl_block::decode_block(l).unwrap();
                p2_node::replay::ReplayBlock::new(h, block, diffs.remove(&h)).unwrap()
            })
            .collect();
        let mut null = p2_node::engines::NullEngine;
        let pass: Pass = paced_pass(&mut null, &lines, &blocks, 0, 1, Wait::Spin).unwrap();
        let ids: Vec<_> = blocks
            .iter()
            .map(|b| (b.height(), b.block().time_ns))
            .collect();
        let shifted: Vec<_> = ids.iter().map(|&(h, t)| (h + 1, t)).collect();
        let run = |ids: &[_], native: &[_]| paced_window(&pass, ids, native, true, 1);
        assert_eq!(run(&ids, &[None; 3]).unwrap().len(), 2);
        for (ids, native) in [
            (&ids[..2], &[None; 3][..]),
            (&ids[..], &[None; 2][..]),
            (&shifted[..], &[None; 3][..]),
        ] {
            assert!(run(ids, native).is_err());
        }
    }
}
