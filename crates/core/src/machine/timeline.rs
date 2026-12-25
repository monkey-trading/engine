//! The corporate timeline's phases: the timeline to the command's stamp, and the close-outs and rollover at the stamp
//! after its prices, each a walk on the phase's work stack.

use crate::closeout::{CloseoutWalk, Site};
use crate::engine::Engine;
use crate::machine::work::Task;
use crate::machine::{Flow, Run};
use crate::protocol::ProtocolVersion;

impl Engine {
    /// From `V23` the corporate timeline to the command's stamp, one boundary a task (`corporate::Timeline`). From
    /// `V33` a gap of more than `MAX_CATCH_UP_BOUNDARIES` boundaries defers the command, reporting the outcome of a
    /// benchmark batch already applied, once the timeline has checked the accounts its boundaries' fills touched.
    pub(super) fn timeline(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        if run.program.work.is_empty() {
            let timeline = self.begin_timeline(run.program.locals.last_now, run.cmd.ts);
            run.program.work.tasks.push(Task::Timeline(timeline));
        }
        let Some(outcome) = self.finish_work(&mut run.program.work, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        let Some(margin) = outcome.caught_up() else {
            run.events.extend(run.program.locals.early_outcome.take());
            return Flow::Done;
        };
        run.program.locals.corporate_margin = margin;
        Flow::Next
    }

    /// From `V23`, the close-outs a corporate boundary's margin calls for, then a rollover due at the sequenced time,
    /// each a walk.
    pub(super) fn corporate_tail(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        let margin = run.program.locals.corporate_margin;
        let flow = self.walk_phase(run, |_, _| margin.then(|| Task::Closeouts(CloseoutWalk::new(Site::All))));
        if matches!(flow, Flow::More) || self.next_rollover != Some(self.now) {
            return flow;
        }
        // The rollover is due at the stamp once the check is done: its walk runs from the unit that ends the check,
        // and once it has run the next rollover is later.
        self.walk_phase(run, |engine, run| Some(Task::Rollover(engine.begin_rollover(&mut run.events))))
    }
}
