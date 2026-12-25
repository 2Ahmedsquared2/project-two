//! Trigger orders that wait: accepted, with an oid, and in no book.
//!
//! They can be cancelled and modified, and those with a [`Fire`] fire at new
//! prices ([`crate::Engine::set_fire`]). In blocks 1232430001..=1232440000 the orders in this
//! list, with those of the state before them, explain 2,139 of the 2,184
//! successful or refused cancels that name one; the other 45 had fired or were
//! dropped by native, which the driver learns from native's block. Those that
//! close a position go with it.

use std::collections::{BTreeSet, HashMap};

use crate::engine::Fx;
use crate::types::{Cloid, Fire, Oid, OrderRef, Px, Side, User};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub user: User,
    pub book: u32,
    pub cloid: Option<Cloid>,
    pub reduce_only: bool,
    /// `None`: when it fires is not known, and it never does.
    pub fire: Option<Fire>,
}

type CloidKey = (u32, User, Cloid);

#[derive(Clone, Debug, Default)]
pub(crate) struct WaitingOrders {
    by_oid: HashMap<Oid, Waiting, Fx>,
    /// To the newest order with that cloid, as for resting orders.
    by_cloid: HashMap<CloidKey, Oid, Fx>,
    /// Those with a [`Fire`]: book, whether it fires upwards, trigger price.
    by_price: BTreeSet<(u32, bool, Px, Oid)>,
    /// Those with a reduce-only [`Fire`]: book, owner, whether it buys.
    by_owner: BTreeSet<(u32, User, bool, Oid)>,
    /// This block's changes, with what they replaced.
    oid_journal: Vec<(Oid, Option<Waiting>)>,
    cloid_journal: Vec<(CloidKey, Option<Oid>)>,
}

impl WaitingOrders {
    pub(crate) fn begin(&mut self) {
        self.oid_journal.clear();
        self.cloid_journal.clear();
    }

    /// Back to the start of the block.
    pub(crate) fn undo(&mut self) {
        while let Some((oid, old)) = self.oid_journal.pop() {
            self.put(oid, old);
        }
        while let Some((key, old)) = self.cloid_journal.pop() {
            match old {
                Some(oid) => self.by_cloid.insert(key, oid),
                None => self.by_cloid.remove(&key),
            };
        }
    }

    /// Sets what `oid` is, in the two indexes too; what it was.
    fn put(&mut self, oid: Oid, new: Option<Waiting>) -> Option<Waiting> {
        let old = match new {
            Some(w) => self.by_oid.insert(oid, w),
            None => self.by_oid.remove(&oid),
        };
        let key = |w: Waiting| w.fire.map(|f| (w.book, f.up, f.px, oid));
        if let Some(k) = old.and_then(key) {
            self.by_price.remove(&k);
        }
        if let Some(k) = new.and_then(key) {
            self.by_price.insert(k);
        }
        let closing = |w: Waiting| {
            let f = w.fire.filter(|f| f.reduce_only)?;
            Some((w.book, w.user, f.side == Side::Bid, oid))
        };
        if let Some(k) = old.and_then(closing) {
            self.by_owner.remove(&k);
        }
        if let Some(k) = new.and_then(closing) {
            self.by_owner.insert(k);
        }
        old
    }

    /// `false`: no such order.
    pub(crate) fn set_fire(&mut self, oid: Oid, fire: Fire) -> bool {
        let Some(&w) = self.by_oid.get(&oid) else {
            return false;
        };
        let fire = Some(fire);
        let old = self.put(oid, Some(Waiting { fire, ..w }));
        self.oid_journal.push((oid, old));
        true
    }

    /// The orders on `book` whose price a mark of `mark` reaches.
    pub(crate) fn reached(&self, book: u32, mark: Px) -> impl Iterator<Item = Oid> + '_ {
        let (low, high) = (Oid(0), Oid(u64::MAX));
        let up = (book, true, Px(0), low)..=(book, true, mark, high);
        let down = (book, false, mark, low)..=(book, false, Px(u64::MAX), high);
        let both = self.by_price.range(up).chain(self.by_price.range(down));
        both.map(|k| k.3)
    }

    /// The reduce-only orders of `user` on `book` that trade on `side`.
    pub(crate) fn closing(
        &self,
        book: u32,
        user: User,
        side: Side,
    ) -> impl Iterator<Item = Oid> + '_ {
        let buys = side == Side::Bid;
        let all = (book, user, buys, Oid(0))..=(book, user, buys, Oid(u64::MAX));
        self.by_owner.range(all).map(|k| k.3)
    }

    pub(crate) fn get(&self, oid: Oid) -> Option<Waiting> {
        self.by_oid.get(&oid).copied()
    }

    pub(crate) fn add(&mut self, oid: Oid, w: Waiting) {
        let old = self.put(oid, Some(w));
        self.oid_journal.push((oid, old));
        if let Some(c) = w.cloid {
            let key = (w.book, w.user, c);
            self.cloid_journal
                .push((key, self.by_cloid.insert(key, oid)));
        }
    }

    pub(crate) fn remove(&mut self, oid: Oid) {
        let Some(w) = self.put(oid, None) else {
            return;
        };
        self.oid_journal.push((oid, Some(w)));
        if let Some(c) = w.cloid {
            let key = (w.book, w.user, c);
            if self.by_cloid.get(&key) == Some(&oid) {
                self.by_cloid.remove(&key);
                self.cloid_journal.push((key, Some(oid)));
            }
        }
    }

    /// The order of `user` that `target` names in `book`; `None` there means
    /// any book, and then a cloid finds nothing.
    pub(crate) fn find(
        &self,
        user: User,
        book: Option<u32>,
        target: OrderRef,
    ) -> Option<(Oid, Waiting)> {
        let oid = match target {
            OrderRef::Oid(o) => o,
            OrderRef::Cloid(c) => *self.by_cloid.get(&(book?, user, c))?,
        };
        let w = *self.by_oid.get(&oid)?;
        (w.user == user && book.is_none_or(|b| b == w.book)).then_some((oid, w))
    }

    pub(crate) fn len(&self) -> usize {
        self.by_oid.len()
    }
}
