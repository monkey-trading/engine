//! The resumption after a rollback: a start that cut its log back to a checkpoint, dropping commands after it,
//! sequences `ResumeAfterRollback` naming the checkpoint before any other command, so the engine records the
//! rollback for clients and every market reopens through its pre-open window (`engine_core::pre_open`).

use engine_core::command::Command;
use engine_core::pre_open::Rollback;
use engine_core::protocol::ProtocolVersion;
use tracing::info;

use crate::sequencer::Sequencer;

/// The version from which the engine records a rollback.
const ROLLBACK_FROM: ProtocolVersion = ProtocolVersion::V112;

impl Sequencer {
    /// Queues the record that this start resumed from a log cut back to `rollback`'s checkpoint, under a version
    /// that records one: it runs ahead of every other command once trusted time admits a stamp, with no catch-up
    /// or benchmark hold before it (`runs_alone`). Under an earlier version the log carries no record.
    /// Error cases:
    /// - the engine refuses the record, or the log cannot be written
    pub fn resume_after_rollback(&mut self, rollback: Rollback) -> anyhow::Result<()> {
        let (checkpoint, from_ms, to_ms) = (rollback.checkpoint_seq, rollback.from_ms, rollback.to_ms);
        if self.queued_version() < ROLLBACK_FROM {
            info!(checkpoint, from_ms, to_ms, "resuming after a rollback under a version that records none");
            return Ok(());
        }
        info!(
            checkpoint,
            from_ms, to_ms, "resuming after a rollback: every market reopens through its pre-open window"
        );
        self.sequence_required("the resumption after a rollback", vec![Command::ResumeAfterRollback(rollback)])
    }
}

/// Whether `cmd` runs with no catch-up and no benchmark hold before it: the resumption after a rollback, which the
/// engine applies alone, so nothing is processed before the markets are in their pre-open windows.
pub(in crate::sequencer) fn runs_alone(cmd: &Command) -> bool {
    matches!(cmd, Command::ResumeAfterRollback(_))
}
