//! What a start queues before any other command: the config's toxicity weighting on an older log's parameters,
//! the newest protocol version, the genesis, and the record of a rollback a cut back to a checkpoint, or a promotion's
//! to its predecessor's last seal, made.

use anyhow::Context;
use engine_core::emissions::EmissionSchedule;
use engine_core::pre_open::Rollback;
use tracing::error;

use crate::clock::Clock;
use crate::config::NodeConfig;
use crate::sequencer::Sequencer;

/// Queues the config's toxicity notional weighting on parameters an older log set, which the latest version needs,
/// the activation of the newest version, the genesis, and the record of `rollback`, the rollback kept beside the log
/// (`Sequencer::resume_kept_rollback`): first, on a log that already records rollbacks, so no command the start
/// queues processes a market before its window, and otherwise once the activation has applied. Each waits, like any
/// command, for a stamp trusted time admits.
/// On an empty log, whose listings in force will be the genesis's, it first holds the feeds' connections to the genesis
/// listings under Critical `feed_source_mismatch` (`NodeConfig::refuse_genesis_source_mismatch`).
/// Error cases:
/// - on an empty log, a connection contradicts a genesis listing, or a production build's leaves a source unconnected
/// - the config names no toxicity notional weighting
/// - the engine refuses the weighting, an activation, a genesis command or the rollback's record, the log cannot
///   be written, or the rollback kept beside it cannot be read or removed
pub(crate) async fn queue(
    cfg: &NodeConfig,
    seq: &mut Sequencer,
    minter_schedule: Option<EmissionSchedule>,
    clock: &dyn Clock,
    mut rollback: Option<Rollback>,
) -> anyhow::Result<()> {
    if seq.last_seq().is_none() {
        cfg.refuse_genesis_source_mismatch(cfg!(feature = "production"))
            .inspect_err(|e| error!(alert = "feed_source_mismatch", "refusing to start: {e:#}"))?;
    }
    if seq.records_rollbacks() {
        resume(cfg, seq, rollback.take())?;
    }
    let weighting = cfg.genesis.params.toxicity.notional.context("genesis.params.toxicity.notional")?;
    seq.carry_toxicity_notional(weighting)
        .and_then(|()| seq.activate_protocol())
        .inspect_err(|e| error!(alert = "protocol_activation_failed", "refusing to serve: {e:#}"))?;
    crate::carry::boot::genesis(cfg, seq, minter_schedule, clock).await?;
    resume(cfg, seq, rollback)
}

/// Queues the record of `rollback`, if any, under Critical `rollback_resumption_failed` when it fails.
fn resume(cfg: &NodeConfig, seq: &mut Sequencer, rollback: Option<Rollback>) -> anyhow::Result<()> {
    let Some(rollback) = rollback else { return Ok(()) };
    seq.resume_kept_rollback(&cfg.node.log_dir, rollback)
        .inspect_err(|e| error!(alert = "rollback_resumption_failed", "refusing to serve: {e:#}"))
}

/// The rollback a promoted member's cut to its predecessor's last seal kept beside the copy, if any, with the state
/// root its replica stands at when it ends at the seal, the state the member resumes from.
/// Error cases:
/// - the record cannot be read or rewritten
pub(super) fn promoted_rollback(
    cfg: &NodeConfig,
    replica: &mut crate::node::member::Replica,
) -> anyhow::Result<Option<Rollback>> {
    let Some(kept) = crate::standby::kept_rollback(&cfg.node.log_dir)? else { return Ok(None) };
    let tip = replica.follower.replica().last_seq();
    crate::standby::named_rollback(&cfg.node.log_dir, kept, tip, || replica.follower.state_root()).map(Some)
}
