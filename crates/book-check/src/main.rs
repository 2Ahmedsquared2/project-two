//! `book-check`: replay a recorded dataset through a candidate book and report
//! the first divergence.
//!
//! ```text
//! book-check <dataset.jsonl> [--candidate ref|hl-exec]
//! book-check <dataset.jsonl> --replay [--no-stp] [--no-compare]
//! ```
//!
//! `--expect-books N` fails unless exactly N recorded books (L4 plus L2) were
//! compared: a snapshot missing from the dataset cannot be seen otherwise.
//!
//! `--replay` replays the raw signed actions (`txs`) through the reference
//! book instead of the per-order `ops`, and prints the replay counts.
//! `--no-stp` turns self-trade prevention off; `--no-compare` replays the
//! whole dataset without comparing recorded books (public data has no seed
//! book, so a comparison would diverge at the first snapshot).
//!
//! Exit codes: 0 clean, 1 divergence or rejected op, 2 usage or unreadable dataset.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::ExitCode;

use book_check::exec::ExecCandidate;
use book_check::replay::ReplayConfig;
use book_check::{check, check_replay, CheckError};
use hl_book_ref::Book;
use hl_dataset::Reader;

const USAGE: &str =
    "usage: book-check <dataset.jsonl> [--candidate ref|hl-exec] | <dataset.jsonl> --replay [--no-stp] [--no-compare]; both take [--expect-books N]";

struct Args {
    dataset: PathBuf,
    candidate: String,
    replay: bool,
    stp: bool,
    compare: bool,
    expect_books: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    let mut dataset = None;
    let mut candidate = "ref".to_owned();
    let (mut replay, mut stp, mut compare) = (false, true, true);
    let mut expect_books = None;
    let mut it = std::env::args_os().skip(1);
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--candidate") => {
                candidate = it
                    .next()
                    .and_then(|s| s.to_str().map(str::to_owned))
                    .ok_or_else(|| "--candidate needs a value".to_owned())?;
            }
            Some("--expect-books") => {
                let n = it.next().and_then(|s| s.to_str()?.parse::<u64>().ok());
                expect_books =
                    Some(n.ok_or_else(|| "--expect-books needs a whole number".to_owned())?);
            }
            Some("--replay") => replay = true,
            Some("--no-stp") => stp = false,
            Some("--no-compare") => compare = false,
            Some("-h" | "--help") => return Err(USAGE.to_owned()),
            Some(s) if s.starts_with('-') => return Err(format!("unknown option {s}\n{USAGE}")),
            _ => {
                if dataset.replace(PathBuf::from(arg)).is_some() {
                    return Err(format!("only one dataset may be given\n{USAGE}"));
                }
            }
        }
    }
    let dataset = dataset.ok_or_else(|| USAGE.to_owned())?;
    if !replay && (!stp || !compare) {
        return Err(format!("--no-stp and --no-compare need --replay\n{USAGE}"));
    }
    if expect_books.is_some() && !compare {
        return Err(format!(
            "--expect-books cannot be used with --no-compare\n{USAGE}"
        ));
    }
    if candidate != "ref" && candidate != "hl-exec" {
        return Err(format!(
            "unknown candidate {candidate:?}; known: ref, hl-exec\n{USAGE}"
        ));
    }
    if replay && candidate != "ref" {
        return Err(format!(
            "--candidate {candidate} is not supported with --replay (the raw-action replay drives the reference book only)\n{USAGE}"
        ));
    }
    Ok(Args {
        dataset,
        candidate,
        replay,
        stp,
        compare,
        expect_books,
    })
}

fn run(args: &Args) -> Result<book_check::Report, CheckError> {
    let file = File::open(&args.dataset).map_err(hl_dataset::ReadError::from)?;
    let reader = Reader::new(BufReader::new(file))?;
    match args.candidate.as_str() {
        "ref" => check(reader, |_| Book::new()),
        "hl-exec" => check(reader, ExecCandidate::new),
        other => Err(CheckError::Read(hl_dataset::ReadError::Io(
            std::io::Error::other(format!("unknown candidate {other:?}; known: ref, hl-exec")),
        ))),
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
    if args.replay {
        return run_replay(&args);
    }
    match run(&args) {
        Ok(report) => {
            if let Some(code) = too_few_compared(&report, args.expect_books) {
                return code;
            }
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(e @ CheckError::Read(_)) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

/// A check that compared no recorded book, or another number than the caller
/// stated, proves nothing: exit 1 and say so.
fn too_few_compared(report: &book_check::Report, expected: Option<u64>) -> Option<ExitCode> {
    let compared = report.l4_books_compared + report.l2_books_compared;
    if compared > 0 {
        let expected = expected.filter(|n| *n != compared)?;
        eprintln!("FAIL: compared {compared} books, expected {expected}");
        return Some(ExitCode::from(1));
    }
    eprintln!(
        "FAIL: compared 0 books ({} blocks read): the dataset has no recorded book records, so nothing was checked",
        report.blocks
    );
    Some(ExitCode::from(1))
}

fn run_replay(args: &Args) -> ExitCode {
    let reader = match File::open(&args.dataset)
        .map_err(hl_dataset::ReadError::from)
        .and_then(|f| Reader::new(BufReader::new(f)))
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: dataset: {e}");
            return ExitCode::from(2);
        }
    };
    let config = ReplayConfig {
        self_trade_prevention: args.stp,
        ..ReplayConfig::default()
    };
    match check_replay(reader, config, args.compare) {
        Ok(report) => {
            if args.compare {
                if let Some(code) = too_few_compared(&report.compared, args.expect_books) {
                    return code;
                }
            }
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(failure) => {
            let code = if matches!(failure.error, CheckError::Read(_)) {
                2
            } else {
                1
            };
            eprintln!("{}", failure.error);
            eprint!("replay counts up to the failure:\n{}", failure.report.stats);
            ExitCode::from(code)
        }
    }
}
