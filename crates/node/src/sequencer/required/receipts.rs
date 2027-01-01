//! This module sends the record that a log under vault custody accepts deposits only as custody receipts. The node
//! sends `RequireDepositReceipts` right before the activation that reads it. That activation is the node's own or a
//! passed vote's, and no command falls between the two.

use anyhow::bail;
use engine_core::command::{AdminCommand, Command};
use engine_core::types::Millis;
use tracing::info;

use crate::sequencer::Sequencer;
use crate::sequencer::genesis::rejection;

impl Sequencer {
    /// Returns `RequireDepositReceipts` when the node should send it right before `activation`. Returns `None`
    /// otherwise. The node sends it only when all of these hold:
    /// - the config's custody is the vault's;
    /// - `activation` activates `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` or a later version;
    /// - the log runs an earlier version;
    /// - the log does not record it yet.
    fn receipts_record(&self, activation: &AdminCommand) -> Option<Command> {
        let version = match activation {
            AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. } => {
                *version
            }
            _ => return None,
        };
        let below = !self.engine.protocol_version().checks_deposit_receipts();
        let due = self.vault_custody && version.checks_deposit_receipts() && below;
        (due && !self.engine.records_deposit_receipts_required())
            .then_some(Command::Admin(AdminCommand::RequireDepositReceipts))
    }

    /// Returns whether the node sends the record right before `cmd` (`receipts_record`). Such an activation waits
    /// behind a benchmark hold, because the record runs a catch-up that would pay a due rollover before the snapshot.
    pub(in crate::sequencer) fn sends_receipts_record(&self, cmd: &Command) -> bool {
        matches!(cmd, Command::Admin(activation) if self.receipts_record(activation).is_some())
    }

    /// Stamps the record at `ts` right before `activation`, when the activation reads it (`receipts_record`). Returns
    /// whether the sequencer went on stamping. A frozen or fenced sequencer stamps nothing, and the activation then
    /// waits too.
    /// Error cases:
    /// - the log cannot be written
    /// - the engine rejects the record
    pub(in crate::sequencer) fn record_receipts_before(
        &mut self,
        ts: Millis,
        activation: &AdminCommand,
    ) -> anyhow::Result<bool> {
        let Some(record) = self.receipts_record(activation) else { return Ok(true) };
        info!(seq = self.next_seq, ?activation, "recording that deposits need custody receipts");
        let Some(events) = self.stamp(ts, record)? else { return Ok(false) };
        if let Some(reason) = rejection(&events) {
            bail!("recording that deposits need custody receipts: rejected: {reason}");
        }
        Ok(true)
    }
}
