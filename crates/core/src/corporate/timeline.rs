//! Corporate cutoffs, ex-date openings and financing share one chronological walk, the corporate timeline, which a
//! command takes from the engine's time before it to its own stamp. It finds the next boundary by reading the pending
//! actions in id order, one a unit, then runs that boundary as a task of its own (`boundary`), and so on until no
//! boundary is left before the stamp. From `V33` a command more than `MAX_CATCH_UP_BOUNDARIES` counted boundaries
//! behind is deferred instead, once it has walked that many.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::corporate::boundary::Boundary;
use crate::corporate::{CorporateEntitlement, MAX_CATCH_UP_BOUNDARIES};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::work::{Outcome, Step, Task};
use crate::notes::MAX_NOTE_EPOCHS_PER_COMMAND;
use crate::protocol::ProtocolVersion;
use crate::types::Millis;

/// The corporate timeline under way to `target`, the command's stamp: from `V33` how many boundaries its bound counts
/// it has walked before the stamp, and where it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Timeline {
    pub(crate) target: Millis,
    #[serde(default)]
    pub(crate) walked: u64,
    pub(crate) stage: TimelineStage,
}

/// Where the corporate timeline is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TimelineStage {
    /// Reading the pending actions in id order for the next boundary: the last read, the earliest boundary of those
    /// read that have not failed, and the ones due at it, in id order.
    Discover {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        earliest: Option<Millis>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        due: Vec<String>,
    },
    /// A boundary under way.
    Boundary,
    /// Deferred: the check of the accounts the walked boundaries' fills touched under way.
    Deferred,
}

impl TimelineStage {
    /// The search for the next boundary, not begun.
    fn discover() -> Self {
        TimelineStage::Discover { after: None, earliest: None, due: Vec::new() }
    }
}

impl CorporateEntitlement {
    /// The action's next boundary: its previous close until it is captured, then its ex-date open.
    pub(crate) fn boundary(&self) -> Millis {
        if self.captured() { self.instruction.ex_open } else { self.instruction.previous_close }
    }
}

impl Engine {
    /// Whether, from `V33`, a command stamped `ts` would be deferred: more than `MAX_CATCH_UP_BOUNDARIES` distinct
    /// rollover and corporate boundaries precede `ts`, or from `V100` the notes have yet to accrue to more than
    /// `MAX_NOTE_EPOCHS_PER_COMMAND` staking epochs' ends by `ts`. The sequencer sequences `Tick`s while this holds,
    /// so no command is deferred.
    pub fn catch_up_pending(&self, ts: Millis) -> bool {
        if self.protocol_version < ProtocolVersion::V33 {
            return false;
        }
        // From `V100` more staking epochs' ends than `MAX_NOTE_EPOCHS_PER_COMMAND` to accrue the notes to defer it too.
        if self.protocol_version >= ProtocolVersion::V100 && self.note_epochs_behind(ts) > MAX_NOTE_EPOCHS_PER_COMMAND {
            return true;
        }
        let mut boundaries: BTreeSet<Millis> = self
            .pending_corporate()
            .filter(|(_, p)| p.failure.is_none())
            .flat_map(|(_, p)| [(!p.captured()).then_some(p.instruction.previous_close), Some(p.instruction.ex_open)])
            .flatten()
            .filter(|at| *at < ts)
            .collect();
        let mut rollover = self.next_rollover.zip(self.params.as_ref().map(|params| &params.rollover));
        while boundaries.len() <= MAX_CATCH_UP_BOUNDARIES {
            let Some((at, schedule)) = rollover.filter(|(at, _)| *at < ts) else { break };
            boundaries.insert(at);
            rollover = Some((schedule.next_after(at), schedule));
        }
        boundaries.len() > MAX_CATCH_UP_BOUNDARIES
    }

    /// Whether a command stamped `ts` would carry a mass event in its own events: the daily rollover, a MONKEY period
    /// close, a distribution epoch close or the notes' accrual to an epoch's end. The sequencer sequences a `Tick`
    /// first, so a client's reply holds only its own events.
    pub fn mass_event_due(&self, ts: Millis) -> bool {
        self.next_rollover.is_some_and(|at| at <= ts)
            || self.emission_close_due(ts)
            || self.staking_close_due(ts)
            || self.note_epochs_behind(ts) > 0
    }

    /// Starts the corporate timeline from `previous`, the engine's time before the command, to `target`, its stamp:
    /// it advances past boundaries at recorded prices, and target-time execution waits for the incoming quote.
    pub(crate) fn begin_timeline(&mut self, previous: Millis, target: Millis) -> Timeline {
        self.now = previous;
        Timeline { target, walked: 0, stage: TimelineStage::discover() }
    }

    /// One step of the corporate timeline: the next pending action read, a unit's end; once every one is read, the
    /// next boundary at or before the stamp called (`boundary`), from `V60` a weekend gap's start or reopening among
    /// them, though the `V33` bound does not count it; and once none is left, the time brought to the stamp, handing
    /// back whether the stamp's own adjustments call for a check of every account's margin. From `V33`, when more
    /// than `MAX_CATCH_UP_BOUNDARIES` counted boundaries precede the stamp, the walk stops at the next once it has
    /// walked that many, and once it has checked the accounts their fills touched, hands back none: the rest wait for
    /// later commands and this one does nothing else.
    pub(crate) fn step_timeline(
        &mut self,
        task: &mut Timeline,
        outcome: Option<Outcome>,
        events: &mut Events,
        stepping: bool,
    ) -> Step {
        match task.stage {
            TimelineStage::Boundary => {
                if let Some(adjusted) = outcome.and_then(Outcome::adjusted) {
                    return Step::Return(Outcome::CaughtUp(Some(adjusted)));
                }
                task.stage = TimelineStage::discover();
            }
            TimelineStage::Deferred => return Step::Return(Outcome::CaughtUp(None)),
            TimelineStage::Discover { .. } => {}
        }
        let TimelineStage::Discover { after, earliest, due } = &mut task.stage else { unreachable!("set above") };
        loop {
            let read = self.corporate_actions.next_after(after.as_ref());
            let Some((id, at)) =
                read.map(|(id, pending)| (id.clone(), pending.failure.is_none().then(|| pending.boundary())))
            else {
                break;
            };
            match (at, *earliest) {
                (Some(at), Some(first)) if at == first => due.push(id.clone()),
                (Some(at), first) if first.is_none_or(|first| at < first) => {
                    (*earliest, *due) = (Some(at), vec![id.clone()])
                }
                _ => {}
            }
            *after = Some(id);
            if stepping {
                return Step::Yield;
            }
        }
        let (earliest, due, target) = (*earliest, std::mem::take(due), task.target);
        let counted = earliest.into_iter().chain(self.next_rollover).filter(|at| *at <= target).min();
        // From `V60` a weekend gap's start and reopening are boundaries, though not ones the bound counts.
        let weekend = self.next_weekend_boundary().filter(|at| *at <= target);
        let Some(at) = counted.into_iter().chain(weekend).min() else {
            self.now = target;
            self.lapse_stress_floors(events);
            self.lapse_restrictions(events);
            return Step::Return(Outcome::CaughtUp(Some(false)));
        };
        if self.protocol_version >= ProtocolVersion::V33 && at < target && counted == Some(at) {
            if task.walked >= MAX_CATCH_UP_BOUNDARIES as u64 {
                events.push(Event::CatchUpDeferred { due: at });
                self.now = target;
                task.stage = TimelineStage::Deferred;
                // The boundaries it walked may have filled triggered orders and levels, whose accounts it checks.
                return self.begin_filled_check(None, events).map_or(Step::Return(Outcome::CaughtUp(None)), Step::Call);
            }
            task.walked += 1;
        }
        task.stage = TimelineStage::Boundary;
        let due = if earliest == Some(at) { due } else { Vec::new() };
        Step::Call(Task::Boundary(Boundary::new(at, at == target, due)))
    }
}
