//! The `hl-exec` engine's book as a [`Candidate`], so `--candidate hl-exec`
//! holds our own book to the recorded books.
//!
//! Only the per-order effects (`ops`) go through here: they are applied to
//! `hl_exec::book::Book`, the book the engine matches against. The engine's
//! own action path (raw signed actions, `Unsupported` features) is not driven
//! by this adapter: a dataset's `txs` stay "not replayed", as with `ref`.

use std::collections::HashMap;
use std::fmt;

use hl_book_ref::{BookOp, BookSnapshot, Level, Lots, Oid, Px, Side};
use hl_exec::book::{Book, BookError, NewOrder};
use hl_exec::{Oid as ExOid, Px as ExPx, Side as ExSide, Sz, User};

use crate::Candidate;

/// Why an op was refused.
#[derive(Debug)]
pub enum ExecError {
    /// The engine's book refused it.
    Book(BookError),
    /// An insert named an oid that already rests.
    DuplicateOid(Oid),
    /// The op named an oid that does not rest.
    UnknownOid(Oid),
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Book(e) => write!(f, "hl-exec book refused it: {e:?}"),
            Self::DuplicateOid(o) => write!(f, "oid {} already rests", o.0),
            Self::UnknownOid(o) => write!(f, "oid {} does not rest", o.0),
        }
    }
}

/// One asset's `hl-exec` book plus the oid to slot map the per-order ops need.
pub struct ExecCandidate {
    book: Book,
    slots: HashMap<Oid, u32>,
}

impl ExecCandidate {
    /// An empty book for `asset`.
    #[must_use]
    pub fn new(asset: u32) -> Self {
        Self {
            book: Book::with_capacity(asset, 1024, 64),
            slots: HashMap::new(),
        }
    }

    fn slot(&self, oid: Oid) -> Result<u32, ExecError> {
        self.slots
            .get(&oid)
            .copied()
            .ok_or(ExecError::UnknownOid(oid))
    }

    fn rest(&mut self, o: hl_book_ref::Order, before: Option<Oid>) -> Result<(), ExecError> {
        if self.slots.contains_key(&o.oid) {
            return Err(ExecError::DuplicateOid(o.oid));
        }
        let before = before.map(|b| self.slot(b)).transpose()?;
        let slot = self
            .book
            .rest(
                NewOrder {
                    oid: ExOid(o.oid.0),
                    user: User([0; 20]),
                    cloid: None,
                    side: ex_side(o.side),
                    px: ExPx(o.px.0),
                    sz: Sz(o.sz.0),
                    t_ms: 0,
                    prio: 0,
                },
                before,
            )
            .map_err(ExecError::Book)?;
        self.slots.insert(o.oid, slot);
        Ok(())
    }
}

fn ex_side(s: Side) -> ExSide {
    match s {
        Side::Bid => ExSide::Bid,
        Side::Ask => ExSide::Ask,
    }
}

impl Candidate for ExecCandidate {
    type Error = ExecError;

    fn apply(&mut self, op: &BookOp) -> Result<(), ExecError> {
        // Nothing rolls back here: drop the undo record of the op before.
        self.book.begin();
        match *op {
            BookOp::Insert(o) => self.rest(o, None),
            BookOp::InsertBefore { before, order } => self.rest(order, Some(before)),
            BookOp::Cancel { oid } => {
                let slot = self.slot(oid)?;
                self.book.remove(slot).map_err(ExecError::Book)?;
                self.slots.remove(&oid);
                Ok(())
            }
            BookOp::Resize { oid, sz } => {
                let slot = self.slot(oid)?;
                self.book
                    .resize(slot, Sz(sz.0))
                    .map(|_| ())
                    .map_err(ExecError::Book)
            }
        }
    }

    fn snapshot(&self) -> BookSnapshot {
        let side = |s: Side| -> Vec<Level> {
            let es = ex_side(s);
            self.book
                .levels(es)
                .map(|px| Level {
                    px: Px(px.0),
                    orders: self
                        .book
                        .queue(es, px)
                        .map(|n| (Oid(n.oid.0), Lots(n.sz.0)))
                        .collect(),
                })
                .collect()
        };
        BookSnapshot {
            bids: side(Side::Bid),
            asks: side(Side::Ask),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use hl_book_ref::Order;

    /// Nothing here undoes an op, so the book may hold the undo record of the
    /// last op at most, however long the dataset.
    #[test]
    fn the_undo_journal_does_not_grow_with_the_dataset() {
        let mut c = ExecCandidate::new(0);
        for i in 0..100 {
            let order = Order {
                oid: Oid(i),
                side: Side::Bid,
                px: Px(100 + i),
                sz: Lots(5),
            };
            c.apply(&BookOp::Insert(order)).unwrap();
            let (oid, sz) = (Oid(i), Lots(3));
            c.apply(&BookOp::Resize { oid, sz }).unwrap();
        }
        for i in 0..50 {
            c.apply(&BookOp::Cancel { oid: Oid(i) }).unwrap();
        }
        // A rollback undoes all that is journaled: the last cancel only.
        assert_eq!(c.book.levels(ExSide::Bid).count(), 50);
        c.book.rollback(|_| ());
        assert_eq!(c.book.levels(ExSide::Bid).count(), 51);
    }
}
