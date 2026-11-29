//! L2 books built from raw book diffs alone.
//!
//! Each book starts empty and holds the orders whose `new` (or first
//! `update`) this reader saw. An order that was already resting when the
//! reader started is unknown until it is updated; its removal is then a
//! counted no-op. So the book is always a subset of the real one (never
//! liquidity that is not there) and converges on it as old orders leave.
//! Until then the best bid/offer can sit behind the real one: seed from an
//! `l4Snapshots` file is the fix and is not built yet.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use crate::decimal::parse_e8;
use crate::parse::{DiffEvent, RawDiff, Side};

/// One price level: price and total resting size, both in units of `10^-8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    /// Price.
    pub px: u64,
    /// Total size of the known orders at this price.
    pub sz: u128,
}

/// Best bid and best offer of one coin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bbo {
    /// Highest bid, if any.
    pub bid: Option<Level>,
    /// Lowest ask, if any.
    pub ask: Option<Level>,
}

/// Both sides of one coin's book, aggregated by price.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Book {
    bids: BTreeMap<u64, u128>,
    asks: BTreeMap<u64, u128>,
}

impl Book {
    fn side_mut(&mut self, side: Side) -> &mut BTreeMap<u64, u128> {
        match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        }
    }

    fn add(&mut self, side: Side, px: u64, sz: u64) {
        if sz > 0 {
            *self.side_mut(side).entry(px).or_insert(0) += u128::from(sz);
        }
    }

    /// Takes `sz` off a level; false when the level holds less than that.
    fn sub(&mut self, side: Side, px: u64, sz: u64) -> bool {
        if sz == 0 {
            return true;
        }
        let levels = self.side_mut(side);
        let Some(level) = levels.get_mut(&px) else {
            return false;
        };
        let sz = u128::from(sz);
        let enough = *level >= sz;
        *level = level.saturating_sub(sz);
        if *level == 0 {
            levels.remove(&px);
        }
        enough
    }

    /// Best bid and offer now.
    #[must_use]
    pub fn bbo(&self) -> Bbo {
        let level = |(&px, &sz): (&u64, &u128)| Level { px, sz };
        Bbo {
            bid: self.bids.iter().next_back().map(level),
            ask: self.asks.iter().next().map(level),
        }
    }

    /// The levels of one side, best first.
    pub fn levels(&self, side: Side) -> impl Iterator<Item = Level> + '_ {
        let level = |(&px, &sz): (&u64, &u128)| Level { px, sz };
        let (bids, asks) = match side {
            Side::Bid => (Some(self.bids.iter().rev().map(level)), None),
            Side::Ask => (None, Some(self.asks.iter().map(level))),
        };
        bids.into_iter().flatten().chain(asks.into_iter().flatten())
    }
}

/// Counters of what the books saw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BookStats {
    /// Events applied to a book.
    pub applied: u64,
    /// Events for a coin outside the filter.
    pub filtered: u64,
    /// Events with a price or size that is not a plain decimal, or a `new`
    /// (or first-seen `update`) without a side.
    pub bad_events: u64,
    /// Removals of an order this reader never saw placed (resting before
    /// the start): nothing to take off.
    pub unknown_removes: u64,
    /// Updates of an order this reader never saw placed: learned from the
    /// update's new size.
    pub learned_updates: u64,
    /// A `new` for an order id already held: the old one is replaced.
    pub duplicate_news: u64,
    /// A level held less than an order's recorded size (a book fault).
    pub underflows: u64,
}

#[derive(Debug, Clone, Copy)]
struct Resting {
    coin: u32,
    side: Side,
    px: u64,
    sz: u64,
}

/// Hash for order ids: one multiply. Order ids are dense integers, so a
/// keyed hash buys nothing here.
#[derive(Debug, Default, Clone, Copy)]
pub struct OidHasher(u64);

impl Hasher for OidHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn write_u64(&mut self, v: u64) {
        let x = v.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = x ^ (x >> 32);
    }
}

/// The books of every followed coin, and the index of known orders.
#[derive(Debug, Default)]
pub struct Books {
    /// Coin name to index; with a filter, only the filter's coins.
    ids: HashMap<String, u32>,
    filtered: bool,
    names: Vec<String>,
    per_coin: Vec<Book>,
    last: Vec<Bbo>,
    orders: HashMap<u64, Resting, BuildHasherDefault<OidHasher>>,
    touched: Vec<u32>,
    stats: BookStats,
}

fn index(id: u32) -> usize {
    usize::try_from(id).unwrap_or(usize::MAX)
}

impl Books {
    /// Books for every coin that appears.
    #[must_use]
    pub fn all_coins() -> Self {
        Self::default()
    }

    /// Books for `coins` only; events for any other coin are skipped after
    /// one name lookup.
    #[must_use]
    pub fn only<I: IntoIterator<Item = S>, S: Into<String>>(coins: I) -> Self {
        let mut books = Self {
            filtered: true,
            ..Self::default()
        };
        for coin in coins {
            books.intern(coin.into());
        }
        books
    }

    fn intern(&mut self, coin: String) -> u32 {
        if let Some(&id) = self.ids.get(&coin) {
            return id;
        }
        let id = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        self.names.push(coin.clone());
        self.per_coin.push(Book::default());
        self.last.push(Bbo::default());
        self.ids.insert(coin, id);
        id
    }

    fn coin_id(&mut self, coin: &str) -> Option<u32> {
        match self.ids.get(coin) {
            Some(&id) => Some(id),
            None if self.filtered => None,
            None => Some(self.intern(coin.to_owned())),
        }
    }

    /// Applies one raw book diff.
    pub fn apply(&mut self, ev: &DiffEvent<'_>) {
        let Some(coin) = self.coin_id(&ev.coin) else {
            self.stats.filtered += 1;
            return;
        };
        let known = self.orders.get(&ev.oid).copied();
        match ev.raw_book_diff {
            RawDiff::Remove => {
                let Some(old) = known else {
                    self.stats.unknown_removes += 1;
                    return;
                };
                self.orders.remove(&ev.oid);
                self.take(old);
            }
            RawDiff::New { sz } => {
                let (Some(side), Some(px), Some(sz)) = (ev.side, parse_e8(ev.px), parse_e8(sz))
                else {
                    self.stats.bad_events += 1;
                    return;
                };
                if let Some(old) = known {
                    self.stats.duplicate_news += 1;
                    self.take(old);
                }
                self.put(ev.oid, Resting { coin, side, px, sz });
            }
            RawDiff::Update { new_sz, .. } => {
                let Some(new_sz) = parse_e8(new_sz) else {
                    self.stats.bad_events += 1;
                    return;
                };
                let order = if let Some(old) = known {
                    self.take(old);
                    Resting { sz: new_sz, ..old }
                } else {
                    let (Some(side), Some(px)) = (ev.side, parse_e8(ev.px)) else {
                        self.stats.bad_events += 1;
                        return;
                    };
                    self.stats.learned_updates += 1;
                    Resting {
                        coin,
                        side,
                        px,
                        sz: new_sz,
                    }
                };
                self.put(ev.oid, order);
            }
        }
        self.stats.applied += 1;
        if !self.touched.contains(&coin) {
            self.touched.push(coin);
        }
    }

    fn take(&mut self, old: Resting) {
        let ok = self
            .per_coin
            .get_mut(index(old.coin))
            .is_some_and(|b| b.sub(old.side, old.px, old.sz));
        if !ok {
            self.stats.underflows += 1;
        }
        if !self.touched.contains(&old.coin) {
            self.touched.push(old.coin);
        }
    }

    fn put(&mut self, oid: u64, order: Resting) {
        if order.sz == 0 {
            self.orders.remove(&oid);
            return;
        }
        if let Some(book) = self.per_coin.get_mut(index(order.coin)) {
            book.add(order.side, order.px, order.sz);
        }
        self.orders.insert(oid, order);
    }

    /// Calls `on_change` for every coin whose best bid/offer differs from
    /// the one last reported, among the coins touched since the last call.
    /// Call it once per line: a strategy then sees one update per coin per
    /// line, after all of the line's events.
    pub fn flush_bbo<F: FnMut(&str, &Bbo)>(&mut self, mut on_change: F) {
        for &coin in &self.touched {
            let at = index(coin);
            let (Some(book), Some(last), Some(name)) = (
                self.per_coin.get(at),
                self.last.get_mut(at),
                self.names.get(at),
            ) else {
                continue;
            };
            let now = book.bbo();
            if now != *last {
                *last = now;
                on_change(name, &now);
            }
        }
        self.touched.clear();
    }

    /// Whether events for `coin` are kept: any coin without a filter, the
    /// filter's coins with one.
    #[must_use]
    pub fn follows(&self, coin: &str) -> bool {
        !self.filtered || self.ids.contains_key(coin)
    }

    /// One coin's book, if the coin is followed and has appeared.
    #[must_use]
    pub fn book(&self, coin: &str) -> Option<&Book> {
        self.ids
            .get(coin)
            .and_then(|&id| self.per_coin.get(index(id)))
    }

    /// Orders held in the index now.
    #[must_use]
    pub fn known_orders(&self) -> usize {
        self.orders.len()
    }

    /// Counters so far.
    #[must_use]
    pub fn stats(&self) -> BookStats {
        self.stats
    }
}
