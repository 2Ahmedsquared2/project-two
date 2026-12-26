//! Reduce-only orders: whose positions are known, and each account's resting
//! reduce-only orders, oldest first.
//!
//! The rules come from our node's blocks 1232430001..=1232440000:
//!
//! - An order larger than the position is cut to it.
//! - With no position to reduce, an order that would rest or match is refused.
//!   One that would not get that far has its own refusal first.
//! - An order for the whole position has no minimum value; one for less has.
//! - Resting reduce-only orders never add up to more than the position. When
//!   they would, the oldest go first: the last one to give way is written
//!   first, as an update, then the removals, oldest first.

use crate::account::UserId;
use crate::types::{Oid, Side};
use std::collections::{BTreeSet, HashSet};

/// `(owner, book, is a bid, oid)`: one side's orders of an account are a range.
type Key = (UserId, u32, bool, Oid);

/// Which orders are reduce-only, and for whom that can be decided.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReduceOnly {
    /// Accounts whose positions are all known. Not block state.
    known: HashSet<UserId>,
    orders: BTreeSet<Key>,
    /// The block's changes: the key, and whether it was added.
    journal: Vec<(Key, bool)>,
}

impl ReduceOnly {
    pub(crate) fn know(&mut self, user: UserId) {
        self.known.insert(user);
    }

    pub(crate) fn forget(&mut self, user: UserId) {
        self.known.remove(&user);
    }

    pub(crate) fn forget_all(&mut self) {
        self.known.clear();
    }

    pub(crate) fn knows(&self, user: UserId) -> bool {
        self.known.contains(&user)
    }

    /// No account's positions are known: nothing to keep up to date.
    pub(crate) fn idle(&self) -> bool {
        self.known.is_empty()
    }

    pub(crate) fn begin(&mut self) {
        self.journal.clear();
    }

    pub(crate) fn undo(&mut self) {
        while let Some((k, added)) = self.journal.pop() {
            if added {
                self.orders.remove(&k);
            } else {
                self.orders.insert(k);
            }
        }
    }

    pub(crate) fn add(&mut self, user: UserId, book: u32, side: Side, oid: Oid) {
        let k = (user, book, side == Side::Bid, oid);
        if self.orders.insert(k) {
            self.journal.push((k, true));
        }
    }

    pub(crate) fn remove(&mut self, user: UserId, book: u32, side: Side, oid: Oid) {
        let k = (user, book, side == Side::Bid, oid);
        if self.orders.remove(&k) {
            self.journal.push((k, false));
        }
    }

    pub(crate) fn contains(&self, user: UserId, book: u32, side: Side, oid: Oid) -> bool {
        self.orders.contains(&(user, book, side == Side::Bid, oid))
    }

    /// One side's orders of an account, oldest first.
    pub(crate) fn of(
        &self,
        user: UserId,
        book: u32,
        side: Side,
    ) -> impl DoubleEndedIterator<Item = Oid> + '_ {
        let bid = side == Side::Bid;
        self.orders
            .range((user, book, bid, Oid(0))..=(user, book, bid, Oid(u64::MAX)))
            .map(|k| k.3)
    }

    pub(crate) fn len(&self) -> usize {
        self.orders.len()
    }
}
