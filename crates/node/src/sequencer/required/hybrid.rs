//! The operator's hybrid key at the node: the version a config's operator activates, and when the node records the
//! config's ML-DSA-65 key id beside the operator the log records, so that the pair never splits.

use anyhow::bail;
use engine_core::Engine;
use engine_core::auth::Operator;
use engine_core::command::{AdminCommand, Command};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Millis;
use tracing::info;

use super::activation_commands;
use crate::sequencer::Sequencer;
use crate::sequencer::genesis::rejection;

/// The version from which the operator signs with both halves of its hybrid key, which needs the log to record
/// its ML-DSA-65 key's id first: a node whose config names no `operator.pq_public_key` activates no version from it
/// on, so its log stays with the operator's ECDSA key alone.
pub(crate) const HYBRID_OPERATOR_FROM: ProtocolVersion = ProtocolVersion::V108;

/// The last version before `HYBRID_OPERATOR_FROM`.
pub(super) const BEFORE_HYBRID: ProtocolVersion = ProtocolVersion::V107;

/// The newest version a node whose config names `operator` activates: the latest, or with no ML-DSA-65 key id the
/// last before `HYBRID_OPERATOR_FROM`, which needs one recorded.
pub(crate) fn latest_for(operator: Operator) -> ProtocolVersion {
    if operator.pq_key_id.is_some() { ProtocolVersion::LATEST } else { BEFORE_HYBRID }
}

/// `SetOperatorPqKey` with `operator`'s ML-DSA-65 key id, while the log records `operator`'s own address with no id
/// and no rotation is pending, which the engine requires so that the pair never splits; `None` otherwise, as for a
/// successor's config whose address no handover has yet given the key.
pub(super) fn pq_key_record(engine: &Engine, operator: Operator) -> Option<Command> {
    let (recorded, pq_key_id) = (engine.operator()?, operator.pq_key_id?);
    let pairs = recorded.pq_key_id.is_none() && recorded.address == operator.address;
    let address = operator.address;
    (pairs && engine.operator_bounds().rotation.is_none())
        .then_some(Command::Admin(AdminCommand::SetOperatorPqKey { address, pq_key_id }))
}

impl Sequencer {
    /// Records the config's ML-DSA-65 key id and activates the version that needs it, once the log can take them
    /// (`pq_key_record`) and the start's activation is done: as when a handover has given the config's address the key,
    /// or a pending rotation has applied. Both wait while a benchmark hold waits on a due rollover, since the id's
    /// catch-up would pay it. While votes govern the activation, the vote's carries the id (`record_before_vote`).
    /// Error cases:
    /// - the log cannot be written
    /// - the engine refuses either command
    pub(super) fn activate_hybrid_operator(&mut self, ts: Millis) -> anyhow::Result<()> {
        let latest = latest_for(self.operator);
        if !self.required.is_empty() || self.engine.protocol_version() >= latest || latest < HYBRID_OPERATOR_FROM {
            return Ok(());
        }
        // The id applies as an admin command, whose catch-up would pay a due rollover before the hold's snapshot.
        let held = self.benchmark_sync && self.engine.next_rollover().is_some_and(|next| next <= ts);
        if held
            || self.engine.protocol_version() < BEFORE_HYBRID
            || self.engine.governed_at(&AdminCommand::ActivateProtocol { version: latest }, ts)
        {
            return Ok(());
        }
        for cmd in activation_commands(&self.engine, &self.client_auth, self.operator, Vec::new()) {
            info!(seq = self.next_seq, ?cmd, "activating the operator's hybrid key");
            let Some(events) = self.stamp(ts, cmd)? else { return Ok(()) };
            if let Some(reason) = rejection(&events) {
                bail!("activating the operator's hybrid key: rejected: {reason}");
            }
        }
        Ok(())
    }

    /// Before a passed vote's `command` that activates `HYBRID_OPERATOR_FROM` or later, on a log that records no
    /// ML-DSA-65 key id, records the config's (`pq_key_record`), so that the id and the version arrive together. With
    /// none to record, the vote's activation is refused for want of it.
    /// Error cases:
    /// - the log cannot be written
    /// - the engine refuses the record
    pub(in crate::sequencer) fn record_before_vote(
        &mut self,
        ts: Millis,
        command: &AdminCommand,
    ) -> anyhow::Result<()> {
        let activates =
            matches!(command, AdminCommand::ActivateProtocol { version } if *version >= HYBRID_OPERATOR_FROM);
        let Some(record) = pq_key_record(&self.engine, self.operator).filter(|_| activates) else { return Ok(()) };
        if let Some(events) = self.stamp(ts, record)?
            && let Some(reason) = rejection(&events)
        {
            bail!("recording the operator's ML-DSA-65 key id: rejected: {reason}");
        }
        Ok(())
    }
}
