//! From `V119`, the custody indexes a command reads, committed in the state tree as point queries, so a step of a
//! custody command needs only the receipts it names (`merkle::custody`):
//! - the receipt coverage (`coverage`): the live receipts above the finalised frontier by reference and by vault
//!   deposit id, the unfinalised receipts in block order, each transaction's terminal hold, and the missing-id runs
//!   with each missing id's last principal;
//! - each transaction's count of legacy credits still awaiting their receipts, for a credit's adoption;
//! - each queued withdrawal's request by ticket, from the committed head;
//! - the exit terms' cursor, gaps, unheld principal and held receipts, refreshed by the commands that change a
//!   receipt or the frontier and carried forward by every other root.
//!
//! Before `V119` the coverage is derived, rebuilt from every receipt (`hot_indexes`), and the exit terms are computed
//! from it at every root. `V119`'s activation builds the committed indexes from the state, one receipt, legacy credit
//! or queued withdrawal a unit, then names the exit terms' gaps one a unit (`build`, `naming`).

mod build;
pub(crate) use build::BuildItem;
pub(crate) mod coverage;
pub(crate) use coverage::{ReceiptCoverage, TermsFrontier};
mod naming;
pub(crate) use naming::Naming;
mod refresh;
pub(crate) use refresh::TermsRefresh;
mod touched;
pub(crate) use touched::CustodyTouched;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::tracked::TrackedMap;

/// The committed custody indexes, from `V119`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct CustodyIndexes {
    #[serde(default)]
    pub(crate) coverage: ReceiptCoverage,
    /// How many legacy credits each transaction still has awaiting a receipt, by transaction hash.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) legacy: TrackedMap<B256, u64>,
    /// Each queued withdrawal's request seq, by its ticket.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) tickets: TrackedMap<u64, u64>,
    /// The ticket at the withdrawal queue's head: only heads leave, so the queue runs from it without a gap.
    #[serde(default)]
    pub(crate) withdrawal_head: u64,
    /// The exit terms' frontier as of the last command that changed a receipt or the frontier.
    #[serde(default)]
    pub(crate) terms: TermsFrontier,
    /// The activation's build, while under way: the last item it took, `None` before the first, then the gaps it has
    /// named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) build: Option<BuildCursor>,
}

/// Where `V119`'s activation build is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last: Option<BuildItem>,
    /// Once the last item is taken, the exit terms' gaps as the build's last units name them, one a unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) naming: Option<Naming>,
}

impl Engine {
    /// The receipt coverage in force, for change: from `V119` the committed one, before it the derived one, built
    /// first if a decode left none.
    pub(crate) fn coverage_mut(&mut self) -> &mut ReceiptCoverage {
        if self.custody_indexes.is_none() {
            self.ensure_hot_indexes();
        }
        match &mut self.custody_indexes {
            Some(custody) => &mut custody.coverage,
            None => &mut self.hot_indexes.as_mut().expect("indexes initialised").coverage,
        }
    }

    /// The receipt coverage in force, built first if a decode left none.
    pub(crate) fn coverage_now(&mut self) -> &ReceiptCoverage {
        self.coverage_mut()
    }

    /// The receipt coverage in force, or `None` before the derived one is built.
    pub(crate) fn coverage(&self) -> Option<&ReceiptCoverage> {
        match &self.custody_indexes {
            Some(custody) => Some(&custody.coverage),
            None => self.hot_indexes.as_ref().map(|indexes| &*indexes.coverage),
        }
    }

    /// From `V119`, refreshes the exit terms' frontier the root commits, whole, as the activation's build starts; the
    /// build's last units name it, and a command that changes a receipt or the frontier refreshes it in its walk
    /// (`refresh_terms`).
    pub(crate) fn refresh_exit_frontier(&mut self) {
        let base = self.custody_checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count);
        let version = self.protocol_version;
        let Some(custody) = self.custody_indexes.as_mut() else { return };
        if custody.build.is_none() {
            custody.terms = custody.coverage.frontier(base, version);
        }
    }

    /// From `V119`, notes legacy credits now awaiting a receipt in `transaction`, one more (`added`) or one fewer.
    pub(crate) fn count_legacy(&mut self, transaction: B256, added: bool) {
        let Some(custody) = self.custody_indexes.as_mut() else { return };
        if added {
            *custody.legacy.entry(transaction).or_default() += 1;
            return;
        }
        let count = custody.legacy.get_mut(&transaction).expect("a counted transaction holds the credit removed");
        *count -= 1;
        if *count == 0 {
            custody.legacy.remove(&transaction);
        }
    }

    /// Whether `transaction` has a legacy credit awaiting its receipt: from `V119` by its committed count, before it
    /// by the first credit at or after its references' prefix.
    pub(crate) fn has_legacy_in(&self, transaction: B256) -> bool {
        if let Some(custody) = &self.custody_indexes {
            return custody.legacy.contains_key(&transaction);
        }
        let prefix = format!("{transaction}:");
        self.legacy_deposits.range(prefix.clone()..).next().is_some_and(|(reference, _)| reference.starts_with(&prefix))
    }
}

#[cfg(test)]
mod tests;
