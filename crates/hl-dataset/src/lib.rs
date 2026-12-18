//! Versioned on-disk format for a recorded `HyperCore` dataset (format v2).
//!
//! A dataset is a contiguous run of blocks, each with the transactions it
//! carried (raw signed actions, in the file order of the block) and, when the
//! capture knows them, the per-order effects those transactions had on each
//! asset's resting book. After any block, zero or more recorded book states
//! follow: full per-order `l4_book` states or aggregated `l2_book` states
//! (price, total size, order count), one per asset at most. It is the ground
//! truth `book-check` replays a candidate book against.
//!
//! The format is specified in `docs/dataset-format.md` at the repository root;
//! this crate is its reader and writer and enforces its structural rules on
//! both paths. Every price and size is an integer (ticks and lots, scaled by
//! the header's per-asset [`AssetMeta`]); the original decimal strings may sit
//! beside them for audit and are checked against the integers on read.
//!
//! The encoding is JSON Lines. That is not a hot-path format and is not meant
//! to be: it is written by a capture tool, read by a checker, and inspected by
//! people with `head` and `jq`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{BufRead, Write};
use std::marker::PhantomData;

use hl_book_ref::{BookSnapshot, Level, Lots, Oid, Px};
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeSeed, IgnoredAny, IntoDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

pub mod action;
pub mod convert;
pub mod decimal;

pub use records::{AssetOp, Header};

/// The format version this crate writes and the only one it reads.
pub const FORMAT_VERSION: u32 = 2;

mod records {
    //! `#[serde(flatten)]` expands to a visitor over arbitrary JSON values whose
    //! generated code names `f32`/`f64`, which the workspace `clippy.toml` bans.
    //! No float reaches any field of ours; the ban is lifted for this module only.
    #![allow(clippy::disallowed_types)]

    use std::collections::BTreeMap;

    use hl_book_ref::BookOp;
    use serde::{Deserialize, Serialize};

    use super::AssetMeta;

    /// The first record of a dataset: what was captured and how to read the integers.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Header {
        /// Format version; see [`FORMAT_VERSION`](super::FORMAT_VERSION).
        pub format_version: u32,
        /// Chain the blocks come from, e.g. `mainnet` or `testnet`.
        pub chain: String,
        /// Height of the first block in the file.
        pub first_height: u64,
        /// Free-text provenance: capture tool, endpoints, dates. Never parsed.
        pub source: String,
        /// Every asset whose ops or books appear in the file.
        pub assets: Vec<AssetMeta>,
        /// Any other header fields. Preserved verbatim so a capture tool can add
        /// provenance before this crate knows the field.
        #[serde(flatten)]
        pub extra: BTreeMap<String, serde_json::Value>,
    }

    /// One per-order book effect, tagged with the asset whose book it changes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct AssetOp {
        /// Asset index (perp: position in `meta.universe`; spot: 10000 + index).
        pub asset: u32,
        /// The effect.
        #[serde(flatten)]
        pub op: BookOp,
    }
}

/// Per-asset metadata needed to read integer prices and sizes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AssetMeta {
    /// Hyperliquid asset index: perp = position in `meta.universe`, spot = 10000 + spot index.
    pub asset_index: u32,
    /// Coin name, e.g. `BTC` or `PURR/USDC`.
    pub name: String,
    /// `szDecimals`: `size = sz_lots / 10^sz_decimals`.
    pub sz_decimals: u32,
    /// Spot (true) or perp (false).
    pub is_spot: bool,
    /// Price grid: `price = px_ticks / 10^max_price_decimals`. Must equal
    /// `6 - sz_decimals` for perps and `8 - sz_decimals` for spot.
    pub max_price_decimals: u32,
}

/// Why an [`AssetMeta`] is not usable.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AssetMetaError {
    /// `sz_decimals` exceeds the decimal budget (6 perp, 8 spot).
    #[error("sz_decimals {sz_decimals} exceeds the {budget}-decimal budget")]
    SzDecimalsTooLarge {
        /// The value given.
        sz_decimals: u32,
        /// 6 for perps, 8 for spot.
        budget: u32,
    },
    /// `max_price_decimals` disagrees with the rule.
    #[error("max_price_decimals {found}, expected {expected}")]
    PriceDecimalsMismatch {
        /// Value the rule gives.
        expected: u32,
        /// Value found.
        found: u32,
    },
}

impl AssetMeta {
    /// Build the metadata, deriving `max_price_decimals` from Hyperliquid's
    /// rule: at most `6 - szDecimals` price decimals for perps and
    /// `8 - szDecimals` for spot (Hyperliquid docs, "Tick and lot size").
    pub fn new(
        asset_index: u32,
        name: &str,
        sz_decimals: u32,
        is_spot: bool,
    ) -> Result<Self, AssetMetaError> {
        Ok(Self {
            asset_index,
            name: name.to_owned(),
            sz_decimals,
            is_spot,
            max_price_decimals: Self::price_decimals(sz_decimals, is_spot)?,
        })
    }

    fn price_decimals(sz_decimals: u32, is_spot: bool) -> Result<u32, AssetMetaError> {
        let budget: u32 = if is_spot { 8 } else { 6 };
        budget
            .checked_sub(sz_decimals)
            .ok_or(AssetMetaError::SzDecimalsTooLarge {
                sz_decimals,
                budget,
            })
    }

    /// Check a deserialised value against the rule.
    pub fn validate(&self) -> Result<(), AssetMetaError> {
        let expected = Self::price_decimals(self.sz_decimals, self.is_spot)?;
        if expected != self.max_price_decimals {
            return Err(AssetMetaError::PriceDecimalsMismatch {
                expected,
                found: self.max_price_decimals,
            });
        }
        Ok(())
    }

    /// A decimal price string in integer ticks.
    pub fn px_ticks(&self, px: &str) -> Result<u64, decimal::DecimalError> {
        decimal::parse_units(px, self.max_price_decimals)
    }

    /// An order or resting-level price in ticks under the full tick rule: at
    /// most `max_price_decimals` decimals and at most 5 significant figures,
    /// unless the price is an integer (Hyperliquid docs, "Tick and lot size";
    /// `ACTION_ORDERING.md` §4.1).
    pub fn order_px_ticks(&self, px: &str) -> Result<u64, TickError> {
        let ticks = self.px_ticks(px).map_err(TickError::Decimal)?;
        let (int, frac) = px.split_once('.').unwrap_or((px, ""));
        let frac = frac.trim_end_matches('0');
        if !frac.is_empty() {
            let digits = int.trim_start_matches('0').len() + frac.len();
            let significant = if int.trim_start_matches('0').is_empty() {
                frac.trim_start_matches('0').len()
            } else {
                digits
            };
            if significant > 5 {
                return Err(TickError::TooManySignificantFigures);
            }
        }
        Ok(ticks)
    }

    /// A decimal size string in integer lots.
    pub fn sz_lots(&self, sz: &str) -> Result<u64, decimal::DecimalError> {
        decimal::parse_units(sz, self.sz_decimals)
    }
}

/// Why a price breaks the tick rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum TickError {
    /// Not a decimal, or more decimals than `max_price_decimals`.
    #[error("{0}")]
    Decimal(decimal::DecimalError),
    /// A non-integer price with more than 5 significant figures.
    #[error("more than 5 significant figures in a non-integer price")]
    TooManySignificantFigures,
}

/// A raw JSON value kept byte for byte (key order, spacing, number strings):
/// the signed action exactly as the source returned it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RawJson(Box<serde_json::value::RawValue>);

impl RawJson {
    /// Wrap a JSON text. Fails if it is not valid JSON.
    pub fn from_string(json: String) -> Result<Self, serde_json::Error> {
        serde_json::value::RawValue::from_string(json).map(Self)
    }

    /// The JSON text, exactly as stored.
    #[must_use]
    pub fn get(&self) -> &str {
        self.0.get()
    }
}

impl From<Box<serde_json::value::RawValue>> for RawJson {
    fn from(raw: Box<serde_json::value::RawValue>) -> Self {
        Self(raw)
    }
}

impl PartialEq for RawJson {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for RawJson {}

/// One transaction as listed in the block (explorer `blockDetails` order,
/// which is `HyperCore`'s execution order).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tx {
    /// Transaction time in ms since the Unix epoch, when the source gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// Signer address.
    pub user: String,
    /// Transaction hash.
    pub hash: String,
    /// `null` if the action succeeded, else the error string.
    #[serde(default)]
    pub error: Option<String>,
    /// The signed action as submitted, raw.
    pub action: RawJson,
}

/// One block: its transactions and, when known, their per-order book effects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    /// Block height.
    pub height: u64,
    /// Block time in ms since the Unix epoch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// Block hash, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Proposer address, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposer: Option<String>,
    /// Transactions in file order. May be empty.
    #[serde(default)]
    pub txs: Vec<Tx>,
    /// Per-order book effects in application order, across assets. Empty when
    /// the capture only has raw actions.
    #[serde(default)]
    pub ops: Vec<AssetOp>,
}

/// One resting order in an L4 level.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L4Order {
    /// Order id.
    pub oid: u64,
    /// Remaining size in lots.
    pub sz_lots: u64,
    /// Owner address, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// One L4 price level: its orders in queue order, front first.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L4Level {
    /// Price in ticks.
    pub px_ticks: u64,
    /// Original decimal price string, for audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub px: Option<String>,
    /// Orders, front of queue first.
    pub orders: Vec<L4Order>,
}

/// Full per-order book of one asset after a block.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L4Book {
    /// Height of the block this state follows.
    pub height: u64,
    /// Asset index.
    pub asset: u32,
    /// Source timestamp, ms, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// Bid levels, highest first.
    pub bids: Vec<L4Level>,
    /// Ask levels, lowest first.
    pub asks: Vec<L4Level>,
}

impl L4Book {
    /// As a reference-book snapshot (drops users and decimal strings).
    #[must_use]
    pub fn to_snapshot(&self) -> BookSnapshot {
        let conv = |levels: &[L4Level]| -> Vec<Level> {
            levels
                .iter()
                .map(|l| Level {
                    px: Px(l.px_ticks),
                    orders: l
                        .orders
                        .iter()
                        .map(|o| (Oid(o.oid), Lots(o.sz_lots)))
                        .collect(),
                })
                .collect()
        };
        BookSnapshot {
            bids: conv(&self.bids),
            asks: conv(&self.asks),
        }
    }

    /// From a reference-book snapshot.
    #[must_use]
    pub fn from_snapshot(height: u64, asset: u32, snap: &BookSnapshot) -> Self {
        let conv = |levels: &[Level]| -> Vec<L4Level> {
            levels
                .iter()
                .map(|l| L4Level {
                    px_ticks: l.px.0,
                    px: None,
                    orders: l
                        .orders
                        .iter()
                        .map(|&(oid, sz)| L4Order {
                            oid: oid.0,
                            sz_lots: sz.0,
                            user: None,
                        })
                        .collect(),
                })
                .collect()
        };
        Self {
            height,
            asset,
            time_ms: None,
            bids: conv(&snap.bids),
            asks: conv(&snap.asks),
        }
    }
}

/// One aggregated L2 level, as in the public `l2Book` (`px`, `sz`, `n`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L2Level {
    /// Price in ticks.
    pub px_ticks: u64,
    /// Total size in lots.
    pub sz_lots: u64,
    /// Number of resting orders.
    pub n: u32,
    /// Original decimal price string, for audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub px: Option<String>,
    /// Original decimal size string, for audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sz: Option<String>,
}

/// Aggregated book of one asset after a block.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L2Book {
    /// Height of the block this state is anchored to.
    pub height: u64,
    /// Asset index.
    pub asset: u32,
    /// Source timestamp, ms (public `l2Book.time`), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// Levels per side the source returns at most (public `l2Book`: 20): at
    /// least 1, and no side may hold more levels than this. When a
    /// side has exactly this many levels the book may continue beyond them, so
    /// the checker compares only the top `depth`. `None`: the whole book.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    /// Bid levels, highest first.
    pub bids: Vec<L2Level>,
    /// Ask levels, lowest first.
    pub asks: Vec<L2Level>,
}

/// A recorded book state: aggregated (`l2_book`) or per-order (`l4_book`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BookState {
    /// Aggregated levels.
    L2(L2Book),
    /// Per-order queues.
    L4(L4Book),
}

impl BookState {
    /// Height of the block this state follows.
    #[must_use]
    pub fn height(&self) -> u64 {
        match self {
            BookState::L2(b) => b.height,
            BookState::L4(b) => b.height,
        }
    }

    /// Asset index.
    #[must_use]
    pub fn asset(&self) -> u32 {
        match self {
            BookState::L2(b) => b.asset,
            BookState::L4(b) => b.asset,
        }
    }
}

/// One block and the book states recorded after it (possibly none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The block.
    pub block: Block,
    /// Recorded states after the block, in file order, at most one per asset.
    pub books: Vec<BookState>,
}

/// Why a dataset could not be read. `line` is 1-based.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// Underlying I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// A line is not a valid record.
    #[error("line {line}: invalid record: {source}")]
    Json {
        /// 1-based line number.
        line: usize,
        /// The JSON error.
        source: serde_json::Error,
    },
    /// A line's `kind` is not one this version knows.
    #[error("line {line}: unknown record kind {kind:?}")]
    UnknownKind {
        /// 1-based line number.
        line: usize,
        /// The kind found.
        kind: String,
    },
    /// The file is empty or its first record is not a header.
    #[error("the first line must be a header record")]
    MissingHeader,
    /// A second header appeared after the first.
    #[error("line {line}: a second header record")]
    DuplicateHeader {
        /// 1-based line number.
        line: usize,
    },
    /// The header's version is not one this crate reads.
    #[error("unsupported format_version {0} (this reader supports {FORMAT_VERSION})")]
    UnsupportedVersion(u32),
    /// A header asset entry is invalid or repeated.
    #[error("header: asset {asset}: {reason}")]
    BadAssetMeta {
        /// Asset index.
        asset: u32,
        /// What is wrong.
        reason: String,
    },
    /// A record breaks a structural rule of the format (the same rules the
    /// [`Writer`] enforces).
    #[error("line {line}: {source}")]
    Rule {
        /// 1-based line number.
        line: usize,
        /// The rule broken.
        source: RuleError,
    },
}

/// Why a record could not be written.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// Underlying I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Serialisation failure (should not happen for these types).
    #[error("serialisation error: {0}")]
    Json(#[from] serde_json::Error),
    /// A header asset entry is invalid or repeated.
    #[error("header: asset {0}: invalid or repeated")]
    BadAssetMeta(u32),
    /// A record breaks a structural rule of the format (the same rules the
    /// [`Reader`] enforces), so it was not written.
    #[error(transparent)]
    Rule(#[from] RuleError),
    /// An earlier output error may have left a torn record in the sink, so the
    /// writer refuses every later call. Carries the original error's kind.
    #[error("writer poisoned by an earlier output error ({0:?})")]
    Poisoned(std::io::ErrorKind),
}

/// A structural rule of the format, enforced identically by [`Writer`] and
/// [`Reader`] through one validator, so anything written is readable.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    /// An op or book names an asset the header does not declare.
    #[error("asset {0} is not declared in the header")]
    UnknownAsset(u32),
    /// Block heights are not contiguous from `first_height`.
    #[error("expected block height {expected}, found {found}")]
    HeightGap {
        /// The height expected next.
        expected: u64,
        /// The height the record carried.
        found: u64,
    },
    /// A block follows the block at `u64::MAX`: no height can continue the run.
    #[error("height overflow: no block can follow height {0}")]
    HeightOverflow(u64),
    /// A book record does not follow the block with its height.
    #[error("book record for height {0} does not follow its block")]
    BookWithoutBlock(u64),
    /// A second book for the same asset after one block.
    #[error("a second book for asset {0} after the same block")]
    DuplicateBook(u32),
    /// Levels are not strictly best-first on a side.
    #[error("{side} levels are not strictly best-first at {px_ticks} ticks")]
    UnsortedLevels {
        /// `bids` or `asks`.
        side: &'static str,
        /// First out-of-order price.
        px_ticks: u64,
    },
    /// An L2 record of depth 0 holds no level, so no book could differ from it.
    #[error("depth 0 records no level to compare")]
    ZeroDepth,
    /// An L2 side holds more levels than the record's own `depth`.
    #[error("{side} has {levels} levels, more than its depth {depth}")]
    TooManyLevels {
        /// `bids` or `asks`.
        side: &'static str,
        /// Levels on that side.
        levels: usize,
        /// The record's `depth`.
        depth: u32,
    },
    /// An audit decimal string disagrees with its integer.
    #[error("decimal {text:?} is not {units} units")]
    DecimalMismatch {
        /// The decimal string.
        text: String,
        /// The integer beside it.
        units: u64,
    },
    /// An L4 level's order sizes sum past `u64::MAX` lots.
    #[error("{side} level at {px_ticks} ticks: total size overflows u64 lots")]
    LevelSizeOverflow {
        /// `bids` or `asks`.
        side: &'static str,
        /// The level's price.
        px_ticks: u64,
    },
}

/// The structural rules shared by [`Writer`] and [`Reader`]: contiguous
/// heights, declared assets, books after their block (one per asset), sorted
/// levels, an L2 `depth` that covers its levels, decimal audit strings that
/// match their integers, and representable L4 level totals.
#[derive(Debug)]
struct Rules {
    assets: BTreeMap<u32, AssetMeta>,
    /// The height the next block must carry; `None` after a block at `u64::MAX`.
    next_height: Option<u64>,
    last_block: Option<u64>,
    books_after_block: BTreeSet<u32>,
}

impl Rules {
    fn new(header: &Header) -> Result<Self, (u32, String)> {
        let mut assets = BTreeMap::new();
        for a in &header.assets {
            a.validate().map_err(|e| (a.asset_index, e.to_string()))?;
            if assets.insert(a.asset_index, a.clone()).is_some() {
                return Err((a.asset_index, "declared twice".to_owned()));
            }
        }
        Ok(Self {
            assets,
            next_height: Some(header.first_height),
            last_block: None,
            books_after_block: BTreeSet::new(),
        })
    }

    /// Check a block and, if it passes, record it as the latest.
    fn block(&mut self, block: &Block) -> Result<(), RuleError> {
        self.check_block(block)?;
        self.commit_block(block.height);
        Ok(())
    }

    /// Check a block without changing any state.
    fn check_block(&self, block: &Block) -> Result<(), RuleError> {
        let Some(expected) = self.next_height else {
            // The previous block was at u64::MAX.
            return Err(RuleError::HeightOverflow(u64::MAX));
        };
        if block.height != expected {
            return Err(RuleError::HeightGap {
                expected,
                found: block.height,
            });
        }
        if let Some(op) = block
            .ops
            .iter()
            .find(|o| !self.assets.contains_key(&o.asset))
        {
            return Err(RuleError::UnknownAsset(op.asset));
        }
        Ok(())
    }

    /// Record a block that passed [`Rules::check_block`] as the latest.
    fn commit_block(&mut self, height: u64) {
        self.next_height = height.checked_add(1);
        self.last_block = Some(height);
        self.books_after_block.clear();
    }

    /// Check a book state and, if it passes, record it after the latest block.
    fn book(&mut self, book: &BookState) -> Result<(), RuleError> {
        self.check_book(book)?;
        self.commit_book(book.asset());
        Ok(())
    }

    /// Check a book state without changing any state.
    fn check_book(&self, book: &BookState) -> Result<(), RuleError> {
        if self.last_block != Some(book.height()) {
            return Err(RuleError::BookWithoutBlock(book.height()));
        }
        let asset = book.asset();
        let meta = self
            .assets
            .get(&asset)
            .ok_or(RuleError::UnknownAsset(asset))?;
        if self.books_after_block.contains(&asset) {
            return Err(RuleError::DuplicateBook(asset));
        }
        match book {
            BookState::L2(b) => {
                if b.depth == Some(0) {
                    return Err(RuleError::ZeroDepth);
                }
                for (side, levels) in [("bids", &b.bids), ("asks", &b.asks)] {
                    if let Some(depth) = b.depth {
                        if usize::try_from(depth).is_ok_and(|d| levels.len() > d) {
                            return Err(RuleError::TooManyLevels {
                                side,
                                levels: levels.len(),
                                depth,
                            });
                        }
                    }
                    check_sorted(side, levels.iter().map(|l| l.px_ticks))?;
                    for l in levels {
                        audit(l.px.as_deref(), l.px_ticks, meta.max_price_decimals)?;
                        audit(l.sz.as_deref(), l.sz_lots, meta.sz_decimals)?;
                    }
                }
            }
            BookState::L4(b) => {
                for (side, levels) in [("bids", &b.bids), ("asks", &b.asks)] {
                    check_sorted(side, levels.iter().map(|l| l.px_ticks))?;
                    for l in levels {
                        audit(l.px.as_deref(), l.px_ticks, meta.max_price_decimals)?;
                        l.orders
                            .iter()
                            .try_fold(0u64, |acc, o| acc.checked_add(o.sz_lots))
                            .ok_or(RuleError::LevelSizeOverflow {
                                side,
                                px_ticks: l.px_ticks,
                            })?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Record a book that passed [`Rules::check_book`] after the latest block.
    fn commit_book(&mut self, asset: u32) {
        self.books_after_block.insert(asset);
    }
}

/// Streaming dataset writer. Enforces the structural rules as it goes.
///
/// Each record is validated against the rules and serialised into an owned
/// buffer first; the rules' state (next height, books after the latest block)
/// advances only after the whole buffer has reached the sink. A record that is
/// refused, or whose bytes never reached the sink, leaves the writer exactly as
/// it was.
///
/// # Errors
///
/// Every method returns [`WriteError::Rule`] for a record that breaks a
/// structural rule; nothing is written and the call may be retried with a
/// corrected record.
///
/// On an output error the writer distinguishes two cases:
///
/// - **No byte of the record reached the sink** (the first `write` call of
///   the record failed, e.g. `WouldBlock`, or returned `Ok(0)`, reported as
///   `WriteZero`): the error is returned as [`WriteError::Io`], no state
///   changes, and the same record may be retried.
/// - **Some bytes reached the sink**, then a later `write` failed: the sink
///   holds a torn line that cannot be undone. The error is returned once as
///   [`WriteError::Io`]; from then on every call, [`Writer::finish`] included,
///   returns [`WriteError::Poisoned`] with the original error's kind.
///
/// `Interrupted` is retried inside the writer, as [`Write::write_all`] does.
/// This guarantee covers the bytes the sink `W` accepted: a buffering sink
/// such as `BufWriter` reports its inner errors at a later call, so wrap the
/// innermost sink you need the guarantee for. A failed `flush` in
/// [`Writer::finish`] returns [`WriteError::Io`]; the data may be incomplete.
#[derive(Debug)]
pub struct Writer<W: Write> {
    out: W,
    rules: Rules,
    buf: Vec<u8>,
    /// Set by an output error after part of a record reached the sink.
    poisoned: Option<std::io::ErrorKind>,
}

impl<W: Write> Writer<W> {
    /// Start a dataset by writing its header. Any output error is returned and
    /// no writer is made.
    pub fn new(out: W, header: &Header) -> Result<Self, WriteError> {
        let rules = Rules::new(header).map_err(|(a, _)| WriteError::BadAssetMeta(a))?;
        let mut header = header.clone();
        header.extra.remove("kind");
        let mut w = Self {
            out,
            rules,
            buf: Vec::new(),
            poisoned: None,
        };
        encode_tagged(&mut w.buf, "header", &header)?;
        w.emit()?;
        Ok(w)
    }

    /// Append a block. Its height must be the next in the run.
    pub fn write_block(&mut self, block: &Block) -> Result<(), WriteError> {
        self.ready()?;
        self.rules.check_block(block)?;
        encode_tagged(&mut self.buf, "block", block)?;
        self.emit()?;
        self.rules.commit_block(block.height);
        Ok(())
    }

    /// Append a book state after the block just written (at most one per
    /// asset). Its levels must be sorted best-first, its audit decimals must
    /// match their integers, and its L4 level totals must fit in `u64`.
    pub fn write_book(&mut self, book: &BookState) -> Result<(), WriteError> {
        self.ready()?;
        self.rules.check_book(book)?;
        match book {
            BookState::L2(b) => encode_tagged(&mut self.buf, "l2_book", b)?,
            BookState::L4(b) => encode_tagged(&mut self.buf, "l4_book", b)?,
        }
        self.emit()?;
        self.rules.commit_book(book.asset());
        Ok(())
    }

    /// The underlying sink, for inspection. Writing to it directly bypasses
    /// the format rules.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out
    }

    /// Flush and return the underlying writer.
    pub fn finish(mut self) -> Result<W, WriteError> {
        self.ready()?;
        self.out.flush()?;
        Ok(self.out)
    }

    fn ready(&self) -> Result<(), WriteError> {
        match self.poisoned {
            Some(kind) => Err(WriteError::Poisoned(kind)),
            None => Ok(()),
        }
    }

    /// Write the whole of `self.buf` to the sink. Poisons the writer if an
    /// error follows a partial write.
    fn emit(&mut self) -> Result<(), WriteError> {
        let mut done = 0;
        while done < self.buf.len() {
            let err = match self.out.write(&self.buf[done..]) {
                Ok(0) => std::io::Error::from(std::io::ErrorKind::WriteZero),
                Ok(n) => {
                    done += n;
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => e,
            };
            if done > 0 {
                self.poisoned = Some(err.kind());
            }
            return Err(err.into());
        }
        Ok(())
    }
}

/// Serialise `{"kind":<kind>, ...fields of value}` and a newline into `buf`,
/// replacing its contents. `value` must serialise to a JSON object.
fn encode_tagged<T: Serialize>(buf: &mut Vec<u8>, kind: &str, value: &T) -> Result<(), WriteError> {
    buf.clear();
    let body = serde_json::to_string(value)?;
    let rest = body
        .strip_prefix('{')
        .ok_or_else(|| std::io::Error::other("record did not serialise to an object"))?;
    let sep = if rest == "}" { "" } else { "," };
    buf.extend_from_slice(b"{\"kind\":");
    buf.extend_from_slice(serde_json::to_string(kind)?.as_bytes());
    buf.extend_from_slice(sep.as_bytes());
    buf.extend_from_slice(rest.as_bytes());
    buf.push(b'\n');
    Ok(())
}

#[derive(Deserialize)]
struct KindProbe {
    kind: Option<String>,
    format_version: Option<u32>,
}

/// A non-header record line: the fields of `T` plus the `kind` tag, which
/// [`KindProbe`] has already read. `T` denies unknown fields, so the tag is
/// taken out of the map before `T` sees it. (serde's own tagged enums buffer
/// the line, which a [`RawJson`] action cannot be read from.)
struct Tagged<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Tagged<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RecordVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for RecordVisitor<T> {
            type Value = Tagged<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a record object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(SkipKind(map))).map(Tagged)
            }
        }

        deserializer.deserialize_map(RecordVisitor(PhantomData))
    }
}

/// A map without its `kind` entry.
struct SkipKind<A>(A);

impl<'de, A: MapAccess<'de>> MapAccess<'de> for SkipKind<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        while let Some(key) = self.0.next_key::<String>()? {
            if key != "kind" {
                return seed.deserialize(key.into_deserializer()).map(Some);
            }
            self.0.next_value::<IgnoredAny>()?;
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.next_value_seed(seed)
    }
}

enum Record {
    Block(Block),
    Book(BookState),
}

/// Streaming dataset reader. Validates the header on construction and the
/// structural rules as records are read.
#[derive(Debug)]
pub struct Reader<R: BufRead> {
    lines: std::io::Lines<R>,
    line_no: usize,
    header: Header,
    rules: Rules,
}

fn parse<'a, T: Deserialize<'a>>(line: &'a str, line_no: usize) -> Result<T, ReadError> {
    serde_json::from_str(line).map_err(|source| ReadError::Json {
        line: line_no,
        source,
    })
}

impl<R: BufRead> Reader<R> {
    /// Open a dataset: reads and validates the header line.
    pub fn new(input: R) -> Result<Self, ReadError> {
        let mut lines = input.lines();
        let first = match lines.next() {
            Some(line) => line?,
            None => return Err(ReadError::MissingHeader),
        };
        let probe: KindProbe = parse(&first, 1)?;
        if probe.kind.as_deref() != Some("header") {
            return Err(ReadError::MissingHeader);
        }
        // Check the version before the full shape, so an old file says "unsupported version".
        match probe.format_version {
            Some(FORMAT_VERSION) => {}
            Some(v) => return Err(ReadError::UnsupportedVersion(v)),
            None => return Err(ReadError::MissingHeader),
        }
        let mut header: Header = parse(&first, 1)?;
        header.extra.remove("kind");
        let rules = Rules::new(&header)
            .map_err(|(asset, reason)| ReadError::BadAssetMeta { asset, reason })?;
        Ok(Self {
            lines,
            line_no: 1,
            header,
            rules,
        })
    }

    /// The dataset header.
    #[must_use]
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Iterate over blocks, each with the book states recorded after it.
    /// Errors end the iteration.
    pub fn steps(self) -> Steps<R> {
        Steps {
            reader: self,
            pending: None,
            done: false,
        }
    }

    /// Read the next non-header record, validating it. `Ok(None)` at end of file.
    fn next_record(&mut self) -> Result<Option<Record>, ReadError> {
        loop {
            let Some(line) = self.lines.next() else {
                return Ok(None);
            };
            let line = line?;
            self.line_no += 1;
            let line_no = self.line_no;
            if line.trim().is_empty() {
                continue;
            }
            let probe: KindProbe = parse(&line, line_no)?;
            let kind = probe.kind.unwrap_or_default();
            return match kind.as_str() {
                "header" => Err(ReadError::DuplicateHeader { line: line_no }),
                "block" => {
                    let Tagged(block) = parse::<Tagged<Block>>(&line, line_no)?;
                    self.rules.block(&block).map_err(|source| ReadError::Rule {
                        line: line_no,
                        source,
                    })?;
                    Ok(Some(Record::Block(block)))
                }
                "l2_book" => {
                    let Tagged(book) = parse::<Tagged<L2Book>>(&line, line_no)?;
                    let book = BookState::L2(book);
                    self.check_book(&book, line_no)?;
                    Ok(Some(Record::Book(book)))
                }
                "l4_book" => {
                    let Tagged(book) = parse::<Tagged<L4Book>>(&line, line_no)?;
                    let book = BookState::L4(book);
                    self.check_book(&book, line_no)?;
                    Ok(Some(Record::Book(book)))
                }
                _ => Err(ReadError::UnknownKind {
                    line: line_no,
                    kind,
                }),
            };
        }
    }

    fn check_book(&mut self, book: &BookState, line: usize) -> Result<(), ReadError> {
        self.rules
            .book(book)
            .map_err(|source| ReadError::Rule { line, source })
    }
}

/// Bids strictly descending, asks strictly ascending.
fn check_sorted(side: &'static str, mut pxs: impl Iterator<Item = u64>) -> Result<(), RuleError> {
    let Some(mut prev) = pxs.next() else {
        return Ok(());
    };
    for px in pxs {
        let ok = if side == "bids" { px < prev } else { px > prev };
        if !ok {
            return Err(RuleError::UnsortedLevels { side, px_ticks: px });
        }
        prev = px;
    }
    Ok(())
}

fn audit(text: Option<&str>, units: u64, decimals: u32) -> Result<(), RuleError> {
    let Some(text) = text else { return Ok(()) };
    if decimal::parse_units(text, decimals) == Ok(units) {
        Ok(())
    } else {
        Err(RuleError::DecimalMismatch {
            text: text.to_owned(),
            units,
        })
    }
}

/// Iterator over [`Step`]s; see [`Reader::steps`].
#[derive(Debug)]
pub struct Steps<R: BufRead> {
    reader: Reader<R>,
    pending: Option<Step>,
    done: bool,
}

impl<R: BufRead> Steps<R> {
    fn advance(&mut self) -> Result<Option<Step>, ReadError> {
        loop {
            match self.reader.next_record()? {
                None => return Ok(self.pending.take()),
                Some(Record::Block(block)) => {
                    let next = Step {
                        block,
                        books: Vec::new(),
                    };
                    if let Some(prev) = self.pending.replace(next) {
                        return Ok(Some(prev));
                    }
                }
                Some(Record::Book(book)) => {
                    // The shared rules admitted it after the latest block,
                    // which is the pending step.
                    let Some(step) = self.pending.as_mut() else {
                        unreachable!("rules admitted a book before any block");
                    };
                    step.books.push(book);
                }
            }
        }
    }
}

impl<R: BufRead> Iterator for Steps<R> {
    type Item = Result<Step, ReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.advance() {
            Ok(Some(step)) => Some(Ok(step)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}
