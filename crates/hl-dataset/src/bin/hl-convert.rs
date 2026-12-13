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
//! leaves no partial dataset and `--out` may not be one of the inputs, stdin
//! redirected from a file included (a file piped in by another program cannot
//! be recognised). An existing `--out` must be writable and keeps its
//! permissions, a symlink is followed, and a pipe or a device such as
//! `/dev/null` is written to directly.

use std::collections::hash_map::RandomState;
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufReader, BufWriter, Write};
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

/// An input, opened once: the file that is read is the file that is protected.
struct Input<'a> {
    path: &'a Path,
    file: File,
}

impl<'a> Input<'a> {
    fn open(path: &'a Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { path, file })
    }

    /// Standard input as a file, so that a redirected one has an identity too.
    #[cfg(unix)]
    fn stdin(path: &'a Path) -> Result<Self, String> {
        use std::os::fd::AsFd;
        let fd = io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| format!("stdin: {e}"))?;
        Ok(Self {
            path,
            file: File::from(fd),
        })
    }

    #[cfg(windows)]
    fn stdin(path: &'a Path) -> Result<Self, String> {
        use std::os::windows::io::AsHandle;
        let handle = io::stdin()
            .as_handle()
            .try_clone_to_owned()
            .map_err(|e| format!("stdin: {e}"))?;
        Ok(Self {
            path,
            file: File::from(handle),
        })
    }

    fn read_to_string(&self) -> Result<String, String> {
        io::read_to_string(&self.file).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    /// True when `out` names this file (hard links and symlinks included).
    #[cfg(unix)]
    fn is_same_file(&self, out: &Path) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let (a, b) = (self.file.metadata()?, fs::metadata(out)?);
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }

    /// Without device and inode only the resolved names can be compared: a
    /// hard link or a redirected stdin is not seen.
    #[cfg(not(unix))]
    fn is_same_file(&self, out: &Path) -> io::Result<bool> {
        Ok(self.path.as_os_str() != "-" && fs::canonicalize(self.path)? == fs::canonicalize(out)?)
    }
}

/// Refuse an output that is the same file as an input, by identity not spelling.
fn protect_inputs(inputs: &[&Input<'_>], out: &Path) -> Result<(), String> {
    match fs::metadata(out) {
        // Only a regular file holds data to lose; `/dev/null` may be both.
        Ok(m) if !m.is_file() => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", out.display())),
    }
    for input in inputs {
        if input
            .is_same_file(out)
            .map_err(|e| format!("{}: {e}", input.path.display()))?
        {
            return Err(format!(
                "output {} aliases input {}",
                out.display(),
                input.path.display()
            ));
        }
    }
    Ok(())
}

/// How `--out` is written.
enum Target {
    /// A pipe or character device (`/dev/null`): written to directly, because
    /// a rename would replace it with a regular file.
    Stream,
    /// A regular file: a temporary file beside `path` is renamed over it.
    File {
        path: PathBuf,
        /// Those of the file being replaced.
        permissions: Option<Permissions>,
    },
}

#[cfg(unix)]
fn is_stream(m: &Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    m.file_type().is_fifo() || m.file_type().is_char_device()
}

#[cfg(not(unix))]
fn is_stream(_: &Metadata) -> bool {
    false
}

/// Decide how to write `out`, refusing one that a plain open would refuse too.
fn target(out: &Path) -> Result<Target, String> {
    let fail = |e: io::Error| format!("{}: {e}", out.display());
    let meta = match fs::metadata(out) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if out.is_symlink() {
                return Err(format!("{}: symlink to a missing file", out.display()));
            }
            return Ok(Target::File {
                path: out.to_path_buf(),
                permissions: None,
            });
        }
        Err(e) => return Err(fail(e)),
    };
    if is_stream(&meta) {
        return Ok(Target::Stream);
    }
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", out.display()));
    }
    if meta.permissions().readonly() {
        return Err(format!("{}: read-only", out.display()));
    }
    // A rename needs no right to write the file it replaces, so ask for it here.
    OpenOptions::new().write(true).open(out).map_err(fail)?;
    Ok(Target::File {
        // Through a symlink: the file it names is replaced, not the link.
        path: fs::canonicalize(out).map_err(fail)?,
        permissions: Some(meta.permissions()),
    })
}

/// A temporary file this run created; removed on drop unless published.
struct Temp {
    path: PathBuf,
    published: bool,
}

impl Temp {
    /// Create a new file in `parent`, taking the next name while one is in use.
    /// The guard exists only once the file does, so it never removes another's.
    fn create(parent: &Path, mut next: impl FnMut() -> u64) -> Result<(Self, File), String> {
        let mut tries = 0;
        loop {
            let path = parent.join(format!(".hl-convert.tmp-{:016x}", next()));
            tries += 1;
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    let published = false;
                    return Ok((Self { path, published }, file));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 16 => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

/// A random number from the standard library's hash seeds.
fn random() -> u64 {
    RandomState::new().build_hasher().finish()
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
    let meta_in = Input::open(&meta)?;
    let l2_in = Input::open(&l2)?;
    let blocks_in = if blocks.as_os_str() == "-" {
        Input::stdin(&blocks)?
    } else {
        Input::open(&blocks)?
    };
    let inputs = [&meta_in, &l2_in, &blocks_in];
    protect_inputs(&inputs, &out)?;
    let target = target(&out)?;
    let meta_text = meta_in.read_to_string()?;
    let l2_text = l2_in.read_to_string()?;
    let assets = assets_from_meta(&meta_text).map_err(|e| e.to_string())?;
    let source = format!(
        "hl-convert from Hyperliquid Reason public-data capture: explorer blockDetails ({}), l2Book anchored ({}), meta ({})",
        blocks.display(),
        l2.display(),
        meta.display()
    );
    let fail = |e: io::Error| format!("{}: {e}", out.display());
    let write = |file: &File| {
        let mut writer = BufWriter::new(file);
        let input = BufReader::new(&blocks_in.file);
        let stats =
            convert(&assets, &source, input, &l2_text, &mut writer).map_err(|e| e.to_string())?;
        writer.flush().map_err(fail)?;
        Ok::<_, String>(stats)
    };
    let (path, permissions) = match target {
        Target::Stream => return write(&OpenOptions::new().write(true).open(&out).map_err(fail)?),
        Target::File { path, permissions } => (path, permissions),
    };
    // A sibling temporary file keeps the rename on one filesystem.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if path.file_name().is_none() {
        return Err(format!("{}: not a file path", out.display()));
    }
    let (mut temp, file) = Temp::create(parent, random)?;
    if let Some(p) = permissions {
        // Before the first byte, so a private output is never readable by others.
        file.set_permissions(p).map_err(fail)?;
    }
    let stats = write(&file)?;
    file.sync_all().map_err(fail)?;
    protect_inputs(&inputs, &path)?;
    fs::rename(&temp.path, &path).map_err(fail)?;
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_taken_temporary_name_is_skipped_and_its_file_kept() {
        let d = std::env::temp_dir().join(format!("hl-convert-temp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let taken = d.join(format!(".hl-convert.tmp-{:016x}", 1));
        fs::write(&taken, "precious\n").unwrap();

        // a free name after the taken one is used, and only that file is removed
        let mut names = 1..;
        let (temp, _) = Temp::create(&d, || names.next().unwrap()).unwrap();
        let created = temp.path.clone();
        assert_ne!(created, taken);
        assert!(created.exists());
        drop(temp);
        assert!(!created.exists());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "precious\n");

        // no free name: an error, and the file is still there
        assert!(Temp::create(&d, || 1).is_err());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "precious\n");
        fs::remove_dir_all(&d).unwrap();
    }
}
