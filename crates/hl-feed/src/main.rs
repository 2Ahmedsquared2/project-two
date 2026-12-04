//! `hl-feed`: book and trades from a non-validator node's output files.
//!
//! ```text
//! hl-feed live --diffs <dir> [--fills <dir>] [--coins BTC,ETH]
//!     [--detect busy-poll|poll] [--poll-us N] [--rescan-ms N]
//!     [--duration-s N] [--from-start] [--quiet]
//! hl-feed bench --diffs <file> [--fills <file>] [--coins BTC,ETH] [--rounds N]
//! ```
//!
//! `live` follows the newest hourly file under `--diffs` (for example
//! `~/hl/data/node_raw_book_diffs`) and `--fills` (`~/hl/data/node_fills`)
//! and writes one JSON line to stdout per best bid/offer change and per
//! trade:
//!
//! ```text
//! {"t":"bbo","coin":"BTC","bid":["100000","0.5"],"ask":null,"block":1001,"recv_ns":..}
//! {"t":"trade","coin":"BTC","side":"B","px":"100010","sz":"0.1","time":..,"tid":..,"block":1001,"recv_ns":..}
//! ```
//!
//! `recv_ns` is `CLOCK_REALTIME` right after the `read` that completed the
//! line. `--detect busy-poll` (default) spins on `read`: lowest delay, one
//! core at 100%, give it its own core. `poll` sleeps `--poll-us` (default
//! 100) between empty reads. A newer hourly file is looked for every
//! `--rescan-ms` (default 20) while the current file is quiet. `--quiet`
//! writes no events (for measuring). `SIGINT`/`SIGTERM` or `--duration-s`
//! end the run; the counters and timings then go to stderr as one JSON
//! line:
//!
//! - `proc_ns`: parse + book update per book diff line.
//! - `node_lag_ns`: the node's `local_time` minus `block_time` (how long
//!   after the block's time the node wrote the line).
//! - `read_lag_ns`: `recv_ns` minus `local_time` (node write to our read;
//!   one host, one clock).
//! - `total_lag_ns`: `recv_ns` minus `block_time`.
//!
//! With `--from-start` the file that already exists is replayed from its
//! first byte, so `read_lag_ns` and `total_lag_ns` describe history, not
//! arrival.
//!
//! `bench` replays files offline through the same engine and prints
//! per-line cost and throughput.

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hl_capture::{LineSink, Stop};
use hl_feed::{
    naive_utc_ns, write_e8, Bbo, Books, Engine, FeedSink, Follower, Header, Level, LineInfo, Trade,
};
use hl_latency::percentile_sorted;
use serde_json::{json, Value};

const USAGE: &str = "usage:
  hl-feed live --diffs <dir> [--fills <dir>] [--coins A,B] [--detect busy-poll|poll]
               [--poll-us N] [--rescan-ms N] [--duration-s N] [--from-start] [--quiet]
  hl-feed bench --diffs <file> [--fills <file>] [--coins A,B] [--rounds N]";

/// Most samples kept per timing; later ones are counted, not stored.
const MAX_SAMPLES: usize = 4_000_000;

#[derive(Debug, Default)]
struct Samples {
    values: Vec<i64>,
    dropped: u64,
}

impl Samples {
    fn push(&mut self, v: i64) {
        if self.values.len() < MAX_SAMPLES {
            self.values.push(v);
        } else {
            self.dropped += 1;
        }
    }

    fn summary(&mut self) -> Value {
        self.values.sort_unstable();
        let p = |q| percentile_sorted(&self.values, q);
        json!({
            "n": self.values.len(),
            "dropped": self.dropped,
            "min": self.values.first(),
            "p50": p(500),
            "p90": p(900),
            "p99": p(990),
            "p999": p(999),
            "max": self.values.last(),
        })
    }
}

fn signed(ns: u64) -> i64 {
    i64::try_from(ns).unwrap_or(i64::MAX)
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_nanos()).ok())
        .unwrap_or(0)
}

/// Writes events as JSON lines; a write error is kept and ends the run.
struct JsonOut<W: Write> {
    out: W,
    quiet: bool,
    dirty: bool,
    error: Option<std::io::Error>,
}

impl<W: Write> JsonOut<W> {
    fn level(out: &mut W, name: &str, level: Option<Level>) -> std::io::Result<()> {
        match level {
            None => write!(out, ",\"{name}\":null"),
            Some(l) => {
                write!(out, ",\"{name}\":[\"")?;
                write_e8(out, u128::from(l.px))?;
                out.write_all(b"\",\"")?;
                write_e8(out, l.sz)?;
                out.write_all(b"\"]")
            }
        }
    }

    fn tail(out: &mut W, line: LineInfo) -> std::io::Result<()> {
        match line.block_number {
            Some(n) => write!(out, ",\"block\":{n}")?,
            None => out.write_all(b",\"block\":null")?,
        }
        writeln!(out, ",\"recv_ns\":{}}}", line.recv_ns)
    }

    fn write_bbo(out: &mut W, coin: &str, bbo: &Bbo, line: LineInfo) -> std::io::Result<()> {
        out.write_all(b"{\"t\":\"bbo\",\"coin\":")?;
        serde_json::to_writer(&mut *out, coin)?;
        Self::level(out, "bid", bbo.bid)?;
        Self::level(out, "ask", bbo.ask)?;
        Self::tail(out, line)
    }

    fn write_trade(out: &mut W, t: &Trade<'_>, line: LineInfo) -> std::io::Result<()> {
        out.write_all(b"{\"t\":\"trade\",\"coin\":")?;
        serde_json::to_writer(&mut *out, t.coin)?;
        write!(out, ",\"side\":\"{}\",\"px\":\"", t.side.letter())?;
        write_e8(out, u128::from(t.px))?;
        out.write_all(b"\",\"sz\":\"")?;
        write_e8(out, u128::from(t.sz))?;
        write!(out, "\",\"time\":{},\"tid\":{}", t.time_ms, t.tid)?;
        Self::tail(out, line)
    }

    fn keep(&mut self, result: std::io::Result<()>) {
        self.dirty = true;
        if let Err(e) = result {
            self.error.get_or_insert(e);
        }
    }

    fn flush(&mut self) {
        if std::mem::take(&mut self.dirty) {
            let result = self.out.flush();
            self.keep(result);
            self.dirty = false;
        }
    }
}

impl<W: Write> FeedSink for JsonOut<W> {
    fn bbo(&mut self, coin: &str, bbo: &Bbo, line: LineInfo) {
        if !self.quiet {
            let result = Self::write_bbo(&mut self.out, coin, bbo, line);
            self.keep(result);
        }
    }
    fn trade(&mut self, trade: &Trade<'_>, line: LineInfo) {
        if !self.quiet {
            let result = Self::write_trade(&mut self.out, trade, line);
            self.keep(result);
        }
    }
}

#[derive(Debug, Default)]
struct Timings {
    proc: Samples,
    node_lag: Samples,
    read_lag: Samples,
    total_lag: Samples,
}

impl Timings {
    fn lags(&mut self, header: &Header<'_>, recv_ns: u64) {
        let local = naive_utc_ns(header.local_time).map(signed);
        let block = naive_utc_ns(header.block_time).map(signed);
        let recv = signed(recv_ns);
        if let (Some(local), Some(block)) = (local, block) {
            self.node_lag.push(local - block);
        }
        if let Some(local) = local {
            self.read_lag.push(recv - local);
        }
        if let Some(block) = block {
            self.total_lag.push(recv - block);
        }
    }
}

/// Which directory a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Diffs,
    Fills,
}

struct Lines<'a, S: FeedSink> {
    kind: Kind,
    engine: &'a mut Engine,
    sink: &'a mut S,
    timings: &'a mut Timings,
}

impl<S: FeedSink> LineSink for Lines<'_, S> {
    fn line(&mut self, bytes: &[u8], recv_ns: u64, _offset: u64) {
        match self.kind {
            Kind::Diffs => {
                let start = Instant::now();
                let parsed = self.engine.on_diff_line(bytes, recv_ns, self.sink);
                let spent = start.elapsed();
                self.timings
                    .proc
                    .push(i64::try_from(spent.as_nanos()).unwrap_or(i64::MAX));
                if let Ok(header) = parsed {
                    self.timings.lags(&header, recv_ns);
                }
            }
            Kind::Fills => {
                let _ = self.engine.on_fill_line(bytes, recv_ns, self.sink);
            }
        }
    }
}

#[derive(Debug, Default)]
struct Args {
    diffs: Option<PathBuf>,
    fills: Option<PathBuf>,
    coins: Option<Vec<String>>,
    busy: bool,
    poll_us: u64,
    rescan_ms: u64,
    duration_s: Option<u64>,
    from_start: bool,
    quiet: bool,
    rounds: u32,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        busy: true,
        poll_us: 100,
        rescan_ms: 20,
        rounds: 20,
        ..Args::default()
    };
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        let number = |v: String| {
            v.parse::<u64>()
                .map_err(|_| format!("{flag}: not a number: {v}"))
        };
        match flag.as_str() {
            "--diffs" => a.diffs = Some(value()?.into()),
            "--fills" => a.fills = Some(value()?.into()),
            "--coins" => {
                a.coins = Some(
                    value()?
                        .split(',')
                        .filter(|c| !c.is_empty())
                        .map(str::to_owned)
                        .collect(),
                );
            }
            "--detect" => {
                a.busy = match value()?.as_str() {
                    "busy-poll" => true,
                    "poll" => false,
                    other => return Err(format!("--detect: busy-poll or poll, not {other}")),
                };
            }
            "--poll-us" => a.poll_us = number(value()?)?,
            "--rescan-ms" => a.rescan_ms = number(value()?)?,
            "--duration-s" => a.duration_s = Some(number(value()?)?),
            "--rounds" => {
                a.rounds = u32::try_from(number(value()?)?.max(1)).unwrap_or(u32::MAX);
            }
            "--from-start" => a.from_start = true,
            "--quiet" => a.quiet = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.diffs.is_none() {
        return Err("--diffs is required".to_owned());
    }
    Ok(a)
}

fn books(coins: Option<&Vec<String>>) -> Books {
    coins.map_or_else(Books::all_coins, |c| Books::only(c.iter().cloned()))
}

fn report(engine: &Engine, timings: &mut Timings) -> Value {
    let (e, b) = (engine.stats(), engine.books().stats());
    json!({
        "diff_lines": e.diff_lines, "fill_lines": e.fill_lines, "bad_lines": e.bad_lines,
        "diff_events": e.diff_events, "fills": e.fills, "trades": e.trades,
        "bad_fills": e.bad_fills, "bbo_updates": e.bbo_updates,
        "book": {
            "applied": b.applied, "filtered": b.filtered, "bad_events": b.bad_events,
            "unknown_removes": b.unknown_removes, "learned_updates": b.learned_updates,
            "duplicate_news": b.duplicate_news, "underflows": b.underflows,
            "known_orders": engine.books().known_orders(),
        },
        "proc_ns": timings.proc.summary(),
        "node_lag_ns": timings.node_lag.summary(),
        "read_lag_ns": timings.read_lag.summary(),
        "total_lag_ns": timings.total_lag.summary(),
    })
}

fn live(a: &Args) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let Some(diffs_dir) = a.diffs.as_ref() else {
        return Err("--diffs is required".to_owned());
    };
    let stop = Stop::install().map_err(io)?;
    let mut engine = Engine::new(books(a.coins.as_ref()));
    let mut timings = Timings::default();
    let mut out = JsonOut {
        out: BufWriter::with_capacity(1 << 16, std::io::stdout().lock()),
        quiet: a.quiet,
        dirty: false,
        error: None,
    };
    let mut diffs = Follower::new(diffs_dir, a.from_start);
    let mut fills = a.fills.as_ref().map(|d| Follower::new(d, a.from_start));
    let mut clock = now_ns;
    let rescan_every = Duration::from_millis(a.rescan_ms);
    let poll_sleep = Duration::from_micros(a.poll_us);
    let deadline = a
        .duration_s
        .map(|s| Instant::now() + Duration::from_secs(s));
    let mut last_rescan: Option<Instant> = None;
    let mut ready = false;
    loop {
        let now = Instant::now();
        if stop.requested() || deadline.is_some_and(|d| now >= d) {
            break;
        }
        let mut got = {
            let mut lines = Lines {
                kind: Kind::Diffs,
                engine: &mut engine,
                sink: &mut out,
                timings: &mut timings,
            };
            let mut got = diffs.poll(&mut clock, &mut lines).map_err(io)?;
            // Look for a newer file only while this one is quiet.
            if got == 0 && last_rescan.is_none_or(|t| now.duration_since(t) >= rescan_every) {
                got += usize::from(diffs.rescan(&mut clock, &mut lines).map_err(io)?);
            }
            got
        };
        if let Some(fills) = fills.as_mut() {
            let mut lines = Lines {
                kind: Kind::Fills,
                engine: &mut engine,
                sink: &mut out,
                timings: &mut timings,
            };
            let n = fills.poll(&mut clock, &mut lines).map_err(io)?;
            got += n;
            if n == 0 && last_rescan.is_none_or(|t| now.duration_since(t) >= rescan_every) {
                got += usize::from(fills.rescan(&mut clock, &mut lines).map_err(io)?);
            }
        }
        if last_rescan.is_none_or(|t| now.duration_since(t) >= rescan_every) {
            last_rescan = Some(now);
        }
        if !std::mem::replace(&mut ready, true) {
            eprintln!(
                "{}",
                json!({"ready": true, "detect": if a.busy { "busy-poll" } else { "poll" }})
            );
        }
        if got > 0 {
            out.flush();
            if let Some(e) = out.error.take() {
                // A closed stdout (the consumer left) ends the run.
                return Err(format!("stdout: {e}"));
            }
        } else if a.busy {
            std::hint::spin_loop();
        } else {
            std::thread::sleep(poll_sleep);
        }
    }
    out.flush();
    let mut r = report(&engine, &mut timings);
    if let Some(map) = r.as_object_mut() {
        map.insert("stop_signal".to_owned(), json!(stop.signal()));
        map.insert("diff_reads".to_owned(), json!(diffs.reads()));
        map.insert("rotations".to_owned(), json!(diffs.rotations()));
        map.insert(
            "oversized_lines".to_owned(),
            json!(diffs.oversized_lines() + fills.as_ref().map_or(0, Follower::oversized_lines)),
        );
        map.insert(
            "abandoned_lines".to_owned(),
            json!(diffs.abandoned_lines() + fills.as_ref().map_or(0, Follower::abandoned_lines)),
        );
    }
    eprintln!("{r}");
    Ok(())
}

/// Counts events; the bench's stand-in for a strategy.
#[derive(Debug, Default)]
struct Count {
    bbo: u64,
    trades: u64,
}

impl FeedSink for Count {
    fn bbo(&mut self, _coin: &str, _bbo: &Bbo, _line: LineInfo) {
        self.bbo += 1;
    }
    fn trade(&mut self, _trade: &Trade<'_>, _line: LineInfo) {
        self.trades += 1;
    }
}

fn file_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .filter(|l| !l.is_empty())
}

fn per_second(count: u64, elapsed: Duration) -> u64 {
    let ns = elapsed.as_nanos().max(1);
    u64::try_from(u128::from(count) * 1_000_000_000 / ns).unwrap_or(u64::MAX)
}

fn bench(a: &Args) -> Result<(), String> {
    let read = |p: &PathBuf| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    let Some(diffs_path) = a.diffs.as_ref() else {
        return Err("--diffs is required".to_owned());
    };
    let diffs = read(diffs_path)?;
    let fills = a.fills.as_ref().map(read).transpose()?;
    let mut timings = Timings::default();
    let mut fill_ns = Samples::default();
    let (mut diff_bytes, mut diff_spent) = (0u64, Duration::ZERO);
    let mut last = None;
    for round in 0..a.rounds {
        let mut engine = Engine::new(books(a.coins.as_ref()));
        let mut count = Count::default();
        for line in file_lines(&diffs) {
            let start = Instant::now();
            let parsed = engine.on_diff_line(line, 0, &mut count);
            let spent = start.elapsed();
            diff_spent += spent;
            diff_bytes += u64::try_from(line.len()).unwrap_or(u64::MAX);
            timings
                .proc
                .push(i64::try_from(spent.as_nanos()).unwrap_or(i64::MAX));
            if let (0, Ok(header)) = (round, parsed) {
                let local = naive_utc_ns(header.local_time).map(signed);
                let block = naive_utc_ns(header.block_time).map(signed);
                if let (Some(local), Some(block)) = (local, block) {
                    timings.node_lag.push(local - block);
                }
            }
        }
        for line in fills.as_deref().into_iter().flat_map(file_lines) {
            let start = Instant::now();
            let _ = engine.on_fill_line(line, 0, &mut count);
            fill_ns.push(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX));
        }
        last = Some((engine, count));
    }
    let Some((engine, count)) = last else {
        return Err("--rounds must be at least 1".to_owned());
    };
    let (e, b) = (engine.stats(), engine.books().stats());
    let lines = u64::try_from(timings.proc.values.len()).unwrap_or(u64::MAX);
    let out = json!({
        "rounds": a.rounds,
        "per_round": {
            "diff_lines": e.diff_lines, "diff_events": e.diff_events, "bad_lines": e.bad_lines,
            "bbo_updates": count.bbo, "fill_lines": e.fill_lines, "fills": e.fills,
            "trades": count.trades,
            "book": {
                "applied": b.applied, "filtered": b.filtered, "bad_events": b.bad_events,
                "unknown_removes": b.unknown_removes, "learned_updates": b.learned_updates,
                "duplicate_news": b.duplicate_news, "underflows": b.underflows,
                "known_orders": engine.books().known_orders(),
            },
        },
        "diff_line_ns": timings.proc.summary(),
        "fill_line_ns": fill_ns.summary(),
        "diff_lines_per_s": per_second(lines, diff_spent),
        "diff_bytes_per_s": per_second(diff_bytes, diff_spent),
        "node_lag_ns": timings.node_lag.summary(),
    });
    println!("{out}");
    Ok(())
}

fn main() -> ExitCode {
    let mut argv = std::env::args().skip(1);
    let cmd = argv.next();
    let run = match cmd.as_deref() {
        Some("live") => parse_args(argv).and_then(|a| live(&a)),
        Some("bench") => parse_args(argv).and_then(|a| bench(&a)),
        _ => Err("expected `live` or `bench`".to_owned()),
    };
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hl-feed: {e}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
