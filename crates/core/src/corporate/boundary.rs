//! One boundary of the corporate timeline, a task whose steps call the walks it runs, in order: the floors and
//! restrictions that lapse by it, from `V60` the close-outs of each weekend gap starting at it and the reopenings at
//! it, the captures of the actions whose previous close it is, every market's session, and the ex-date openings at it,
//! same-open dividends paying before any split; then, at a boundary before the command's stamp, every market brought
//! to it, the close-outs its openings call for and its rollover.

use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::closeout::{CloseoutWalk, Site};
use crate::corporate::Adjustment;
use crate::corporate::capture::CaptureWalk;
use crate::corporate::cash::DividendWalk;
use crate::corporate::split::SplitWalk;
use crate::engine::Engine;
use crate::event::Events;
use crate::machine::work::{Outcome, Step, Task};
use crate::types::{MarketId, Millis};

/// The boundary at `at` under way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Boundary {
    pub(crate) at: Millis,
    /// Whether it is the command's stamp, where the walk ends once its openings have applied.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) last: bool,
    /// The pending actions due at it, in id order, as the timeline found them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) due: Vec<String>,
    /// Its openings, each whether it is a split, its market and its id, found as it reads the actions due, and taken
    /// once its captures are done in that order: dividends before splits, then by market and id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) openings: Vec<(bool, MarketId, String)>,
    pub(crate) stage: BoundaryStage,
    /// How many of the stage's actions it has taken.
    #[serde(default)]
    pub(crate) taken: usize,
}

/// Which of a boundary's walks is under way, or runs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BoundaryStage {
    Begin,
    /// The close-outs of the weekend gaps starting at it.
    Weekend,
    /// The captures.
    Captures,
    /// The openings.
    Openings,
    /// What every market's marks set off as each is brought to it.
    Advance,
    /// The close-out check its openings call for.
    Closeouts,
    /// Its rollover.
    Rollover,
}

impl Boundary {
    /// The boundary at `at`, at the command's stamp when `last`, with the actions `due` at it, not begun.
    pub(crate) fn new(at: Millis, last: bool, due: Vec<String>) -> Self {
        Self { at, last, due, openings: Vec::new(), stage: BoundaryStage::Begin, taken: 0 }
    }
}

impl Engine {
    /// One step of a boundary: it reads the next action due at it, a unit's end unless it calls that action's capture,
    /// and a capture or opening that has ended ends a unit too; it calls its next walk; or once its walks are done, it
    /// hands back, at the command's stamp, whether its openings call for a check of every account's margin.
    pub(crate) fn step_boundary(
        &mut self,
        task: &mut Boundary,
        outcome: Option<Outcome>,
        events: &mut Events,
        stepping: bool,
    ) -> Step {
        let at = task.at;
        // A capture or an opening that has just ended ends its unit, so no unit reads two of the actions due.
        if stepping && outcome.is_some() && matches!(task.stage, BoundaryStage::Captures | BoundaryStage::Openings) {
            return Step::Yield;
        }
        loop {
            match task.stage {
                BoundaryStage::Begin => {
                    self.now = at;
                    // A floor or restriction still in force at this boundary prices what the boundary does.
                    self.lapse_stress_floors(events);
                    self.lapse_restrictions(events);
                    // A weekend gap's close-outs run at its start, after the lapses above and before the captures,
                    // session refresh and rollover at it.
                    task.stage = BoundaryStage::Weekend;
                    let closing = self.weekend_boundaries_at(at, false);
                    return Step::Call(Task::Closeouts(CloseoutWalk::new(Site::Weekend { at, closing })));
                }
                BoundaryStage::Weekend => {
                    self.end_weekend_boundaries(at);
                    task.stage = BoundaryStage::Captures;
                }
                BoundaryStage::Captures => {
                    let Some(id) = task.due.get(task.taken).cloned() else {
                        self.refresh_all_sessions(events);
                        // Same-open dividends pay the holdings captured at the previous close, in those share units,
                        // before any split, and a stable market and id order resolves ties across markets.
                        task.openings.sort();
                        (task.stage, task.taken) = (BoundaryStage::Openings, 0);
                        continue;
                    };
                    task.taken += 1;
                    let pending = self.corporate_actions.get(&id).filter(|pending| pending.failure.is_none());
                    if let Some(pending) = pending {
                        let action = &pending.instruction;
                        // An action due here and not yet captured closes here: its capture takes its holders. One
                        // captured before opens here, a capture never opening at its own boundary.
                        if !pending.captured() && action.previous_close == at {
                            return Step::Call(Task::Capture(CaptureWalk::new(id, action.market)));
                        }
                        if pending.captured() && action.ex_open == at {
                            let split = matches!(action.adjustment, Adjustment::Split { .. });
                            task.openings.push((split, action.market, id));
                        }
                    }
                    if stepping {
                        return Step::Yield;
                    }
                }
                BoundaryStage::Openings => {
                    if let Some((_, _, id)) = task.openings.get(task.taken).cloned() {
                        task.taken += 1;
                        let pending = self.corporate_actions.get(&id);
                        match pending.map(|pending| &pending.instruction.adjustment) {
                            Some(Adjustment::Dividend { .. }) => {
                                return Step::Call(Task::Dividend(DividendWalk::new(id)));
                            }
                            Some(Adjustment::Split { .. }) => return Step::Call(Task::Split(SplitWalk::new(id))),
                            None if stepping => return Step::Yield,
                            None => continue,
                        }
                    }
                    let adjusted = !task.openings.is_empty();
                    if task.last {
                        return Step::Return(Outcome::Boundary(Some(adjusted)));
                    }
                    // No opening margin check may see another market's pre-split books at this instant.
                    task.stage = BoundaryStage::Advance;
                    return Step::Call(Task::Indices(self.begin_advance(&[], events)));
                }
                BoundaryStage::Advance => {
                    task.stage = BoundaryStage::Closeouts;
                    if !task.openings.is_empty() {
                        return Step::Call(Task::Closeouts(CloseoutWalk::new(Site::All)));
                    }
                }
                BoundaryStage::Closeouts => {
                    task.stage = BoundaryStage::Rollover;
                    if self.next_rollover == Some(at) {
                        return Step::Call(Task::Rollover(self.begin_rollover(events)));
                    }
                }
                BoundaryStage::Rollover => return Step::Return(Outcome::Boundary(None)),
            }
        }
    }
}
