//! The receipts above the finalised frontier and the vault deposit ids none holds: what custody commands read to keep
//! one live receipt at an id and what the exit terms commit. Before `V115` the derived indexes hold it, rebuilt from
//! every receipt (`hot_indexes`); from `V115` the state tree commits it (`custody_indexes`). Both keep it by the same
//! operations, so the two agree wherever both are built from one state.

use std::collections::BTreeSet;
use std::ops::Bound::{self, Excluded, Included, Unbounded};

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::UncreditedReceipt;
use crate::deposits::{CustodyCheckpoint, DepositReceipt, DepositStatus, RecordedDeposit};
use crate::merkle::MAX_EXIT_GAPS;
use crate::protocol::ProtocolVersion;
use crate::tracked::{TrackedMap, TrackedSet};

/// The receipt coverage: the receipts above the finalised frontier, by reference and by vault deposit id, the
/// pending ones, each transaction's terminal hold, and the ids from the finalised base up that no live receipt holds.
#[derive(Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ReceiptCoverage {
    /// The unfinalised receipts, by reference, so in block order.
    #[serde(default, skip_serializing_if = "TrackedSet::is_empty")]
    pub(crate) pending: TrackedSet<String>,
    /// Terminal dispositions by transaction-local identity.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) holds: TrackedMap<String, UncreditedReceipt>,
    /// Live receipts above the finalised frontier, by reference, with their vault deposit id and principal.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) above: TrackedMap<String, (u64, Fixed)>,
    /// The live receipts above the finalised frontier at each vault deposit id: one from `V38`, which reverses the
    /// duplicates an earlier log kept.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) by_id: TrackedMap<u64, BTreeSet<String>>,
    /// Runs of consecutive vault deposit ids no live receipt holds, at or above the base: start to end, inclusive.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) missing: TrackedMap<u64, u64>,
    /// The last recorded principal of each observed missing id.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) unheld: TrackedMap<u64, Unheld>,
    #[serde(default)]
    pub(crate) totals: CoverageTotals,
    /// Test-only: run insertions and extensions, bounding the rebuild's index work.
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) run_insertions: usize,
}

/// A missing id's last recorded principal, and the seq that recorded it, by which a build keeps the latest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Unheld {
    pub(crate) amount: Fixed,
    pub(crate) seq: u64,
}

/// The coverage's running values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct CoverageTotals {
    /// One past the highest vault deposit id any recorded receipt ever held, starting at the finalised base: ids from
    /// it up that no live receipt holds are missing, whether or not a receipt was ever recorded at them; ids below the
    /// base settled.
    pub(crate) hwm: u64,
    /// The recorded principal of every missing id: what the exit terms commit as the unheld principal, less the
    /// named gaps and the excluded.
    pub(crate) unheld_total: Fixed,
    /// The recorded principal of the missing ids past the highest live id, excluded from the terms until the cursor
    /// passes them.
    pub(crate) excluded_unheld: Fixed,
    /// The highest live id this exclusion is tracked at: `None` while no live receipt exists, when every missing id
    /// is past it — id 0 among them, which a zero default would conflate with "empty".
    pub(crate) tracked_max: Option<u64>,
    /// Principal of the live receipts above the finalised frontier: every one corresponds to a refundable deposit,
    /// and with the named gaps the terms attribute every refundable deposit below the cursor.
    pub(crate) held_receipts: Fixed,
}

/// What the exit terms commit of the coverage: the cursor, the named gaps, the unheld principal of the unnamed ones and
/// the held receipts' principal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct TermsFrontier {
    pub(crate) cursor: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) gaps: Vec<u64>,
    pub(crate) unheld: Fixed,
    pub(crate) held_receipts: Fixed,
}

impl TermsFrontier {
    /// The cursor, gaps, unheld principal and held receipts, as the exit terms leaf takes them.
    pub(crate) fn into_parts(self) -> (u64, Vec<u64>, Fixed, Fixed) {
        (self.cursor, self.gaps, self.unheld, self.held_receipts)
    }
}

impl ReceiptCoverage {
    /// A coverage with nothing recorded, starting at the finalised base: every id below it settled at the vault, so a
    /// lone receipt just past a large frontier opens no settled span below it.
    pub(crate) fn from_base(base: u64) -> Self {
        Self { totals: CoverageTotals { hwm: base, ..CoverageTotals::default() }, ..Self::default() }
    }

    /// Takes `recorded`, under `checkpoint`, into the receipts it holds, as a build's first walk does: its pending
    /// state, its terminal hold, and its id if it is live above the frontier.
    pub(crate) fn adopt_live(
        &mut self,
        reference: &str,
        recorded: &RecordedDeposit,
        checkpoint: Option<CustodyCheckpoint>,
    ) {
        if recorded.status == DepositStatus::Unfinalised {
            self.pending.insert(reference.to_owned());
        }
        if recorded.status != DepositStatus::Reversed && above_frontier(recorded, checkpoint) {
            let (id, amount) = (recorded.receipt.deposit_id, recorded.receipt.amount);
            self.add_above_frontier(reference.to_owned(), id, amount, recorded.updated_at_seq);
        }
        if let Some(held) = recorded.uncredited.filter(|held| held.reason.holds_deposit()) {
            self.holds.entry(recorded.receipt.transaction_reference()).or_insert(held);
        }
    }

    /// Takes `recorded`, under `checkpoint` with deposit count `base`, into the missing ids, as a build's second walk
    /// does once the first has taken every live receipt: a reversed receipt above the frontier at an id from the base up
    /// that no live receipt holds leaves the id missing at its principal, the latest recorded reversal's at each id. The
    /// exclusion is first moved to the highest live id, which the first walk fixed, while no principal is recorded, so
    /// no later move sums the principal this walk adds.
    pub(crate) fn adopt_reversed(
        &mut self,
        recorded: &RecordedDeposit,
        checkpoint: Option<CustodyCheckpoint>,
        base: u64,
    ) {
        self.track_live_max();
        let id = recorded.receipt.deposit_id;
        if recorded.status != DepositStatus::Reversed
            || !above_frontier(recorded, checkpoint)
            || id < base
            || self.by_id.contains_key(&id)
        {
            return;
        }
        // A reversed id the high-water complement never covered, above the highest live id, still needs its run, or
        // reinstating it would keep a principal no run clears.
        if !self.id_missing(id) {
            self.insert_run(id);
        }
        if self.unheld.get(&id).is_some_and(|kept| kept.seq > recorded.updated_at_seq) {
            return;
        }
        let amount = recorded.receipt.amount;
        let old = self.unheld.insert(id, Unheld { amount, seq: recorded.updated_at_seq });
        let delta = amount - old.map_or(Fixed::ZERO, |old| old.amount);
        self.totals.unheld_total += delta;
        if self.totals.tracked_max.is_none_or(|max| id > max) {
            self.totals.excluded_unheld += delta;
        }
    }

    /// Records `reference`'s new status: its pending state and, while it is live above the frontier, its id. A
    /// terminal hold from `V26` follows its transaction-local deposit for good.
    pub(crate) fn record(
        &mut self,
        receipt: &DepositReceipt,
        status: &DepositStatus,
        live_above: bool,
        terminal: Option<UncreditedReceipt>,
        seq: u64,
    ) {
        let reference = receipt.reference();
        if let Some(held) = terminal {
            self.holds.entry(receipt.transaction_reference()).or_insert(held);
        }
        if *status == DepositStatus::Unfinalised {
            self.pending.insert(reference.clone());
        } else {
            self.pending.remove(&reference);
        }
        if live_above {
            self.add_above_frontier(reference, receipt.deposit_id, receipt.amount, seq);
        } else {
            self.remove_above_frontier(&reference, seq);
        }
    }

    /// Retires only the newly covered block prefix; later finalised receipts still contribute. Each covered id left
    /// missing is recorded at `seq`.
    pub(crate) fn cover_deposits_through(&mut self, block: u64, seq: u64) {
        let next = block.checked_add(1).expect("custody frontier excludes the maximum block");
        let next = format!("{next:020}:");
        while let Some((reference, _)) = self.above.first_key_value().filter(|(reference, _)| **reference < next) {
            let reference = reference.clone();
            let (id, amount) = self.above.remove(&reference).expect("found above");
            self.totals.held_receipts -= amount;
            self.drop_live_id(id, &reference, amount, seq);
        }
    }

    /// Records a live receipt above the finalised frontier, displacing any id mapping the reference held. Ids between
    /// the high-water mark and a higher new id were never observed: they are missing too, or a reorganisation's
    /// deposit there would be neither reserved nor refundable. The skipped span inserts whole; a run a reversal left
    /// inside it joins, so no id is named twice.
    pub(crate) fn add_above_frontier(&mut self, reference: String, deposit_id: u64, amount: Fixed, seq: u64) {
        if self.above.get(&reference).is_none_or(|(old, _)| *old != deposit_id) && deposit_id >= self.totals.hwm {
            self.open_missing_span(self.totals.hwm, deposit_id);
            self.totals.hwm = deposit_id.saturating_add(1);
        }
        match self.above.insert(reference.clone(), (deposit_id, amount)) {
            Some((old, _)) if old == deposit_id => {}
            Some((old, old_amount)) => {
                self.totals.held_receipts -= old_amount;
                self.drop_live_id(old, &reference, old_amount, seq);
                self.totals.held_receipts += amount;
                self.add_live_id(deposit_id, reference);
            }
            None => {
                self.totals.held_receipts += amount;
                self.add_live_id(deposit_id, reference);
            }
        }
    }

    /// Forgets a receipt above the finalised frontier, if it is recorded, its id left missing at `seq`.
    pub(crate) fn remove_above_frontier(&mut self, reference: &str, seq: u64) {
        if let Some((id, amount)) = self.above.remove(&reference.to_owned()) {
            self.totals.held_receipts -= amount;
            self.drop_live_id(id, reference, amount, seq);
        }
    }

    /// The other live receipts above the finalised frontier at `deposit_id`.
    pub(crate) fn conflicts_at(&self, deposit_id: u64, reference: &str) -> Vec<String> {
        self.by_id
            .get(&deposit_id)
            .map(|references| references.iter().filter(|other| other.as_str() != reference).cloned().collect())
            .unwrap_or_default()
    }

    /// Counts one receipt more at vault deposit id `id`, closing a gap when the first arrives.
    fn add_live_id(&mut self, id: u64, reference: String) {
        let references = self.by_id.entry(id).or_default();
        let first = references.is_empty();
        references.insert(reference);
        if first && self.id_missing(id) {
            self.close_missing(id);
        }
    }

    /// Counts one receipt fewer at vault deposit id `id`, opening a gap at `seq` when the last leaves.
    fn drop_live_id(&mut self, id: u64, reference: &str, amount: Fixed, seq: u64) {
        let references = self.by_id.get_mut(&id).expect("every indexed receipt names its id");
        references.remove(reference);
        if references.is_empty() {
            self.by_id.remove(&id);
            self.open_missing(id, amount, seq);
        }
    }

    /// Marks `id`, merged with its adjacent runs, missing at its last recorded principal.
    fn open_missing(&mut self, id: u64, amount: Fixed, seq: u64) {
        self.insert_run(id);
        self.totals.unheld_total += amount;
        if self.totals.tracked_max.is_none_or(|max| id > max) {
            self.totals.excluded_unheld += amount;
        }
        self.unheld.insert(id, Unheld { amount, seq });
    }

    /// Marks the whole span `start..end` missing with no recorded principal: ids a higher new id passed over. A run a
    /// reversal left inside the span, or one its ends touch, joins it, so the runs stay disjoint and no id is named
    /// twice. The runs are disjoint and never adjacent, so only the last run before the span can reach into it from
    /// below; every other run that joins starts inside the span or right after it.
    fn open_missing_span(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        #[cfg(test)]
        {
            self.run_insertions += 1;
        }
        let (mut merged_start, mut merged_end) = (start, end - 1);
        let below = self.missing.last_in(..start).filter(|(_, e)| e.saturating_add(1) >= start).map(|(s, e)| (*s, *e));
        if let Some((s, e)) = below {
            self.missing.remove(&s);
            (merged_start, merged_end) = (s, merged_end.max(e));
        }
        // Each run inside the span, or starting right after it, joins it, taken one seek at a time.
        while let Some((s, e)) = self.missing.first_in(start..=end).map(|(s, e)| (*s, *e)) {
            self.missing.remove(&s);
            merged_end = merged_end.max(e);
        }
        self.missing.insert(merged_start, merged_end);
    }

    /// Whether `id` sits in a missing run.
    pub(crate) fn id_missing(&self, id: u64) -> bool {
        self.missing.last_in(..=id).is_some_and(|(_, end)| *end >= id)
    }

    /// Merges `id` with its adjacent missing runs.
    fn insert_run(&mut self, id: u64) {
        #[cfg(test)]
        {
            self.run_insertions += 1;
        }
        let mut start = id;
        let mut end = id;
        if let Some((&s, &e)) = self.missing.last_in(..id)
            && e.saturating_add(1) == id
        {
            self.missing.remove(&s);
            start = s;
        }
        if let Some(next) = id.checked_add(1)
            && let Some((&s, &e)) = self.missing.first_in(next..)
            && s == next
        {
            self.missing.remove(&s);
            end = e;
        }
        self.missing.insert(start, end);
    }

    /// Marks `id` held again, dropping its reserved principal if one was recorded, and splitting any run it sits in.
    fn close_missing(&mut self, id: u64) {
        if let Some(estimate) = self.unheld.remove(&id) {
            self.totals.unheld_total -= estimate.amount;
            if self.totals.tracked_max.is_none_or(|max| id > max) {
                self.totals.excluded_unheld -= estimate.amount;
            }
        }
        let Some((&s, &e)) = self.missing.last_in(..=id).filter(|(_, end)| **end >= id) else {
            return;
        };
        self.missing.remove(&s);
        if s < id {
            self.missing.insert(s, id - 1);
        }
        if id < e {
            self.missing.insert(id + 1, e);
        }
    }

    /// The exclusion `V38` committed: the empty live index's high-water mark stood at zero, which doubled as vault
    /// deposit id 0, so a missing id 0 was not excluded past the cursor and the terms reserved it as unheld — a second
    /// reservation on top of the vault's cursor-rule refund. Only the terms read this; the coverage keeps the corrected
    /// exclusion.
    fn legacy_excluded_unheld(&self) -> Fixed {
        match self.live_max() {
            Some(max) => self.unheld.range((max + 1)..).map(|(_, unheld)| unheld.amount).sum(),
            None => self.unheld.range(1..).map(|(_, unheld)| unheld.amount).sum(),
        }
    }

    /// The highest vault deposit id a live receipt holds, or `None` while none do.
    fn live_max(&self) -> Option<u64> {
        self.by_id.last_key_value().map(|(id, _)| *id)
    }

    /// Moves the above-cursor exclusion to the current highest live id: ids the cursor passes join the reserved
    /// principal; ids a reversal leaves past it leave. Each entry crosses once per move of the highest live id across
    /// it.
    pub(crate) fn track_live_max(&mut self) {
        let max = self.live_max();
        if max == self.totals.tracked_max {
            return;
        }
        let sum = |coverage: &Self, range: (Bound<u64>, Bound<u64>)| -> Fixed {
            coverage.unheld.range(range).map(|(_, unheld)| unheld.amount).sum()
        };
        let crossed: Fixed = match (self.totals.tracked_max, max) {
            (Some(old), Some(new)) if new > old => sum(self, (Excluded(old), Included(new))),
            (Some(old), Some(new)) => -sum(self, (Excluded(new), Included(old))),
            (None, Some(new)) => sum(self, (Unbounded, Included(new))),
            (Some(old), None) => -sum(self, (Unbounded, Included(old))),
            (None, None) => Fixed::ZERO,
        };
        self.totals.excluded_unheld -= crossed;
        self.totals.tracked_max = max;
    }

    /// Forgets missing ids below the finalised base: every id below it is settled, so neither the runs nor their
    /// reserved principal may grow with history.
    pub(crate) fn prune_below(&mut self, base: u64) {
        if base == 0 {
            return;
        }
        // Each run and principal below the base is taken one seek at a time; a run reaching the base keeps its rest.
        while let Some((s, e)) = self.missing.first_in(..base).map(|(s, e)| (*s, *e)) {
            self.missing.remove(&s);
            if e >= base {
                self.missing.insert(base, e);
            }
        }
        while let Some((id, amount)) = self.unheld.first_in(..base).map(|(id, unheld)| (*id, unheld.amount)) {
            self.unheld.remove(&id);
            self.totals.unheld_total -= amount;
            if self.totals.tracked_max.is_none_or(|max| id > max) {
                self.totals.excluded_unheld -= amount;
            }
        }
    }

    /// The exit's deposit cursor, one past the highest vault deposit id a live receipt holds, the gaps below it, the
    /// lowest [`MAX_EXIT_GAPS`], the principal of the unnamed ones and the held receipts', at deposit count `base`,
    /// after pruning below it and moving the exclusion to the highest live id. Every id below the base has a settled
    /// receipt, since the custody adapter reads deposits in id order with no gap (`custody::evm::check_complete`);
    /// above it, a replacement sequenced before the deposit that took its old id can leave one, and an id passed over
    /// on the way to a higher id was never observed. Without a gap this reads the index's ends only; with one, it walks
    /// the missing runs, not the held receipts, and stops at [`MAX_EXIT_GAPS`].
    pub(crate) fn frontier(&mut self, base: u64, version: ProtocolVersion) -> TermsFrontier {
        self.prune_below(base);
        self.track_live_max();
        let cursor = self.live_max().map_or(base, |id| base.max(id.saturating_add(1)));
        // The lowest runs from the base, one seek each, until the gaps are full.
        let mut gaps = Vec::new();
        let mut after = Included(base);
        while gaps.len() < MAX_EXIT_GAPS
            && let Some((start, end)) = self.missing.first_in((after, Excluded(cursor))).map(|(s, e)| (*s, *e))
        {
            gaps.extend((start..=end).take(MAX_EXIT_GAPS - gaps.len()));
            after = Excluded(start);
        }
        // The unheld principal covers the unnamed ids below the cursor only: at or past it every deposit is refunded
        // by id, the named gaps reserve their canonical vault amounts, and below the base every deposit is settled.
        // `V38` held a missing id 0 unexcluded while no live receipt existed, reserving it against the cursor rule's
        // refund too; from `V39` the empty index excludes every missing id.
        let named = gaps.iter().filter_map(|id| self.unheld.get(id)).map(|unheld| unheld.amount).sum::<Fixed>();
        let excluded =
            if version >= ProtocolVersion::V39 { self.totals.excluded_unheld } else { self.legacy_excluded_unheld() };
        TermsFrontier {
            cursor,
            gaps,
            unheld: self.totals.unheld_total - named - excluded,
            held_receipts: self.totals.held_receipts,
        }
    }

    /// Clears what each map recorded for the state root, for a coverage the root does not commit.
    pub(crate) fn forget_touched(&mut self) {
        self.pending.take_touched();
        self.holds.take_touched();
        self.above.take_touched();
        self.by_id.take_touched();
        self.missing.take_touched();
        self.unheld.take_touched();
    }
}

/// Whether `recorded` is in a block above the finalised frontier, every block with none.
pub(crate) fn above_frontier(recorded: &RecordedDeposit, checkpoint: Option<CustodyCheckpoint>) -> bool {
    checkpoint.is_none_or(|checkpoint| recorded.receipt.block > checkpoint.block)
}
