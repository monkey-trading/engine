//! This module runs a command's early phase.
//!
//! The phase runs a benchmark batch's or an activation's action before catch-up, and an activation's migration. It
//! then closes the epochs that an activation changing the reserves ends. An activation's later units move `V114`'s
//! collections into leaves of their own, write `V116`'s count leaves and split the snapshots captured before `V118`
//! into their holders' leaves. They also build `V119`'s custody indexes and move `V123`'s parts of the remaining state
//! into leaves of their own.

use crate::admin::admin_event;
use crate::engine::Engine;
use crate::event::Event;
use crate::machine::{Flow, Progress, Run};
use crate::protocol::ProtocolVersion;
use crate::staking::StakingClose;

impl Engine {
    /// From `V23`, installs authenticated dated history before catch-up, without letting today's incoming quote price
    /// any earlier rollover or corporate boundary: a benchmark batch or an activation applies here. An activation,
    /// like a rejected benchmark batch, leaves every missed rollover and due corporate boundary to the next admitted
    /// command, which the node holds until the dated snapshot is in; a command the notes are behind on is deferred.
    /// An activation's checks and migrations run as its migration's steps (`Engine::early_activation`). From `V114`
    /// its activation's later units move the collections that take leaves of their own (`relayout`), once an
    /// activation that changes the reserves has closed the epochs ended, as the live path does, from `V116` they write
    /// the accounts' count leaves (`count_walk`), from `V118` they split the snapshots captured before it
    /// (`snapshot_walk`), and from `V119` they build the committed custody indexes (`custody_build`). For an activation
    /// that crosses `V123`, they then move the largest parts of the remaining state into leaves of their own
    /// (`lodging_walk`).
    pub(super) fn early(&mut self, run: &mut Run<'_>) -> Flow {
        if self.migration.is_some() {
            return self.early_activation(run);
        }
        if run.program.locals.staking.is_some() {
            return self.closing_epochs(run);
        }
        // The walks run once the epochs an activation closes are closed: the relayout first, then the count leaves,
        // then the snapshots, then the custody indexes, then the parts in leaves of their own.
        if self.relayout.is_some() {
            return self.relayout(run);
        }
        if self.counts_walk.is_some() {
            return self.count_walk(run);
        }
        if self.snapshot_split.is_some() {
            return self.snapshot_walk(run);
        }
        if self.custody_build_pending() {
            return self.custody_build(run);
        }
        if self.lodging.is_some() {
            return self.lodging_walk(run);
        }
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        let cmd = &run.cmd.cmd;
        let activation = cmd.is_activation() || run.program.locals.staking_activation;
        if cmd.is_benchmark_batch() || activation {
            let result = self.sequenced_admin(cmd, &mut run.events);
            // An activation's checks and migrations run as its migration's steps, from this unit on.
            if self.migration.is_some() {
                return self.early_activation(run);
            }
            return self.early_outcome(run, result);
        }
        self.after_early_outcome(run)
    }

    /// Takes the outcome of the benchmark batch or activation `early` applies; a staking activation that applies then
    /// closes the epochs ended under its rules, one account, award or staker a unit, before `after_early_outcome`.
    pub(crate) fn early_outcome(&mut self, run: &mut Run<'_>, result: Result<(), String>) -> Flow {
        let applied = result.is_ok();
        run.program.locals.early_outcome = Some(admin_event(result));
        if run.program.locals.staking_activation && applied {
            run.program.locals.staking = Some(StakingClose::default());
            return self.closing_epochs(run);
        }
        self.after_early_outcome(run)
    }

    /// Goes on closing the epochs a staking activation's rules close, then takes what follows its outcome.
    fn closing_epochs(&mut self, run: &mut Run<'_>) -> Flow {
        let close = run.program.locals.staking.as_mut().expect("an epoch close under way");
        let Progress::Done(()) = self.close_epochs(close, &mut run.events, run.stepping) else { return Flow::More };
        run.program.locals.staking = None;
        self.after_early_outcome(run)
    }

    /// What follows `early`'s outcome: an activation or a refused benchmark batch ends the command, after checking the
    /// accounts the catch-up's fills touched, and a command the notes are behind on is deferred.
    fn after_early_outcome(&mut self, run: &mut Run<'_>) -> Flow {
        let activation = run.cmd.cmd.is_activation() || run.program.locals.staking_activation;
        let early_outcome = &mut run.program.locals.early_outcome;
        if activation || matches!(early_outcome, Some(Event::AdminRejected { .. })) {
            self.check_filled_accounts(None, &mut run.events);
            run.events.extend(early_outcome.take());
            // From `V114` its activation moves the collections that take leaves of their own next, one a unit, from
            // `V116` it then writes the accounts' count leaves, one a unit, from `V118` it splits the snapshots
            // captured before it, one holder a unit, and from `V119` it builds the custody indexes, one item a unit. An
            // activation that crosses `V123` then moves the largest parts of the remaining state into leaves of their
            // own, one a unit. An activation that crosses `ProtocolVersion::NOTICE_LEAVES` then moves the markets'
            // pending listing notices into leaves of their own, one market in each unit.
            return if self.activation_walks() { Flow::More } else { Flow::Done };
        }
        if run.program.locals.notes_behind {
            self.defer_notes_catch_up(&mut run.events, early_outcome.take());
            return Flow::Done;
        }
        Flow::Next
    }

    /// From `V114`'s activation, in the units of its phase after the one that activates it, moves each entry of the
    /// collections that take leaves of their own into its leaf, one a unit, and ends the command once the last has
    /// moved (`merkle::relayout`), unless a later walk follows it. The last moved is the engine's, which the root
    /// commits, so the frame holds no cursor.
    fn relayout(&mut self, run: &mut Run<'_>) -> Flow {
        while let Some(more) = self.relayout_next() {
            if !more {
                // An activation that also takes `V116`, `V118` or `V119` runs their walks in the units after.
                return if self.activation_walks() { Flow::More } else { Flow::Done };
            }
            if run.stepping {
                return Flow::More;
            }
        }
        unreachable!("a relayout under way moves an entry")
    }

    /// From `V116`'s activation, in the units of its phase after the one that activates it, writes the count leaf of
    /// the next account with orders, markouts or bets, one a unit, and ends the command once none is left
    /// (`merkle::counts`), unless a later version's walk follows it. The walk's cursor is the engine's, which the root
    /// commits, so the frame holds none.
    fn count_walk(&mut self, run: &mut Run<'_>) -> Flow {
        while self.write_next_counts() {
            if run.stepping {
                return Flow::More;
            }
        }
        if self.activation_walks() { Flow::More } else { Flow::Done }
    }

    /// From `V118`'s activation, in the units of its phase after the one that activates it and the earlier versions'
    /// walks, moves each holder of a snapshot captured before it into the holder's own leaf, one a unit, and ends the
    /// command once the last has moved (`corporate::holdings`), unless `V119`'s custody build or `V123`'s move of parts
    /// follows it. The walk's place is the engine's, which the root commits, so the frame holds none.
    fn snapshot_walk(&mut self, run: &mut Run<'_>) -> Flow {
        while self.split_next_holder() {
            if run.stepping {
                return Flow::More;
            }
        }
        if self.activation_walks() { Flow::More } else { Flow::Done }
    }

    /// From `V119`'s activation, in the units of its phase after the one that activates it and the earlier versions'
    /// walks, builds the committed custody indexes, one item a unit, then names the exit terms' gaps, one a unit, and
    /// ends the command once the terms are set (`custody_indexes::build`), unless `V123`'s move of parts into leaves of
    /// their own follows it. The build's place is the engine's, which the root commits, so the frame holds no cursor.
    fn custody_build(&mut self, run: &mut Run<'_>) -> Flow {
        while let Some(more) = self.custody_build_next() {
            if !more {
                // An activation that also reaches `V123` moves the parts into leaves of their own in the units after.
                return if self.activation_walks() { Flow::More } else { Flow::Done };
            }
            if run.stepping {
                return Flow::More;
            }
        }
        unreachable!("a build under way takes an item")
    }

    /// Moves each of the largest parts of the remaining state into its own leaf, one part a unit (`merkle::lodging`).
    /// It runs at the activation of `V123`, in the units of its phase after the one that activates it and after the
    /// earlier versions' walks. At the activation of `ProtocolVersion::NOTICE_LEAVES`, it also moves each market's
    /// pending listing notice into its own leaf, one market in each unit. The command ends once the last part has
    /// moved. The engine stores the last part moved, and the root commits it, so the frame holds no cursor.
    fn lodging_walk(&mut self, run: &mut Run<'_>) -> Flow {
        while let Some(more) = self.lodging_next() {
            if !more {
                return Flow::Done;
            }
            if run.stepping {
                return Flow::More;
            }
        }
        unreachable!("a lodging under way moves a part")
    }

    /// Whether an activation's walk is still to run.
    fn activation_walks(&self) -> bool {
        self.relayout.is_some()
            || self.counts_walk.is_some()
            || self.snapshot_split.is_some()
            || self.custody_build_pending()
            || self.lodging.is_some()
    }
}
