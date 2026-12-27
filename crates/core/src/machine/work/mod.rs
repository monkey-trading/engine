//! The walks a phase nests: a command's price consequences, its close-outs and fills, the walks an admin command's
//! action sets off, its post-fill checks and its markout pass, and the corporate timeline with its boundaries'
//! captures, dividends, splits and rollovers. Each walk is a task holding its own locals; a task that calls another
//! pushes it, and the one it called hands back what it did (`Outcome`). A unit ends where a task yields, after one
//! member of a walk: a market, an order, a level round's candidate, an account's close-out step, a markout a fill
//! matches or one the pass scores, a pending action the timeline reads, a holder a capture takes, a dividend checks,
//! pays or forgets, an account a split checks or scales or a rollover charges, and a markout a split checks or
//! scales. `Engine::apply` runs every task to its end in one call, as the engine ran these walks before they were
//! tasks, and a micro-step runs until the first task yields, its stack committed in the continuation.

mod shape;

pub(crate) use shape::in_bound;

use serde::{Deserialize, Serialize};

use crate::admin::walks::AdminWalks;
use crate::closeout::{CloseOut, CloseoutWalk, FilledCheck};
use crate::corporate::{Boundary, CaptureWalk, DividendWalk, SplitWalk, Timeline, TimelineWalk};
use crate::engine::Engine;
use crate::event::{Events, Fill, Reject};
use crate::execution::{
    Booking, CloseAllWalk, MultiOrderWalk, OcoTriggers, OrderFill, OrderTrigger, Placing, RestingWalk,
};
use crate::financing::RolloverWalk;
use crate::levels::{LevelFire, LevelRound};
use crate::machine::{Flow, Run};
use crate::markouts::MarkoutPass;
use crate::marks::Indices;
use crate::pre_open::Reopening;

/// A walk under way, with its locals.
// Unboxed on purpose: a phase nests a handful of tasks, and boxing each would add an allocation to every fill.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Task {
    /// Markets marked at new indices and what their marks set off (`marks::Indices`).
    Indices(Indices),
    /// A level round in one market (`levels::LevelRound`).
    LevelRound(LevelRound),
    /// One position's level firing (`levels::LevelFire`).
    LevelFire(LevelFire),
    /// The resting orders a price reaches in one market (`execution::RestingWalk`).
    Resting(RestingWalk),
    /// One resting order the price reaches (`execution::OrderTrigger`).
    Trigger(OrderTrigger),
    /// The accounts a close-out check closes out (`closeout::CloseoutWalk`).
    Closeouts(CloseoutWalk),
    /// One account's close-out (`closeout::CloseOut`).
    CloseOut(CloseOut),
    /// The accounts a command's fills touched, checked once they are done (`closeout::FilledCheck`).
    FilledCheck(FilledCheck),
    /// A fill's booking and the round trips it matches (`execution::Booking`).
    Book(Booking),
    /// A market order's fill (`execution::OrderFill`).
    OrderFill(OrderFill),
    /// A validated order, filled or rested (`execution::Placing`).
    Place(Placing),
    /// A close-all's entries (`execution::CloseAllWalk`).
    CloseAll(CloseAllWalk),
    /// A one-cancels-other pair's legs checked against the price (`execution::OcoTriggers`).
    Oco(OcoTriggers),
    /// A multi-leg order's legs (`execution::MultiOrderWalk`).
    Multi(Box<MultiOrderWalk>),
    /// A market's reopening from its pre-open window (`pre_open::Reopening`).
    Reopen(Reopening),
    /// The markout pass (`markouts::MarkoutPass`).
    Markouts(MarkoutPass),
    /// The walks an admin command's action set off, then its outcome (`admin::walks::AdminWalks`).
    Admin(AdminWalks),
    /// The corporate timeline to the command's stamp (`corporate::Timeline`).
    Timeline(Timeline),
    /// One boundary of the corporate timeline (`corporate::Boundary`).
    Boundary(Boundary),
    /// A pending action's capture at its previous close (`corporate::CaptureWalk`).
    Capture(CaptureWalk),
    /// A cash dividend at its ex-date open (`corporate::DividendWalk`).
    Dividend(DividendWalk),
    /// A split at its ex-date open (`corporate::SplitWalk`).
    Split(SplitWalk),
    /// A rollover's financing charge and close-out check (`financing::RolloverWalk`).
    Rollover(RolloverWalk),
}

/// What a task's step did.
// Unboxed on purpose, as `Task` is: a step hands back at most one task, and boxing it would allocate for each call.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Step {
    /// It took a member and has more: the unit ends here when stepping.
    Yield,
    /// It calls `Task`, whose first step runs in the same unit.
    Call(Task),
    /// It is done, handing its caller what it did, whose next step runs in the same unit.
    Return(Outcome),
}

/// What a task hands back to the task that called it.
#[derive(Debug)]
pub(crate) enum Outcome {
    Done,
    /// A booked fill (`Task::Book`).
    Booked(Box<Fill>),
    /// A market order the fill refused at its price (`Task::OrderFill`).
    Refused(Reject),
    /// A boundary walked (`Task::Boundary`): at the command's stamp, whether its adjustments call for a check of every
    /// account's margin.
    Boundary(Option<bool>),
    /// The corporate timeline walked (`Task::Timeline`): whether the stamp's adjustments call for a check of every
    /// account's margin, or none when the command is deferred, and from `V120` what it walked, deferred or not, as the
    /// horizon guard reads it.
    CaughtUp(Option<bool>, Option<TimelineWalk>),
}

/// A phase's walks under way, innermost last.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Work {
    pub(crate) tasks: Vec<Task>,
}

impl Work {
    /// Whether no walk is under way.
    pub(crate) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

impl Outcome {
    /// The fill a booking handed back.
    pub(crate) fn booked(self) -> Fill {
        let Outcome::Booked(fill) = self else { panic!("a booking hands back its fill") };
        *fill
    }

    /// Whether a boundary at the command's stamp found adjustments that call for a margin check; none from any other.
    pub(crate) fn adjusted(self) -> Option<bool> {
        if let Outcome::Boundary(adjusted) = self { adjusted } else { None }
    }

    /// What the corporate timeline handed back: whether the stamp's adjustments call for a margin check, or none when
    /// the command is deferred, the deferral too from any other outcome; and what it walked.
    pub(crate) fn caught_up(self) -> (Option<bool>, Option<TimelineWalk>) {
        if let Outcome::CaughtUp(margin, walked) = self { (margin, walked) } else { (None, None) }
    }
}

impl Engine {
    /// Runs `work` to its end, or when stepping until a task yields: whether it is done.
    pub(crate) fn run_work(&mut self, work: &mut Work, events: &mut Events, stepping: bool) -> bool {
        self.finish_work(work, events, stepping).is_some()
    }

    /// Runs `work` as `run_work` does, handing back, once it is done, what the walk it began with handed back.
    pub(crate) fn finish_work(&mut self, work: &mut Work, events: &mut Events, stepping: bool) -> Option<Outcome> {
        let mut outcome = None;
        while let Some(task) = work.tasks.last_mut() {
            match self.step_task(task, outcome.take(), events, stepping) {
                Step::Yield if stepping => return None,
                Step::Yield => {}
                Step::Call(child) => work.tasks.push(child),
                Step::Return(done) => {
                    work.tasks.pop();
                    outcome = Some(done);
                }
            }
        }
        Some(outcome.unwrap_or(Outcome::Done))
    }

    /// Runs `task` to its end at once: for a walk its caller does not step through.
    pub(crate) fn run_task(&mut self, task: Task, events: &mut Events) {
        let mut work = Work { tasks: vec![task] };
        self.run_work(&mut work, events, false);
    }

    /// Runs a phase's walks: `start` gives the first, when the phase has none under way, then they run to their
    /// end, or when stepping until a task yields. The phase is done once its walks are.
    pub(crate) fn walk_phase(
        &mut self,
        run: &mut Run<'_>,
        start: impl FnOnce(&mut Self, &mut Run<'_>) -> Option<Task>,
    ) -> Flow {
        if run.program.work.is_empty() {
            let Some(task) = start(self, run) else { return Flow::Next };
            run.program.work.tasks.push(task);
        }
        if self.run_work(&mut run.program.work, &mut run.events, run.stepping) { Flow::Next } else { Flow::More }
    }

    /// One step of `task`, given what the task it called handed back.
    fn step_task(&mut self, task: &mut Task, outcome: Option<Outcome>, events: &mut Events, stepping: bool) -> Step {
        match task {
            Task::Indices(indices) => self.step_indices(indices),
            Task::LevelRound(round) => self.step_level_round(round, outcome, events, stepping),
            Task::LevelFire(fire) => self.step_level_fire(fire, outcome, events),
            Task::Resting(walk) => self.step_resting(walk, outcome, stepping),
            Task::Trigger(trigger) => self.step_trigger(trigger, outcome, events),
            Task::Closeouts(walk) => self.step_closeouts(walk, outcome, stepping),
            Task::CloseOut(close_out) => self.step_close_out(close_out, outcome, events, stepping),
            Task::FilledCheck(check) => self.step_filled_check(check, outcome, events),
            Task::Book(booking) => self.step_booking(booking),
            Task::OrderFill(fill) => self.step_order_fill(fill, outcome, events),
            Task::Place(placing) => self.step_placing(placing, outcome, events),
            Task::CloseAll(walk) => self.step_close_all(walk, outcome, events),
            Task::Oco(oco) => self.step_oco(oco, outcome),
            Task::Multi(walk) => self.step_multi(walk, events, stepping),
            Task::Reopen(reopening) => self.step_reopening(reopening, outcome, events, stepping),
            Task::Markouts(pass) => self.step_markouts(pass),
            Task::Admin(walks) => self.step_admin_walks(walks, events),
            Task::Timeline(timeline) => self.step_timeline(timeline, outcome, events, stepping),
            Task::Boundary(boundary) => self.step_boundary(boundary, outcome, events, stepping),
            Task::Capture(capture) => self.step_capture(capture, events, stepping),
            Task::Dividend(dividend) => self.step_dividend(dividend, events, stepping),
            Task::Split(split) => self.step_split(split, events, stepping),
            Task::Rollover(rollover) => self.step_rollover(rollover, events, stepping),
        }
    }
}
