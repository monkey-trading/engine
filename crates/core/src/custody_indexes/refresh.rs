//! The exit terms' refresh at the end of a custody command that changed a receipt or the frontier: each missing run and
//! recorded principal below the finalised base forgotten, then each recorded principal the exclusion's move to the
//! highest live id crosses summed, then each of the lowest gaps from the base named (`custody_indexes::naming`), one a
//! unit in a micro-step (`machine`), before the terms are computed. The terms read only the coverage, so one refresh
//! once the command's changes are done gives the terms a refresh after each change gives.

use std::ops::Bound::{Excluded, Included, Unbounded};

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::custody_indexes::{Naming, ReceiptCoverage};
use crate::engine::Engine;
use crate::machine::{Progress, far_from_overflow};

/// A refresh under way: the finalised base; once nothing below it is left, the exclusion's move to the highest live
/// id; and once the exclusion follows it, the gaps named so far.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TermsRefresh {
    base: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crossing: Option<Crossing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    naming: Option<Naming>,
}

/// The exclusion's move to `to`, the highest live id, the last recorded principal it has crossed, and their sum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Crossing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<u64>,
    #[serde(default)]
    crossed: Fixed,
}

impl Engine {
    /// Notes that the command changed a receipt or the frontier, so its dispatch refreshes the exit terms at its end
    /// (`refresh_terms`): from `V119`, while no build is filling the committed indexes.
    pub(crate) fn note_terms_stale(&mut self) {
        if self.custody_indexes.as_ref().is_some_and(|custody| custody.build.is_none()) {
            self.terms_stale = true;
        }
    }

    /// The refresh a command that changed a receipt or the frontier starts at its end, if it did.
    pub(crate) fn start_terms_refresh(&mut self) -> Option<TermsRefresh> {
        std::mem::take(&mut self.terms_stale).then(|| TermsRefresh {
            base: self.finalised_base(),
            crossing: None,
            naming: None,
        })
    }

    /// Walks `refresh`: one missing run or recorded principal below the base forgotten, then one recorded principal
    /// the exclusion crosses, then one gap named, a unit when `stepping`; the unit that ends the pruning or the crossing
    /// names the first gap. Done once the terms the root commits are refreshed.
    pub(crate) fn refresh_terms(&mut self, refresh: &mut TermsRefresh, stepping: bool) -> Progress<()> {
        let version = self.protocol_version;
        let custody = self.custody_indexes.as_mut().expect("only committed indexes refresh in a walk");
        let coverage = &mut custody.coverage;
        loop {
            if let Some(naming) = refresh.naming.as_mut() {
                if !coverage.name_next(naming) {
                    let naming = refresh.naming.take().expect("named above");
                    custody.terms = coverage.named_terms(naming, version);
                    return Progress::Done(());
                }
            } else {
                match refresh.crossing.as_mut() {
                    None if coverage.prune_next(refresh.base) => {}
                    None => {
                        // With nothing left below the base and the exclusion at the highest live id, the naming's start
                        // prunes and moves nothing.
                        let to = coverage.live_max();
                        if to == coverage.totals.tracked_max {
                            refresh.naming = Some(coverage.start_naming(refresh.base));
                        } else {
                            refresh.crossing = Some(Crossing { to, after: None, crossed: Fixed::ZERO });
                        }
                        continue;
                    }
                    Some(crossing) => match coverage.crossed_after(crossing.to, crossing.after) {
                        Some((id, amount)) => {
                            (crossing.after, crossing.crossed) = (Some(id), crossing.crossed + amount);
                        }
                        None => {
                            coverage.finish_crossing(crossing.to, crossing.crossed);
                            refresh.crossing = None;
                            refresh.naming = Some(coverage.start_naming(refresh.base));
                            continue;
                        }
                    },
                }
            }
            if stepping {
                return Progress::More;
            }
        }
    }

    /// Whether a refresh under way can go on here: committed indexes no build is filling, the finalised base in force;
    /// past the pruning, nothing left below the base; crossing, the move still to the highest live id from another, the
    /// last principal crossed within the move's ids, and the sum not negative and far from overflow; naming, the
    /// exclusion at the highest live id, and the naming one `ReceiptCoverage::admits_naming` admits.
    pub(crate) fn admits_terms_refresh(&self, refresh: &TermsRefresh) -> bool {
        let Some(custody) = self.custody_indexes.as_ref().filter(|custody| custody.build.is_none()) else {
            return false;
        };
        if refresh.base != self.finalised_base() {
            return false;
        }
        let coverage = &custody.coverage;
        let pruned = refresh.base == 0
            || (coverage.missing.first_in(..refresh.base).is_none()
                && coverage.unheld.first_in(..refresh.base).is_none());
        let crossing = match (refresh.crossing, &refresh.naming) {
            (None, None) => return true,
            (Some(_), Some(_)) => return false,
            (None, Some(naming)) => {
                return pruned
                    && coverage.totals.tracked_max == coverage.live_max()
                    && coverage.admits_naming(refresh.base, naming);
            }
            (Some(crossing), None) => crossing,
        };
        let tracked = coverage.totals.tracked_max;
        // The ids the move crosses: above the lower of the two ends, while both are some, and up to the higher.
        let low = tracked.zip(crossing.to).map(|(old, new)| old.min(new));
        let high = crossing.to.max(tracked);
        // A unit that starts a crossing crosses its first principal, or ends it, before it yields.
        pruned
            && crossing.to == coverage.live_max()
            && crossing.to != tracked
            && crossing
                .after
                .is_some_and(|after| low.is_none_or(|low| after > low) && high.is_some_and(|high| after <= high))
            && !crossing.crossed.is_negative()
            && far_from_overflow(crossing.crossed)
    }

    /// The finalised frontier's deposit count, below which every vault deposit has settled.
    fn finalised_base(&self) -> u64 {
        self.custody_checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count)
    }
}

impl ReceiptCoverage {
    /// The first recorded principal after `after`, in id order, among those the exclusion's move from the tracked
    /// highest live id to `to`, another, crosses: the ids above the lower of the two and up to the higher.
    pub(super) fn crossed_after(&self, to: Option<u64>, after: Option<u64>) -> Option<(u64, Fixed)> {
        let (low, high) = match (self.totals.tracked_max, to) {
            (Some(old), Some(new)) => (Excluded(old.min(new)), old.max(new)),
            (None, Some(high)) | (Some(high), None) => (Unbounded, high),
            (None, None) => return None,
        };
        let low = after.map_or(low, Excluded);
        self.unheld.first_in((low, Included(high))).map(|(id, unheld)| (*id, unheld.amount))
    }

    /// Moves the exclusion to `to`, `crossed` the principal of the ids the move crosses (`crossed_after`): they join the
    /// reserved principal when the highest live id rose past them, and leave it when it fell below them.
    pub(super) fn finish_crossing(&mut self, to: Option<u64>, crossed: Fixed) {
        let rose = match (self.totals.tracked_max, to) {
            (Some(old), Some(new)) => new > old,
            (old, new) => old.is_none() && new.is_some(),
        };
        self.totals.excluded_unheld -= if rose { crossed } else { -crossed };
        self.totals.tracked_max = to;
    }
}
