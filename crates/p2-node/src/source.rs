//! Where a replay's blocks come from: slices already in memory, or two files
//! read as a stream.
//!
//! [`Files`] keeps no block. A first scan checks the whole input (heights,
//! native diffs, block times) and keeps one `(height, block time)` pair per
//! block; every pass then reads the files again, so a pass holds the block it
//! runs and the one after it (the read-ahead is 1 block, not yet decoded) and no
//! more, however long the window. A pass whose blocks are not the scan's ends
//! with an error. Native diffs are joined to blocks by height while reading:
//! both files must be in height order (a diffs file out of order is an error,
//! it is never sorted in memory).

use std::borrow::Cow;
use std::io::{BufRead, BufReader, Lines};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use hl_block::Block;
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
    /// The files were read again and did not give the block the scan saw.
    #[error("the input changed since the scan: block {index} is {read}, the scan had {scanned}")]
    Changed {
        /// Index in the input.
        index: usize,
        /// What this pass read.
        read: String,
        /// What the scan read.
        scanned: String,
    },
    /// A read or decode failure, already worded with its file and line.
    #[error("{0}")]
    Text(String),
}

/// One block read but not decoded: what a timed pass reads ahead.
#[derive(Debug)]
pub struct RawItem<'a> {
    /// The raw `replica_cmds` line.
    pub line: Cow<'a, str>,
    height: u64,
    native: RawNative<'a>,
    alive: Option<Alive>,
}

#[derive(Debug)]
enum RawNative<'a> {
    /// Held in memory: the block the line must decode to.
    Block(&'a ReplayBlock),
    /// From the diffs file: block time in ms and the diffs.
    Diffs((u64, Vec<BookDiff>)),
}

impl<'a> RawItem<'a> {
    /// Joins the decoded `block` of this line with native's data. `None`: the
    /// line did not decode to the block held in memory for it.
    pub fn prepare(self, block: Block) -> Result<Option<Item<'a>>, SourceError> {
        let rb = match self.native {
            RawNative::Block(b) if &block == b.block() => Cow::Borrowed(b),
            RawNative::Block(_) => return Ok(None),
            RawNative::Diffs(diffs) => {
                let height = self.height;
                if let Some(decoded) = block.height.filter(|&d| d != height) {
                    return Err(ReplayError::DecodedHeight { height, decoded }.into());
                }
                Cow::Owned(ReplayBlock::new(height, block, Some(diffs))?)
            }
        };
        Ok(Some(Item {
            rb,
            _alive: self.alive,
        }))
    }

    /// The block held in memory for this line, if there is one.
    #[must_use]
    pub fn held(&self) -> Option<&'a ReplayBlock> {
        match self.native {
            RawNative::Block(b) => Some(b),
            RawNative::Diffs(_) => None,
        }
    }
}

/// One prepared block: native's responses and diffs beside the decoded block.
#[derive(Debug)]
pub struct Item<'a> {
    /// The block with native's responses and diffs.
    pub rb: Cow<'a, ReplayBlock>,
    _alive: Option<Alive>,
}

/// Counts one streamed block while it is held, raw or prepared.
#[derive(Debug)]
struct Alive;

impl Alive {
    fn new() -> Self {
        let now = ALIVE.fetch_add(1, Relaxed) + 1;
        ALIVE_PEAK.fetch_max(now, Relaxed);
        Self
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        ALIVE.fetch_sub(1, Relaxed);
    }
}

static ALIVE: AtomicUsize = AtomicUsize::new(0);
static ALIVE_PEAK: AtomicUsize = AtomicUsize::new(0);

/// Most streamed items (a raw line or its prepared block) alive at once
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

/// The blocks of one pass, in order.
pub type Items<'a> = Box<dyn Iterator<Item = Result<Item<'a>, SourceError>> + 'a>;
/// The blocks of one pass, in order, not decoded.
pub type RawItems<'a> = Box<dyn Iterator<Item = Result<RawItem<'a>, SourceError>> + 'a>;

/// Blocks that can be walked once per pass.
pub trait Source {
    /// A fresh walk from the first block.
    fn open(&self) -> Result<Items<'_>, SourceError>;
    /// The same walk with the lines not decoded, for a pass that times the
    /// decode itself.
    fn open_raw(&self) -> Result<RawItems<'_>, SourceError>;
    /// (height, block time ns) of block `index`, as checked before any pass.
    fn id(&self, index: usize) -> Option<(u64, u64)>;
    /// Number of blocks.
    fn len(&self) -> usize;
    /// No blocks.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Height of the first block whose time is before its predecessor's.
    fn first_time_regression(&self) -> Option<u64>;
}

fn named(id: Option<(u64, u64)>) -> String {
    id.map_or("missing".to_owned(), |(height, time_ns)| {
        format!("height {height}, block time {time_ns} ns")
    })
}

/// Block `index` of a pass must be the one the scan saw. `None`: the pass
/// ended before `index`.
pub(crate) fn same_as_scan(
    src: &dyn Source,
    index: usize,
    read: Option<(u64, u64)>,
) -> Result<(), SourceError> {
    let scanned = src.id(index);
    if read == scanned {
        return Ok(());
    }
    Err(SourceError::Changed {
        index,
        read: named(read),
        scanned: named(scanned),
    })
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
        Ok(Box::new(self.blocks.iter().map(|b| {
            Ok(Item {
                rb: Cow::Borrowed(b),
                _alive: None,
            })
        })))
    }

    fn open_raw(&self) -> Result<RawItems<'_>, SourceError> {
        Ok(Box::new(self.lines.iter().zip(self.blocks).map(
            |(l, b)| {
                Ok(RawItem {
                    line: Cow::Borrowed(l.as_str()),
                    height: b.height(),
                    native: RawNative::Block(b),
                    alive: None,
                })
            },
        )))
    }

    fn id(&self, index: usize) -> Option<(u64, u64)> {
        let b = self.blocks.get(index)?;
        Some((b.height(), b.block().time_ns))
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

impl<'a> Stream<'a> {
    /// The next block, decoded and joined with native's data.
    fn next_prepared(&mut self) -> Option<Result<Item<'a>, SourceError>> {
        let raw = match self.next()? {
            Ok(raw) => raw,
            Err(e) => return Some(Err(e)),
        };
        let at = format!("{}:{}", self.blocks_path, self.index);
        Some((|| {
            let block = hl_block::decode_block(&raw.line)
                .map_err(|e| SourceError::Text(format!("{at}: {e}")))?;
            raw.prepare(block)?
                .ok_or_else(|| SourceError::Text(format!("{at}: not the block held for it")))
        })())
    }
}

impl<'a> Iterator for Stream<'a> {
    type Item = Result<RawItem<'a>, SourceError>;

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
            let diffs = self
                .diffs_for(height)?
                .ok_or(ReplayError::NoNativeDiffs { height })?;
            Ok(RawItem {
                line: Cow::Owned(line),
                height,
                native: RawNative::Diffs(diffs),
                alive: Some(Alive::new()),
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
        while let Some(item) = s.next_prepared() {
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
        let mut s = self.stream()?;
        Ok(Box::new(std::iter::from_fn(move || s.next_prepared())))
    }

    fn open_raw(&self) -> Result<RawItems<'_>, SourceError> {
        Ok(Box::new(self.stream()?))
    }

    fn id(&self, index: usize) -> Option<(u64, u64)> {
        self.ids.get(index).copied()
    }

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn first_time_regression(&self) -> Option<u64> {
        self.regression
    }
}
