//! Trigger orders that wait: accepted, with an oid, and in no book.
//!
//! What they do before they fire is all that is modelled: they can be
//! cancelled and modified. In blocks 1232430001..=1232440000 the orders in this
//! list, with those of the state before them, explain 2,139 of the 2,184
//! successful or refused cancels that name one; the other 45 had fired or were
//! dropped by native, which the driver learns from native's block.

use std::collections::HashMap;

use crate::engine::Fx;
use crate::types::{Cloid, Oid, OrderRef, User};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub user: User,
    pub book: u32,
    pub cloid: Option<Cloid>,
    pub reduce_only: bool,
}

type CloidKey = (u32, User, Cloid);

#[derive(Clone, Debug, Default)]
pub(crate) struct WaitingOrders {
    by_oid: HashMap<Oid, Waiting, Fx>,
    /// To the newest order with that cloid, as for resting orders.
    by_cloid: HashMap<CloidKey, Oid, Fx>,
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
            match old {
                Some(w) => self.by_oid.insert(oid, w),
                None => self.by_oid.remove(&oid),
            };
        }
        while let Some((key, old)) = self.cloid_journal.pop() {
            match old {
                Some(oid) => self.by_cloid.insert(key, oid),
                None => self.by_cloid.remove(&key),
            };
        }
    }

    pub(crate) fn add(&mut self, oid: Oid, w: Waiting) {
        self.oid_journal.push((oid, self.by_oid.insert(oid, w)));
        if let Some(c) = w.cloid {
            let key = (w.book, w.user, c);
            self.cloid_journal
                .push((key, self.by_cloid.insert(key, oid)));
        }
    }

    pub(crate) fn remove(&mut self, oid: Oid) {
        let Some(w) = self.by_oid.remove(&oid) else {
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
