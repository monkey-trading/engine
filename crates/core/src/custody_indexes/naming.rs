//! The exit terms' gaps named one at a time: the lowest runs of missing vault deposit ids below the cursor, up to
//! [`MAX_EXIT_GAPS`], each id with its recorded principal. A refresh runs the walk at once (`ReceiptCoverage::frontier`);
//! `V119`'s activation build runs it one gap a unit (`custody_indexes::build`).

use std::ops::Bound::{Excluded, Included};

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::custody_indexes::{ReceiptCoverage, TermsFrontier};
use crate::merkle::MAX_EXIT_GAPS;
use crate::protocol::ProtocolVersion;

/// The exit terms' gaps as a walk names them, one a step: the deposit count and cursor they lie between, the next id
/// to name and the end of the run it is in, and the gaps named so far with their recorded principal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Naming {
    base: u64,
    cursor: u64,
    next: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_end: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gaps: Vec<u64>,
    named: Fixed,
}

impl ReceiptCoverage {
    /// Starts naming the exit terms' gaps at deposit count `base`: prunes below it, moves the exclusion to the highest
    /// live id and fixes the cursor one past it.
    pub(crate) fn start_naming(&mut self, base: u64) -> Naming {
        self.prune_below(base);
        self.track_live_max();
        let cursor = self.live_max().map_or(base, |id| base.max(id.saturating_add(1)));
        Naming { base, cursor, next: base, run_end: None, gaps: Vec::new(), named: Fixed::ZERO }
    }

    /// Names the next gap below the cursor, the lowest first, with its recorded principal, seeking the next run once
    /// the current one is named: whether it named one, `false` once the gaps are full or no run is left.
    pub(crate) fn name_next(&self, naming: &mut Naming) -> bool {
        if naming.gaps.len() >= MAX_EXIT_GAPS {
            return false;
        }
        if naming.run_end.is_none_or(|end| naming.next > end) {
            // The runs are disjoint and never adjacent, so the next starts past the one named.
            let from = naming.run_end.map_or(Included(naming.base), Excluded);
            let Some((start, end)) = self.missing.first_in((from, Excluded(naming.cursor))).map(|(s, e)| (*s, *e))
            else {
                return false;
            };
            (naming.next, naming.run_end) = (start, Some(end));
        }
        let id = naming.next;
        naming.gaps.push(id);
        naming.named += self.unheld.get(&id).map_or(Fixed::ZERO, |unheld| unheld.amount);
        naming.next = id.saturating_add(1);
        true
    }

    /// The exit terms' frontier `naming` named. The unheld principal covers the unnamed ids below the cursor only: at
    /// or past it every deposit is refunded by id, the named gaps reserve their canonical vault amounts, and below the
    /// base every deposit is settled. `V38` held a missing id 0 unexcluded while no live receipt existed, reserving it
    /// against the cursor rule's refund too; from `V39` the empty index excludes every missing id.
    pub(crate) fn named_terms(&self, naming: Naming, version: ProtocolVersion) -> TermsFrontier {
        let excluded =
            if version >= ProtocolVersion::V39 { self.totals.excluded_unheld } else { self.legacy_excluded_unheld() };
        TermsFrontier {
            cursor: naming.cursor,
            gaps: naming.gaps,
            unheld: self.totals.unheld_total - naming.named - excluded,
            held_receipts: self.totals.held_receipts,
        }
    }
}
