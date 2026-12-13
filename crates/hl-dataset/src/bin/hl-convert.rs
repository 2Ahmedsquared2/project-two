//! `hl-convert`: convert the Hyperliquid Reason's public-data capture to
//! dataset format v2 and print what it saw as JSON.
//!
//! ```text
//! hl-convert --meta meta.json --blocks blocks_core.ndjson|- --l2 l2_anchored.ndjson --out dataset.jsonl [--strict]
//! ```
//!
//! `--blocks -` reads stdin, so the gzip file can be piped through `zcat`.
//! Exit codes: 0 converted; 1 converted but `--strict` and some leg broke the
//! tick/lot rule, failed to parse or had an L2 snapshot dropped; 2 usage or
//! conversion error. The output is written to a temporary file beside `--out`
//! and renamed over it only when the conversion succeeded, so a failed run
//! leaves no partial dataset and `--out` may not be one of the inputs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use hl_dataset::convert::{assets_from_meta, convert, ConvertStats};

const USAGE: &str = "usage: hl-convert --meta META --blocks BLOCKS|- --l2 L2 --out OUT [--strict]";

#[derive(Default)]
struct Args {
    meta: Option<PathBuf>,
    blocks: Option<PathBuf>,
    l2: Option<PathBuf>,
    out: Option<PathBuf>,
    strict: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args_os().skip(1);
    while let Some(arg) = it.next() {
        let slot = match arg.to_str() {
            Some("--meta") => &mut a.meta,
            Some("--blocks") => &mut a.blocks,
            Some("--l2") => &mut a.l2,
            Some("--out") => &mut a.out,
            Some("--strict") => {
                a.strict = true;
                continue;
            }
            _ => return Err(USAGE.to_owned()),
        };
        *slot = Some(PathBuf::from(it.next().ok_or_else(|| USAGE.to_owned())?));
    }
    Ok(a)
}

/// True when both paths name the same file (hardlinks and symlinks included).
fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (ma, mb) = (fs::metadata(a)?, fs::metadata(b)?);
        Ok(ma.dev() == mb.dev() && ma.ino() == mb.ino())
    }
    #[cfg(not(unix))]
    {
        Ok(fs::canonicalize(a)? == fs::canonicalize(b)?)
    }
}

/// Refuse an output that is the same file as an input, by identity not spelling.
fn protect_inputs(inputs: &[&Path], out: &Path) -> Result<(), String> {
    match fs::metadata(out) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", out.display())),
    }
    for input in inputs {
        if same_file(input, out).map_err(|e| format!("{}: {e}", input.display()))? {
            return Err(format!(
                "output {} aliases input {}",
                out.display(),
                input.display()
            ));
        }
    }
    Ok(())
}

/// A temporary file beside the output; removed on drop unless published.
struct Temp {
    path: PathBuf,
    published: bool,
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn run(a: &Args) -> Result<ConvertStats, String> {
    let need = |p: &Option<PathBuf>| p.clone().ok_or_else(|| USAGE.to_owned());
    let (meta, blocks, l2, out) = (
        need(&a.meta)?,
        need(&a.blocks)?,
        need(&a.l2)?,
        need(&a.out)?,
    );
    let mut inputs: Vec<&Path> = vec![&meta, &l2];
    if blocks.as_os_str() != "-" {
        inputs.push(&blocks);
    }
    protect_inputs(&inputs, &out)?;
    let meta_text = fs::read_to_string(&meta).map_err(|e| format!("{}: {e}", meta.display()))?;
    let l2_text = fs::read_to_string(&l2).map_err(|e| format!("{}: {e}", l2.display()))?;
    let assets = assets_from_meta(&meta_text).map_err(|e| e.to_string())?;
    let input: Box<dyn BufRead> = if blocks.as_os_str() == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(BufReader::new(
            File::open(&blocks).map_err(|e| format!("{}: {e}", blocks.display()))?,
        ))
    };
    let source = format!(
        "hl-convert from Hyperliquid Reason public-data capture: explorer blockDetails ({}), l2Book anchored ({}), meta ({})",
        blocks.display(),
        l2.display(),
        meta.display()
    );
    // A sibling temporary file keeps the rename on one filesystem.
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = out
        .file_name()
        .ok_or_else(|| format!("{}: not a file path", out.display()))?
        .to_string_lossy();
    let mut temp = Temp {
        path: parent.join(format!(".{name}.tmp{}", std::process::id())),
        published: false,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp.path)
        .map_err(|e| format!("{}: {e}", temp.path.display()))?;
    let mut writer = BufWriter::new(file);
    let stats =
        convert(&assets, &source, input, &l2_text, &mut writer).map_err(|e| e.to_string())?;
    writer
        .flush()
        .map_err(|e| format!("{}: {e}", out.display()))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|e| format!("{}: {e}", out.display()))?;
    protect_inputs(&inputs, &out)?;
    fs::rename(&temp.path, &out).map_err(|e| format!("{}: {e}", out.display()))?;
    temp.published = true;
    Ok(stats)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(m) => {
            eprintln!("{m}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(stats) => {
            match serde_json::to_string_pretty(&stats) {
                Ok(s) => println!("{s}"),
                Err(e) => eprintln!("could not print stats: {e}"),
            }
            let bad = stats.px_violations
                + stats.sz_violations
                + stats.parse_failures
                + stats.l2_level_violations
                + stats.l2_duplicates
                + stats.l2_unknown_coin
                + stats.l2_out_of_range;
            if args.strict && bad > 0 {
                eprintln!(
                    "--strict: {bad} tick/lot violation(s), parse failure(s) or dropped L2 snapshot(s)"
                );
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Err(m) => {
            eprintln!("error: {m}");
            ExitCode::from(2)
        }
    }
}
