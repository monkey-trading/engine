//! The exit terms' gaps named one at a time: the lowest runs of missing vault deposit ids below the cursor, up to
//! [`MAX_EXIT_GAPS`], each id with its recorded principal. `ReceiptCoverage::frontier` runs the walk at once; the
//! refresh at the end of a custody command (`custody_indexes::refresh`) and `V119`'s activation build
//! (`custody_indexes::build`) run it one gap a unit. The build's naming is committed in the custody state leaf, and the
//! refresh's is the continuation's, which `ReceiptCoverage::admits_naming` holds to what an honest walk leaves.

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
        let cursor = self.cursor_at(base);
        Naming { base, cursor, next: base, run_end: None, gaps: Vec::new(), named: Fixed::ZERO }
    }

    /// The exit's deposit cursor at deposit count `base`: one past the highest live id, and at least the base.
    fn cursor_at(&self, base: u64) -> u64 {
        self.live_max().map_or(base, |id| base.max(id.saturating_add(1)))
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

    /// Whether `naming` is one a unit of the exit terms' refresh leaves from deposit count `base`, with nothing left
    /// below the base and the exclusion at the highest live id: a naming that has named no gap is refused, as the unit
    /// that starts a naming names its first gap before it yields and the unit that finds none sets the terms. Else its
    /// base and cursor those `start_naming` fixes; at most [`MAX_EXIT_GAPS`] gaps, increasing from the base and below
    /// the cursor; the next id one past the last gap, which lies in the missing run that ends where `run_end` says; and
    /// the principal named not negative and at most the unheld principal the exclusion leaves, which holds every
    /// recorded principal below the cursor (so far from overflow). A few lookups whatever the gaps: the principal of
    /// each is not summed again.
    pub(super) fn admits_naming(&self, base: u64, naming: &Naming) -> bool {
        let (Some(first), Some(last), Some(end)) = (naming.gaps.first(), naming.gaps.last(), naming.run_end) else {
            return false;
        };
        let cursor = self.cursor_at(base);
        let unexcluded = self.totals.unheld_total - self.totals.excluded_unheld;
        naming.base == base
            && naming.cursor == cursor
            && naming.gaps.len() <= MAX_EXIT_GAPS
            && naming.gaps.windows(2).all(|pair| pair[0] < pair[1])
            && *first >= base
            && *last < cursor
            && last.checked_add(1) == Some(naming.next)
            && *last <= end
            && self.missing.last_in(..=*last).is_some_and(|(_, run_end)| *run_end == end)
            && !naming.named.is_negative()
            && naming.named <= unexcluded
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
