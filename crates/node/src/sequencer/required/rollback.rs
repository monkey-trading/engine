//! The resumption after a rollback: a start that cut its log back to a checkpoint, or a promoted member's to its
//! predecessor's last seal, dropping commands after it, sequences `ResumeAfterRollback` naming the checkpoint before
//! any other command, so the engine records the rollback for clients and every market reopens through its pre-open
//! window (`engine_core::pre_open`).

use std::path::Path;

use engine_core::Engine;
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::pre_open::Rollback;
use engine_core::protocol::ProtocolVersion;
use tracing::{info, warn};

use crate::sequencer::Sequencer;
use crate::sequencer::genesis::HORIZON_REFUSAL;
use crate::standby::Standing;

/// The version from which the engine records a rollback.
const ROLLBACK_FROM: ProtocolVersion = ProtocolVersion::V112;

impl Sequencer {
    /// Queues the record that this start resumed from a log cut back to `rollback`'s checkpoint: it runs ahead of
    /// every other command once trusted time admits a stamp, with no catch-up or benchmark hold before it
    /// (`runs_alone`), and only under a version that records one, which the stamp reads (`resumption_due`).
    /// Error cases:
    /// - the engine refuses the record, or the log cannot be written
    pub fn resume_after_rollback(&mut self, rollback: Rollback) -> anyhow::Result<()> {
        let (checkpoint, from_ms, to_ms) = (rollback.checkpoint_seq, rollback.from_ms, rollback.to_ms);
        info!(
            checkpoint,
            from_ms, to_ms, "resuming after a rollback: every market reopens through its pre-open window"
        );
        self.sequence_required("the resumption after a rollback", vec![Command::ResumeAfterRollback(rollback)])
    }

    /// Whether the log runs a version that records a rollback, so a resumption sequenced now applies.
    pub fn records_rollbacks(&self) -> bool {
        self.engine.protocol_version() >= ROLLBACK_FROM
    }

    /// Records `rollback`, kept beside the log in `dir` since its cut, once it stands against the log this sequencer
    /// recovered (`standby::rollback_standing`), and removes the record once the log holds it, or when it does not
    /// stand: overtaken by a log that went on past its cut, as when its resumption came under a version that records
    /// none, or refused, which only a host's change to it gives, under Warning `rollback_record_refused`. A record the
    /// log records, one a later rollback the log records replaces, and a promotion's that its start never named
    /// (`standby::unnamed`) go before any read of the log, which may no longer hold their anchor.
    /// Error cases:
    /// - the log cannot be read, the record cannot be removed, or the engine refuses the resumption
    pub fn resume_kept_rollback(&mut self, dir: &Path, rollback: Rollback) -> anyhow::Result<()> {
        let checkpoint = rollback.checkpoint_seq;
        if records(&self.engine, &rollback) {
            info!(checkpoint, "the log records the rollback kept beside it");
            return crate::standby::clear_rollback(dir);
        }
        if superseded(&self.engine, &rollback) {
            info!(checkpoint, "a later rollback the log records replaces the one kept beside it");
            return crate::standby::clear_rollback(dir);
        }
        if crate::standby::unnamed(&rollback) {
            info!(checkpoint, "the promotion's cut kept beside the log names no root: its start never took it up");
            return crate::standby::clear_rollback(dir);
        }
        match crate::standby::rollback_standing(dir, &rollback)? {
            Standing::Stands => return self.resume_after_rollback(rollback),
            Standing::Overtaken => info!(checkpoint, "the log went on past the rollback kept beside it, unrecorded"),
            Standing::Refused => warn!(
                alert = "rollback_record_refused",
                checkpoint, "the rollback kept beside the log does not stand against it"
            ),
        }
        crate::standby::clear_rollback(dir)
    }
}

/// Whether `cmd` runs with no catch-up and no benchmark hold before it: the resumption after a rollback, which the
/// engine applies alone, so nothing is processed before the markets are in their pre-open windows.
pub(in crate::sequencer) fn runs_alone(cmd: &Command) -> bool {
    matches!(cmd, Command::ResumeAfterRollback(_))
}

/// Whether the resumption `cmd` is due on `engine` as it stands at its stamp: under a version that records a
/// rollback, while the log does not already record it. One that is not due is dropped from the queue.
pub(in crate::sequencer) fn resumption_due(engine: &Engine, cmd: &Command) -> bool {
    let Command::ResumeAfterRollback(rollback) = cmd else { return true };
    if engine.protocol_version() < ROLLBACK_FROM {
        info!(checkpoint = rollback.checkpoint_seq, "resuming after a rollback under a version that records none");
        return false;
    }
    !records(engine, rollback)
}

/// The reason `events` give for refusing a required command: an admin refusal, a resumption's or the dispute's
/// horizon's.
pub(in crate::sequencer) fn refusal(events: &[Event]) -> Option<&str> {
    events.iter().find_map(|event| match event {
        Event::AdminRejected { reason } | Event::RollbackRefused { reason } => Some(reason.as_str()),
        Event::TraceHorizonRefused { .. } => Some(HORIZON_REFUSAL),
        _ => None,
    })
}

/// Whether `engine` records a rollback its log resumed from at a later stamp than `rollback`'s anchor command: the log
/// went on past that anchor, so `rollback` no longer describes it. A rollback still to be recorded follows every
/// resumption its log holds, since its cut kept none after its anchor.
fn superseded(engine: &Engine, rollback: &Rollback) -> bool {
    engine.rollback().is_some_and(|held| held.resumed_at_ms > rollback.from_ms)
}

/// Whether `engine` records `rollback` as the last rollback its log resumed from.
fn records(engine: &Engine, rollback: &Rollback) -> bool {
    engine.rollback().is_some_and(|held| {
        (held.checkpoint_seq, held.checkpoint_root, held.from_ms, held.to_ms)
            == (rollback.checkpoint_seq, rollback.checkpoint_root, rollback.from_ms, rollback.to_ms)
    })
}
