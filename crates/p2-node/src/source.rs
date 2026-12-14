//! Where a replay's blocks come from: slices already in memory, or two files
//! read as a stream.
//!
//! [`Files`] keeps no block. A first scan checks the whole input (heights,
//! native diffs, block times) and keeps one `(height, block time)` pair per
//! block; every pass then reads the files again, so a pass holds the block it
//! runs and the one after it (the read-ahead is 1 block) and no more, however
//! long the window. Native diffs are joined to blocks by height while reading:
//! both files must be in height order (a diffs file out of order is an error,
//! it is never sorted in memory).

use std::borrow::Cow;
use std::io::{BufRead, BufReader, Lines};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use hl_node_convert::node::{Batch, BlockBatches, BookDiff};
use serde_json::Value;

use crate::replay::{height_at, Misaligned, ReplayBlock, ReplayError};

/// Why a source could not give the next block.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// F1/F2 refusal of the input.
    #[error(transparent)]
    Replay(#[from] ReplayError),
    /// A block that does not line up with its native diffs.
    #[error(transparent)]
    Misaligned(#[from] Misaligned),
    /// A pass got fewer (or more) blocks than the scan counted: the file
    /// changed in between, and a shorter result must not look complete.
    #[error("the pass read {read} blocks, the scan {scanned}: the input changed after the scan")]
    Changed {
        /// Blocks this pass read.
        read: usize,
        /// Blocks the scan counted.
        scanned: usize,
    },
    /// A read or decode failure, already worded with its file and line.
    #[error("{0}")]
    Text(String),
}

/// One block as a pass takes it: the raw line (decoded again inside the timed
/// span) and the prepared block it is compared with.
#[derive(Debug)]
pub struct Item<'a> {
    /// The raw `replica_cmds` line.
    pub line: Cow<'a, str>,
    /// The block with native's responses and diffs.
    pub rb: Cow<'a, ReplayBlock>,
}

static ALIVE: AtomicUsize = AtomicUsize::new(0);
static ALIVE_PEAK: AtomicUsize = AtomicUsize::new(0);

/// Most streamed items (a raw line with its prepared block) alive at once
/// since [`reset_alive_peak`]. The memory probe: a bounded read-ahead keeps it
/// at a few, however long the window.
#[must_use]
pub fn alive_peak() -> usize {
    ALIVE_PEAK.load(Relaxed)
}

/// Starts the peak again from the items alive now.
pub fn reset_alive_peak() {
    ALIVE_PEAK.store(ALIVE.load(Relaxed), Relaxed);
}

impl std::borrow::Borrow<ReplayBlock> for Item<'_> {
    fn borrow(&self) -> &ReplayBlock {
        &self.rb
    }
}

impl Drop for Item<'_> {
    fn drop(&mut self) {
        if matches!(self.rb, Cow::Owned(_)) {
            ALIVE.fetch_sub(1, Relaxed);
        }
    }
}

/// The blocks of one pass, in order.
pub type Items<'a> = Box<dyn Iterator<Item = Result<Item<'a>, SourceError>> + 'a>;

/// Blocks that can be walked once per pass.
pub trait Source {
    /// A fresh walk from the first block.
    fn open(&self) -> Result<Items<'_>, SourceError>;
    /// Number of blocks.
    fn len(&self) -> usize;
    /// No blocks.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Height of the first block whose time is before its predecessor's.
    fn first_time_regression(&self) -> Option<u64>;
}

/// Refuses a pass that did not read every block of `src`.
pub(crate) fn all_read(src: &dyn Source, read: usize) -> Result<(), SourceError> {
    let scanned = src.len();
    if read == scanned {
        Ok(())
    } else {
        Err(SourceError::Changed { read, scanned })
    }
}

/// Lines and blocks held in memory (the original shape; kept for the library
/// callers and as the reference the streamed run is tested against).
#[derive(Clone, Copy, Debug)]
pub struct Slices<'a> {
    lines: &'a [String],
    blocks: &'a [ReplayBlock],
}

impl<'a> Slices<'a> {
    /// The caller has checked that both have the same length.
    #[must_use]
    pub fn new(lines: &'a [String], blocks: &'a [ReplayBlock]) -> Self {
        Self { lines, blocks }
    }
}

impl Source for Slices<'_> {
    fn open(&self) -> Result<Items<'_>, SourceError> {
        Ok(Box::new(self.lines.iter().zip(self.blocks).map(
            |(l, b)| {
                Ok(Item {
                    line: Cow::Borrowed(l.as_str()),
                    rb: Cow::Borrowed(b),
                })
            },
        )))
    }

    fn len(&self) -> usize {
        self.blocks.len()
    }

    fn first_time_regression(&self) -> Option<u64> {
        self.blocks
            .windows(2)
            .find(|w| w[1].block().time_ns < w[0].block().time_ns)
            .map(|w| w[1].height())
    }
}

/// Native's responses and diffs of one block (echo engine input).
pub type Native = (Vec<Value>, Vec<BookDiff>);

/// A blocks file and a diffs file, read as a stream.
#[derive(Debug)]
pub struct Files {
    blocks_path: String,
    diffs_path: String,
    snapshot: u64,
    ids: Vec<(u64, u64)>,
    regression: Option<u64>,
    natives: Vec<Native>,
}

type DiffBatches = BlockBatches<BufReader<std::fs::File>, BookDiff>;

struct Stream<'a> {
    blocks_path: &'a str,
    diffs_path: &'a str,
    snapshot: u64,
    lines: Lines<BufReader<std::fs::File>>,
    /// Non-blank lines read.
    index: usize,
    diffs: DiffBatches,
    /// A diffs batch read ahead whose height is above the block's.
    pending: Option<Batch<BookDiff>>,
    _items: PhantomData<&'a ()>,
}

impl Stream<'_> {
    fn diffs_for(&mut self, height: u64) -> Result<Option<(u64, Vec<BookDiff>)>, SourceError> {
        loop {
            let b = match self.pending.take() {
                Some(b) => b,
                None => match self.diffs.next() {
                    None => return Ok(None),
                    Some(Ok(b)) => b,
                    Some(Err(e)) => {
                        return Err(SourceError::Text(format!("{}: {e}", self.diffs_path)))
                    }
                },
            };
            match b.block_number.cmp(&height) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => return Ok(Some((b.block_time_ms, b.events))),
                std::cmp::Ordering::Greater => {
                    self.pending = Some(b);
                    return Ok(None);
                }
            }
        }
    }

    /// Reads what is left of the diffs file, so a bad line anywhere in it is
    /// an error even past the last block.
    fn drain_diffs(&mut self) -> Result<(), SourceError> {
        for b in self.diffs.by_ref() {
            b.map_err(|e| SourceError::Text(format!("{}: {e}", self.diffs_path)))?;
        }
        Ok(())
    }
}

impl<'a> Iterator for Stream<'a> {
    type Item = Result<Item<'a>, SourceError>;

    fn next(&mut self) -> Option<Self::Item> {
        let line = loop {
            match self.lines.next()? {
                Err(e) => {
                    return Some(Err(SourceError::Text(format!("{}: {e}", self.blocks_path))))
                }
                Ok(l) if l.trim().is_empty() => {}
                Ok(l) => break l,
            }
        };
        let i = self.index;
        self.index += 1;
        Some((|| {
            let height = height_at(self.snapshot, i)?;
            let block = hl_block::decode_block(&line)
                .map_err(|e| SourceError::Text(format!("{}:{}: {e}", self.blocks_path, i + 1)))?;
            let diffs = self
                .diffs_for(height)?
                .ok_or(ReplayError::NoNativeDiffs { height })?;
            let rb = ReplayBlock::new(height, block, Some(diffs))?;
            if let Some(decoded) = rb.block().height {
                if decoded != height {
                    return Err(ReplayError::DecodedHeight { height, decoded }.into());
                }
            }
            let now = ALIVE.fetch_add(1, Relaxed) + 1;
            ALIVE_PEAK.fetch_max(now, Relaxed);
            Ok(Item {
                line: Cow::Owned(line),
                rb: Cow::Owned(rb),
            })
        })())
    }
}

impl Files {
    /// Reads both files once to check them (F1, F2, alignment, ordering) and
    /// to count and identify the blocks. `keep_native` also keeps every
    /// block's native data: only the echo engine, which replays it, needs
    /// that, and it holds the whole window.
    pub fn scan(
        blocks_path: &str,
        diffs_path: &str,
        snapshot: u64,
        keep_native: bool,
    ) -> Result<Self, SourceError> {
        let mut f = Self {
            blocks_path: blocks_path.to_owned(),
            diffs_path: diffs_path.to_owned(),
            snapshot,
            ids: Vec::new(),
            regression: None,
            natives: Vec::new(),
        };
        let mut s = f.stream()?;
        let mut prev: Option<u64> = None;
        let (mut ids, mut regression, mut natives) = (Vec::new(), None, Vec::new());
        for item in s.by_ref() {
            let item = item?;
            let rb = &item.rb;
            let t = rb.block().time_ns;
            if regression.is_none() && prev.is_some_and(|p| t < p) {
                regression = Some(rb.height());
            }
            prev = Some(t);
            ids.push((rb.height(), t));
            if keep_native {
                natives.push((rb.native_responses().to_vec(), rb.native_diffs().to_vec()));
            }
        }
        s.drain_diffs()?;
        f.ids = ids;
        f.regression = regression;
        f.natives = natives;
        Ok(f)
    }

    /// (height, block time ns) of every block.
    #[must_use]
    pub fn ids(&self) -> &[(u64, u64)] {
        &self.ids
    }

    /// Native data of every block; empty unless the scan kept it.
    #[must_use]
    pub fn natives(&self) -> &[Native] {
        &self.natives
    }

    fn stream(&self) -> Result<Stream<'_>, SourceError> {
        let open = |p: &str| {
            std::fs::File::open(p)
                .map(BufReader::new)
                .map_err(|e| SourceError::Text(format!("{p}: {e}")))
        };
        Ok(Stream {
            blocks_path: &self.blocks_path,
            diffs_path: &self.diffs_path,
            snapshot: self.snapshot,
            lines: open(&self.blocks_path)?.lines(),
            index: 0,
            diffs: BlockBatches::new(open(&self.diffs_path)?),
            pending: None,
            _items: PhantomData,
        })
    }
}

impl Source for Files {
    fn open(&self) -> Result<Items<'_>, SourceError> {
        Ok(Box::new(self.stream()?))
    }

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn first_time_regression(&self) -> Option<u64> {
        self.regression
    }
}
