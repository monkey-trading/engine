//! The keys of the committed custody indexes changed since the last root, which the state root rehashes.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::custody_indexes::CustodyIndexes;
use crate::merkle::state::take_first;

/// The keys of each committed custody index changed since the last root.
#[derive(Debug, Default)]
pub(crate) struct CustodyTouched {
    pub(crate) pending: BTreeSet<String>,
    pub(crate) holds: BTreeSet<String>,
    pub(crate) above: BTreeSet<String>,
    pub(crate) by_id: BTreeSet<u64>,
    pub(crate) missing: BTreeSet<u64>,
    pub(crate) unheld: BTreeSet<u64>,
    pub(crate) legacy: BTreeSet<B256>,
    pub(crate) tickets: BTreeSet<u64>,
}

impl CustodyTouched {
    /// Adds `other`'s keys to these. Every set is named, so an index added fails to compile until it is absorbed.
    pub(crate) fn absorb(&mut self, other: CustodyTouched) {
        let CustodyTouched { pending, holds, above, by_id, missing, unheld, legacy, tickets } = other;
        self.pending.extend(pending);
        self.holds.extend(holds);
        self.above.extend(above);
        self.by_id.extend(by_id);
        self.missing.extend(missing);
        self.unheld.extend(unheld);
        self.legacy.extend(legacy);
        self.tickets.extend(tickets);
    }

    /// Whether the receipt coverage or a legacy count changed: every index but the withdrawal tickets.
    pub(crate) fn changes_coverage(&self) -> bool {
        let CustodyTouched { pending, holds, above, by_id, missing, unheld, legacy, tickets: _ } = self;
        !(pending.is_empty()
            && holds.is_empty()
            && above.is_empty()
            && by_id.is_empty()
            && missing.is_empty()
            && unheld.is_empty()
            && legacy.is_empty())
    }
}

impl CustodyIndexes {
    /// The keys changed since the last root, clearing the record.
    pub(crate) fn take_touched(&mut self) -> CustodyTouched {
        let coverage = &mut self.coverage;
        CustodyTouched {
            pending: coverage.pending.take_touched(),
            holds: coverage.holds.take_touched(),
            above: coverage.above.take_touched(),
            by_id: coverage.by_id.take_touched(),
            missing: coverage.missing.take_touched(),
            unheld: coverage.unheld.take_touched(),
            legacy: self.legacy.take_touched(),
            tickets: self.tickets.take_touched(),
        }
    }

    /// How many changed keys the record holds.
    pub(crate) fn touched_len(&self) -> usize {
        let coverage = &self.coverage;
        coverage.pending.touched_len()
            + coverage.holds.touched_len()
            + coverage.above.touched_len()
            + coverage.by_id.touched_len()
            + coverage.missing.touched_len()
            + coverage.unheld.touched_len()
            + self.legacy.touched_len()
            + self.tickets.touched_len()
    }

    /// Up to `left` changed keys, counted off `left`, taken index by index in a fixed order.
    pub(crate) fn take_touched_part(&mut self, left: &mut usize) -> CustodyTouched {
        let coverage = &mut self.coverage;
        CustodyTouched {
            pending: take_first(coverage.pending.touched_mut(), left),
            holds: take_first(coverage.holds.touched_mut(), left),
            above: take_first(coverage.above.touched_mut(), left),
            by_id: take_first(coverage.by_id.touched_mut(), left),
            missing: take_first(coverage.missing.touched_mut(), left),
            unheld: take_first(coverage.unheld.touched_mut(), left),
            legacy: take_first(self.legacy.touched_mut(), left),
            tickets: take_first(self.tickets.touched_mut(), left),
        }
    }

    /// Puts `touched` back in the record, so the next root computes those leaves again.
    pub(crate) fn record_touched(&mut self, touched: CustodyTouched) {
        let CustodyTouched { pending, holds, above, by_id, missing, unheld, legacy, tickets } = touched;
        let coverage = &mut self.coverage;
        coverage.pending.touched_mut().extend(pending);
        coverage.holds.touched_mut().extend(holds);
        coverage.above.touched_mut().extend(above);
        coverage.by_id.touched_mut().extend(by_id);
        coverage.missing.touched_mut().extend(missing);
        coverage.unheld.touched_mut().extend(unheld);
        self.legacy.touched_mut().extend(legacy);
        self.tickets.touched_mut().extend(tickets);
    }

    /// The key of every entry, for a root with no tree to update.
    pub(crate) fn every_key(&self) -> CustodyTouched {
        let coverage = &self.coverage;
        CustodyTouched {
            pending: coverage.pending.iter().cloned().collect(),
            holds: coverage.holds.keys().cloned().collect(),
            above: coverage.above.keys().cloned().collect(),
            by_id: coverage.by_id.keys().copied().collect(),
            missing: coverage.missing.keys().copied().collect(),
            unheld: coverage.unheld.keys().copied().collect(),
            legacy: self.legacy.keys().copied().collect(),
            tickets: self.tickets.keys().copied().collect(),
        }
    }
}
