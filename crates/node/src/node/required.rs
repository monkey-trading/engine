//! What a start queues before any other command: the config's toxicity weighting on an older log's parameters,
//! the newest protocol version, the genesis, and the record of a rollback the start's takeover cut made.

use anyhow::Context;
use engine_core::emissions::EmissionSchedule;
use engine_core::pre_open::Rollback;
use tracing::error;

use crate::clock::Clock;
use crate::config::NodeConfig;
use crate::sequencer::Sequencer;

/// Queues, in order, the config's toxicity notional weighting on parameters an older log set, which the latest
/// version needs, the activation of the newest version, the genesis, and the record of `rollback`
/// (`Sequencer::resume_after_rollback`). Each waits, like any command, for a stamp trusted time admits.
/// Error cases:
/// - the config names no toxicity notional weighting
/// - the engine refuses the weighting, an activation, a genesis command or the rollback's record, or the log
///   cannot be written
pub(super) async fn queue(
    cfg: &NodeConfig,
    seq: &mut Sequencer,
    minter_schedule: Option<EmissionSchedule>,
    clock: &dyn Clock,
    rollback: Option<Rollback>,
) -> anyhow::Result<()> {
    let weighting = cfg.genesis.params.toxicity.notional.context("genesis.params.toxicity.notional")?;
    seq.carry_toxicity_notional(weighting)
        .and_then(|()| seq.activate_protocol())
        .inspect_err(|e| error!(alert = "protocol_activation_failed", "refusing to serve: {e:#}"))?;
    crate::carry::boot::genesis(cfg, seq, minter_schedule, clock).await?;
    if let Some(rollback) = rollback {
        seq.resume_after_rollback(rollback)
            .inspect_err(|e| error!(alert = "rollback_resumption_failed", "refusing to serve: {e:#}"))?;
    }
    Ok(())
}
