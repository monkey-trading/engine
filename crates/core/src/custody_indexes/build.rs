//! `V115`'s activation building the committed custody indexes from the state, one item a unit of its command's early
//! phase: each receipt once for the live receipts, pending ones and terminal holds, then each again for the ids the
//! reversed ones leave missing, then each legacy credit, then each queued withdrawal. The engine keeps the last item
//! taken, which the custody state leaf commits, and finds the next from it with a lookup in that item's collection, so
//! no unit reads more of the state than the item it takes and its neighbour. Built over every receipt, the coverage is
//! the derived one a rebuild gives (`Engine::build_hot_indexes` runs the same walks at once).

use std::ops::Bound::{self, Excluded, Unbounded};

use serde::{Deserialize, Serialize};

use crate::custody_indexes::{BuildCursor, CustodyIndexes, ReceiptCoverage};
use crate::deposits::legacy_chain_reference;
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;

/// The build's walks, in the order they run.
const WALKS: [Walk; 4] = [Walk::Live, Walk::Reversed, Walk::Legacy, Walk::Ticket];

/// An item the build takes: a receipt in the first or second walk, a legacy credit or a queued withdrawal, by key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "walk", content = "key", rename_all = "snake_case")]
pub(crate) enum BuildItem {
    Live(String),
    Reversed(String),
    Legacy(String),
    Ticket(u64),
}

/// A walk of the build.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Walk {
    Live,
    Reversed,
    Legacy,
    Ticket,
}

impl BuildItem {
    /// The walk the item is of.
    fn walk(&self) -> Walk {
        match self {
            BuildItem::Live(_) => Walk::Live,
            BuildItem::Reversed(_) => Walk::Reversed,
            BuildItem::Legacy(_) => Walk::Legacy,
            BuildItem::Ticket(_) => Walk::Ticket,
        }
    }
}

impl Engine {
    /// At `V115`'s activation from `from`, starts the committed custody indexes at the finalised base, with the
    /// withdrawal queue's head, and builds them from the state, one item a unit of the command's early phase. An
    /// activation from before `V23` runs in its command's dispatch, which has no such units, so it builds them at once.
    pub(crate) fn start_custody_indexes(&mut self, from: ProtocolVersion) {
        let base = self.custody_checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count);
        let queued = u64::try_from(self.withdrawal_queue.len()).expect("queue length fits its u64 ticket space");
        let head = self.withdrawal_next_ticket - queued;
        let build = self.next_build_item(None).map(|_| BuildCursor { last: None });
        self.custody_indexes = Some(CustodyIndexes {
            coverage: ReceiptCoverage::from_base(base),
            withdrawal_head: head,
            ..CustodyIndexes::default()
        });
        // The roots between the build's units commit the empty coverage's terms; its last unit refreshes them.
        self.refresh_exit_frontier();
        self.custody_indexes.as_mut().expect("set above").build = build;
        while from < ProtocolVersion::V23 && self.custody_build_next().is_some() {}
    }

    /// Whether `V115`'s activation build is under way.
    pub(crate) fn custody_build_pending(&self) -> bool {
        self.custody_indexes.as_ref().is_some_and(|custody| custody.build.is_some())
    }

    /// Takes the build's next item, returning whether another is left; `None` with no build under way. The build's
    /// last unit refreshes the exit terms' frontier from the whole coverage.
    pub(crate) fn custody_build_next(&mut self) -> Option<bool> {
        let last = self.custody_indexes.as_ref()?.build.clone()?.last;
        let Some(item) = self.next_build_item(last.as_ref()) else {
            self.custody_indexes.as_mut().expect("checked above").build = None;
            self.refresh_exit_frontier();
            return Some(false);
        };
        self.take_build_item(&item);
        let more = self.next_build_item(Some(&item)).is_some();
        self.custody_indexes.as_mut().expect("checked above").build = more.then_some(BuildCursor { last: Some(item) });
        if !more {
            self.refresh_exit_frontier();
        }
        Some(more)
    }

    /// Takes `item` into the committed indexes.
    fn take_build_item(&mut self, item: &BuildItem) {
        let checkpoint = self.custody_checkpoint;
        let base = checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count);
        match item {
            BuildItem::Live(reference) => {
                let recorded = self.deposits.get(reference).expect("the build walks recorded receipts");
                let custody = self.custody_indexes.as_mut().expect("a build is under way");
                custody.coverage.adopt_live(reference, recorded, checkpoint);
            }
            BuildItem::Reversed(reference) => {
                let recorded = self.deposits.get(reference).expect("the build walks recorded receipts");
                let custody = self.custody_indexes.as_mut().expect("a build is under way");
                custody.coverage.adopt_reversed(recorded, checkpoint, base);
            }
            BuildItem::Legacy(reference) => {
                // `lock_legacy_deposits` keeps only references the historical adapter emitted.
                let (transaction, _) = legacy_chain_reference(reference).expect("a legacy credit's reference parses");
                self.count_legacy(transaction, true);
            }
            BuildItem::Ticket(seq) => {
                let ticket = self.withdrawal_queue.get(seq).expect("the build walks queued withdrawals").ticket;
                let custody = self.custody_indexes.as_mut().expect("a build is under way");
                let other = custody.tickets.insert(ticket, *seq);
                // Each reservation takes the next ticket (`Engine::reserve_withdrawal`).
                assert!(other.is_none(), "queued withdrawals hold distinct tickets");
            }
        }
    }

    /// The build's next item after `after`, or its first: the rest of `after`'s walk, then each later walk's.
    fn next_build_item(&self, after: Option<&BuildItem>) -> Option<BuildItem> {
        let from = after.map(BuildItem::walk);
        WALKS
            .into_iter()
            .filter(|walk| from.is_none_or(|from| *walk >= from))
            .find_map(|walk| self.next_in_walk(walk, after.filter(|after| after.walk() == walk)))
    }

    /// The first item of `walk` past `after`, an item of it, or its first.
    fn next_in_walk(&self, walk: Walk, after: Option<&BuildItem>) -> Option<BuildItem> {
        match walk {
            Walk::Live | Walk::Reversed => {
                let next = self.deposits.first_in::<str, _>((after_key(after), Unbounded));
                next.map(|(reference, _)| match walk {
                    Walk::Live => BuildItem::Live(reference.clone()),
                    _ => BuildItem::Reversed(reference.clone()),
                })
            }
            Walk::Legacy => {
                let next = self.legacy_deposits.first_in::<str, _>((after_key(after), Unbounded));
                next.map(|(reference, _)| BuildItem::Legacy(reference.clone()))
            }
            Walk::Ticket => {
                let after = match after {
                    Some(BuildItem::Ticket(seq)) => Excluded(*seq),
                    _ => Unbounded,
                };
                self.withdrawal_queue.first_in((after, Unbounded)).map(|(seq, _)| BuildItem::Ticket(*seq))
            }
        }
    }
}

/// The bound past a receipt or legacy credit `after` names, or every key with none.
fn after_key(after: Option<&BuildItem>) -> Bound<&str> {
    match after {
        Some(BuildItem::Live(key) | BuildItem::Reversed(key) | BuildItem::Legacy(key)) => Excluded(key.as_str()),
        _ => Unbounded,
    }
}
