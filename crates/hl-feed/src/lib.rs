//! Fast market-data reader over a non-validator `hl-node`'s output files.
//!
//! The node, started with `--write-raw-book-diffs --write-fills
//! --stream-with-block-info --disable-output-file-buffering`, appends one
//! JSON line per batch of events to hourly files. This crate turns those
//! lines into what a strategy reads, in the reader's own process:
//!
//! - **Book:** [`Books`] applies each raw book diff to an L2 book per coin
//!   and reports the best bid/offer when it changes ([`FeedSink::bbo`]).
//! - **Trades:** each `node_fills` line gives one [`Trade`] per trade id,
//!   taken from the fill of the side that crossed ([`FeedSink::trade`]).
//!
//! It reads only. It does not execute blocks, sign, or send anything.
//!
//! The pieces: [`Follower`] follows the newest hourly file and stamps each
//! read; [`parse_line`] decodes a line without building a list of events;
//! [`Engine`] ties them to a [`FeedSink`]. A strategy in the same process
//! implements [`FeedSink`] and is called on the reader's thread, so there is
//! no socket, queue or serialisation between the node's file and the
//! strategy. The `hl-feed` binary is the same engine with a sink that writes
//! JSON lines to stdout.
//!
//! What is not verified: the line shape of `node_fills` written with
//! `--stream-with-block-info` on our own node. The fill parser is tested
//! against Hyperliquid's public `node_fills_by_block` file, which has the
//! same `{local_time, block_time, block_number, events: [[user, fill]]}`
//! shape.

mod book;
mod decimal;
mod follow;
mod parse;

pub use book::{Bbo, Book, BookStats, Books, Level, OidHasher};
pub use decimal::{parse_e8, write_e8, SCALE};
pub use follow::Follower;
pub use parse::{
    naive_utc_ns, parse_line, DiffEvent, Fill, FillEvent, Header, ParseError, RawDiff, Side,
};

/// One trade, from the fill of the side that crossed the spread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trade<'a> {
    /// Coin name.
    pub coin: &'a str,
    /// The taker's side: `Bid` is a buy that lifted an ask.
    pub side: Side,
    /// Price in units of `10^-8`.
    pub px: u64,
    /// Size in units of `10^-8`.
    pub sz: u64,
    /// Block time in Unix milliseconds.
    pub time_ms: u64,
    /// Trade id.
    pub tid: u64,
}

/// Where a line's events came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineInfo {
    /// Block height, when the line has hl-node's exact header.
    pub block_number: Option<u64>,
    /// The reader's clock right after the `read` that completed the line.
    pub recv_ns: u64,
}

/// Receives market data on the reader's thread.
pub trait FeedSink {
    /// A coin's best bid/offer changed. Called once per coin per line,
    /// after all of the line's events were applied.
    fn bbo(&mut self, coin: &str, bbo: &Bbo, line: LineInfo);
    /// A trade printed.
    fn trade(&mut self, trade: &Trade<'_>, line: LineInfo);
}

/// Counters of what the engine saw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineStats {
    /// Book diff lines parsed.
    pub diff_lines: u64,
    /// Fill lines parsed.
    pub fill_lines: u64,
    /// Lines refused by the parser. Events before the fault were applied.
    pub bad_lines: u64,
    /// Book diff events seen.
    pub diff_events: u64,
    /// Fills seen (two per trade).
    pub fills: u64,
    /// Trades reported.
    pub trades: u64,
    /// Fills of a followed coin whose price or size is not a plain decimal.
    pub bad_fills: u64,
    /// Best bid/offer changes reported.
    pub bbo_updates: u64,
}

/// Books plus trade extraction over stamped lines.
#[derive(Debug)]
pub struct Engine {
    books: Books,
    stats: EngineStats,
}

impl Engine {
    /// An engine over `books` (which carries the coin filter).
    #[must_use]
    pub fn new(books: Books) -> Self {
        Self {
            books,
            stats: EngineStats::default(),
        }
    }

    /// Applies one complete `node_raw_book_diffs` line and reports each
    /// best bid/offer it changed. The line must be whole: its newline seen.
    pub fn on_diff_line<'a, S: FeedSink + ?Sized>(
        &mut self,
        line: &'a [u8],
        recv_ns: u64,
        sink: &mut S,
    ) -> Result<Header<'a>, ParseError> {
        let books = &mut self.books;
        let mut events = 0u64;
        let parsed = parse_line(line, |ev: DiffEvent<'_>| {
            events += 1;
            books.apply(&ev);
        });
        self.stats.diff_events += events;
        let info = LineInfo {
            block_number: parsed.as_ref().ok().map(|h| h.block_number),
            recv_ns,
        };
        let mut updates = 0u64;
        books.flush_bbo(|coin, bbo| {
            updates += 1;
            sink.bbo(coin, bbo, info);
        });
        self.stats.bbo_updates += updates;
        match parsed {
            Ok(_) => self.stats.diff_lines += 1,
            Err(_) => self.stats.bad_lines += 1,
        }
        parsed
    }

    /// Reports the trades of one complete `node_fills` line.
    ///
    /// Trades are held until the whole line has parsed, so that a torn line
    /// (one that still ends in `}`) cannot lend its trades a block number:
    /// they are reported, like a torn diff line's events, without one.
    pub fn on_fill_line<'a, S: FeedSink + ?Sized>(
        &mut self,
        line: &'a [u8],
        recv_ns: u64,
        sink: &mut S,
    ) -> Result<Header<'a>, ParseError> {
        let (books, stats) = (&self.books, &mut self.stats);
        let mut trades = Vec::new();
        let parsed = parse_line(line, |FillEvent(_user, fill): FillEvent<'a>| {
            stats.fills += 1;
            if !fill.crossed || !books.follows(&fill.coin) {
                return;
            }
            let (Some(px), Some(sz)) = (parse_e8(fill.px), parse_e8(fill.sz)) else {
                stats.bad_fills += 1;
                return;
            };
            stats.trades += 1;
            trades.push((fill.coin, fill.side, px, sz, fill.time, fill.tid));
        });
        let info = LineInfo {
            block_number: parsed.as_ref().ok().map(|h| h.block_number),
            recv_ns,
        };
        for (coin, side, px, sz, time_ms, tid) in &trades {
            let trade = Trade {
                coin,
                side: *side,
                px: *px,
                sz: *sz,
                time_ms: *time_ms,
                tid: *tid,
            };
            sink.trade(&trade, info);
        }
        match parsed {
            Ok(_) => self.stats.fill_lines += 1,
            Err(_) => self.stats.bad_lines += 1,
        }
        parsed
    }

    /// The books.
    #[must_use]
    pub fn books(&self) -> &Books {
        &self.books
    }

    /// Counters so far.
    #[must_use]
    pub fn stats(&self) -> EngineStats {
        self.stats
    }
}
