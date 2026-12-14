//! Persisted recovery starts only after the authenticated chain anchor passes.

use anyhow::{anyhow, bail};
use engine_core::emissions::{EmissionSchedule, Emissions};
use engine_core::staking::StakingConfig;
use tokio::sync::watch;
use tracing::error;

use crate::checkpoints::minter_schedule::{MinterPredatesCap, check_recorded};
use crate::checkpoints::setup::Setup;
use crate::checkpoints::{CheckpointChain, Poster};
use crate::config::NodeConfig;
use crate::custody::{ContractTerms, GovernanceRecord, RecordReader, StakingTerms, StakingTermsRefused};
use crate::log::Checkpoint;
use crate::node::ready::Ready;
use crate::sequencer::ReplayedLog;

/// Reads the emission schedule the configured minter was deployed with, its period budget and start, through the
/// custody quorum at a final block, and refuses a log that records another: entitlements past the cap could never be
/// claimed, and the minter would release MONKEY on another schedule than the engine allocates it. Runs before
/// anything is written.
/// Error cases:
/// - custody is not EVM, so no minter is configured, or the minter cannot be read, as when the providers disagree
///   (alert `checkpoint_startup_failed`)
/// - see `check_minter`
pub(super) async fn emission_preflight(
    cfg: &NodeConfig,
    recorded: Option<&Emissions>,
) -> anyhow::Result<EmissionSchedule> {
    let read = match &cfg.custody.evm {
        Some(evm) => crate::custody::minter::read(&cfg.custody, evm.minter).await,
        None => Err(anyhow!("checkpoint custody is not EVM")),
    };
    check_minter(read, recorded)
}

/// `read`, the minter's emission schedule, once the log's recorded schedule matches it.
/// Error cases:
/// - `read` failed (alert `checkpoint_startup_failed`)
/// - the minter has no emissions start, as one deployed before it capped mints at the released emissions (alert
///   `minter_outdated`)
/// - the log records emissions with another period budget or start (alert `emission_schedule_mismatch`)
pub(super) fn check_minter(
    read: anyhow::Result<EmissionSchedule>,
    recorded: Option<&Emissions>,
) -> anyhow::Result<EmissionSchedule> {
    let minter = read.inspect_err(|e| match e.downcast_ref::<MinterPredatesCap>() {
        Some(_) => error!(alert = "minter_outdated", "refusing to serve: {e:#}"),
        None => error!(alert = "checkpoint_startup_failed", "refusing to serve: {e:#}"),
    })?;
    held_schedule(Some(minter), recorded)?;
    Ok(minter)
}

/// `held`, the schedule a member's start read from the minter before it connected (`Ready`), once the log's recorded
/// schedule, which the start's catch-up and tail may have added since, matches it, with no read of the chain.
/// Error cases:
/// - the log records emissions with another period budget or start (alert `emission_schedule_mismatch`)
pub(super) fn held_schedule(
    held: Option<EmissionSchedule>,
    recorded: Option<&Emissions>,
) -> anyhow::Result<Option<EmissionSchedule>> {
    if let Some(minter) = held {
        check_recorded(minter, recorded)
            .inspect_err(|e| error!(alert = "emission_schedule_mismatch", "refusing to serve: {e:#}"))?;
    }
    Ok(held)
}

/// Refuses a log that records, or a config whose genesis would record, a staking config with another
/// epoch or cooldown than the configured staking contract holds, and a configured staking contract the
/// configured registry did not deploy: the engine's epochs would close on a schedule the contract's
/// cooldown does not cover, and neither side can change. Nothing is read without a staking contract to
/// compare with or a config to compare. Runs before anything is written.
/// Error cases:
/// - the contract cannot be read (alert `checkpoint_startup_failed`)
/// - the configured registry deployed another staking contract, or the log's or the genesis's epoch or
///   cooldown differs from the contract's (alert `staking_terms_mismatch`)
pub(super) async fn staking_preflight(
    terms: Option<&StakingTerms>,
    recorded: Option<&StakingConfig>,
    genesis: Option<&StakingConfig>,
) -> anyhow::Result<()> {
    let Some(terms) = terms else { return Ok(()) };
    if recorded.is_none() && genesis.is_none() {
        return Ok(());
    }
    read_terms(Some(terms), recorded, genesis).await.map(drop)
}

/// `staking_preflight`, but always reading the contract's terms when there is a contract, and
/// returning them: a member's start keeps them to check the staking config its tail introduces
/// (`check_held`).
/// Error cases:
/// - see `staking_preflight`
pub(super) async fn read_terms(
    terms: Option<&StakingTerms>,
    recorded: Option<&StakingConfig>,
    genesis: Option<&StakingConfig>,
) -> anyhow::Result<Option<ContractTerms>> {
    let Some(terms) = terms else { return Ok(None) };
    let first = if recorded.is_none() && genesis.is_some() { "the config's genesis" } else { "the log" };
    // One read of the contract, so both configs are compared with the values of one admitted quorum.
    let held = terms.read().await.map_err(|refused| refuse(first, refused))?;
    check_held(held, recorded, genesis)?;
    Ok(Some(held))
}

/// Refuses a log or genesis staking config that differs from `held`, the terms read before, with no
/// read of the chain.
/// Error cases:
/// - the log's or the genesis's epoch or cooldown differs (alert `staking_terms_mismatch`)
pub(super) fn check_held(
    held: ContractTerms,
    recorded: Option<&StakingConfig>,
    genesis: Option<&StakingConfig>,
) -> anyhow::Result<()> {
    for (source, config) in [("the log", recorded), ("the config's genesis", genesis)] {
        let Some(config) = config else { continue };
        held.check(config).map_err(|refused| refuse(source, refused))?;
    }
    Ok(())
}

/// Raises the alert `refused` calls for and names `source` in the error.
fn refuse(source: &str, refused: StakingTermsRefused) -> anyhow::Error {
    match &refused {
        StakingTermsRefused::Differs(_) => {
            error!(alert = "staking_terms_mismatch", "refusing to serve: {source}: {refused}");
        }
        StakingTermsRefused::Unread(_) => {
            error!(alert = "checkpoint_startup_failed", "refusing to serve: {source}: {refused}");
        }
    }
    anyhow::anyhow!("{source}: {refused}")
}

/// Refuses to start when the configured sub-account factory, read through the custody quorum at a final block,
/// is not the one the config names: the node would record it in the log, and the engine would derive every
/// sub-account's address, which the exit pays, from it. Every start checks it, on a log that recorded the factory
/// too. With mock custody the config's values stand. Runs before anything is written.
/// Error cases:
/// - the factory cannot be read (alert `checkpoint_startup_failed`)
/// - the factory's or its implementation's runtime code hashes to another value than the config pins, or its
///   implementation's clone init-code hash, or an address it derives, differs from the config's (alert
///   `sub_account_factory_mismatch`)
pub(crate) async fn sub_account_preflight(cfg: &NodeConfig) -> anyhow::Result<()> {
    let Some(configured) = cfg.custody.sub_accounts.filter(|_| cfg.custody.evm.is_some()) else { return Ok(()) };
    check_factory(&configured, crate::custody::sub_accounts::read(&cfg.custody, configured.factory).await)
}

/// Refuses the configured factory unless `read`, the chain's answers, is one and agrees with it.
/// Error cases:
/// - `read` failed (alert `checkpoint_startup_failed`)
/// - it names other code, another implementation's init-code hash or another derivation (alert
///   `sub_account_factory_mismatch`)
pub(super) fn check_factory(
    configured: &crate::config::SubAccountsSection,
    read: anyhow::Result<crate::custody::sub_accounts::FactoryReading>,
) -> anyhow::Result<()> {
    let reading = read.inspect_err(|e| {
        error!(alert = "checkpoint_startup_failed", "refusing to serve: reading the sub-account factory: {e:#}");
    })?;
    if let Some(reason) = reading.refusal(configured) {
        error!(alert = "sub_account_factory_mismatch", "refusing to serve: {reason}");
        bail!(reason);
    }
    Ok(())
}

/// Refuses to start when the schedule's governance record, read through the custody quorum as the custody
/// watcher reads it, names another vote or fault proof contract than the config: the sequencer would record
/// the config's in the log, and every start on that log would refuse the recorded one. Nothing is read without
/// `reader`, which needs a vote or fault proof contract configured. Runs before anything is written, and
/// returns the record read, against which the sequencer checks each such write again.
/// Error cases:
/// - the record cannot be read (alert `checkpoint_startup_failed`)
/// - it names another vote or fault proof contract than the config (alert `governance_record_mismatch`)
pub(crate) async fn governance_preflight(reader: Option<&RecordReader>) -> anyhow::Result<Option<GovernanceRecord>> {
    let Some(reader) = reader else { return Ok(None) };
    let record = reader.read().await.inspect_err(|e| {
        error!(
            alert = "checkpoint_startup_failed",
            "refusing to serve: reading the schedule's governance record: {e:#}"
        );
    })?;
    let (vote, fault_proof) = reader.configured();
    if let Some(reason) = record.refusal(vote, fault_proof) {
        error!(alert = "governance_record_mismatch", "refusing to serve: {reason}");
        bail!(reason);
    }
    Ok(Some(record))
}

/// The minter's emission schedule and the staking terms the API checks emission schedules and
/// `InitStaking` against, after refusing a `log` or genesis that records others, and, with a vote or fault
/// proof contract configured, where the schedule's governance record is published to the sequencer, seeded
/// with the one read now. A member's start read the contract's terms and the record before it connected
/// (`ready`), so it compares the final replica's config with them and reads nothing now: an `InitStaking`
/// in the catch-up or the tail is checked too.
/// Error cases:
/// - the staking contract's or the record's reader cannot be built (see `StakingTerms::connect` and
///   `RecordReader::connect`)
/// - see `emission_preflight`, `staking_preflight`, `sub_account_preflight` and `governance_preflight`
pub(super) async fn chain_terms(
    cfg: &NodeConfig,
    ready: Option<&Ready>,
    setup: Option<&Setup>,
    log: &ReplayedLog,
) -> anyhow::Result<(Option<EmissionSchedule>, Option<StakingTerms>, Option<watch::Sender<GovernanceRecord>>)> {
    // The API also refuses an emission schedule other than the minter's. A member's start read the minter before it
    // connected (`ready`), and checks the final log against it without another read.
    let minter_schedule = match (ready, setup) {
        (Some(ready), _) => held_schedule(ready.minter_schedule, log.emissions())?,
        (None, Some(_)) => Some(emission_preflight(cfg, log.emissions()).await?),
        (None, None) => None,
    };
    // Nor may the log or the genesis carry a staking config the staking contract does not hold: a
    // member's start read the terms before it connected (`ready`), and checks the final log against
    // them without another read.
    let staking_terms = StakingTerms::connect(&cfg.custody)?;
    match ready.and_then(|ready| ready.staking_terms) {
        Some(held) => check_held(held, log.staking_config(), cfg.genesis.staking.as_ref())?,
        None if ready.is_none() => {
            staking_preflight(staking_terms.as_ref(), log.staking_config(), cfg.genesis.staking.as_ref()).await?;
        }
        None => {}
    }
    // Nor may it record a vote or fault proof contract the schedule's governance record does not name, nor a
    // sub-account factory the chain does not hold; a member's start read both before it connected.
    let record = match ready {
        Some(ready) => ready.governance_record,
        None => {
            sub_account_preflight(cfg).await?;
            governance_preflight(RecordReader::connect(&cfg.custody)?.as_ref()).await?
        }
    };
    Ok((minter_schedule, staking_terms, record.map(|record| watch::channel(record).0)))
}

/// Authorizes opening or repairing history only after custody rollback and signer checks.
/// Error cases:
/// - anchor, signer, or authorized history recovery fails
#[cfg(test)]
pub(super) async fn finish_preflight<R: CheckpointChain>(
    plan: crate::history::HistoryPlan,
    checkpoint: Option<(&Poster<R>, Option<&Checkpoint>)>,
    recovery: Option<(
        &crate::sequencer::ReplayedLog,
        &crate::sequencer::SequencerConfig<'_>,
        engine_core::types::AccountId,
    )>,
) -> anyhow::Result<crate::history::History> {
    authorize(checkpoint, recovery, false).await?;
    plan.finish().inspect_err(|e| error!(alert = "history_recovery_failed", "refusing to serve: {e:#}"))
}

/// Finishes all independent recovery checks before any history, catalog or append mutation. With
/// `anchored`, the vault already authenticated the anchor, before a member connected for its tail
/// (`ready`), and nothing here reads the chain.
/// Error cases:
/// - pure recovery, reserved-work or independently finalized anchor validation fails
pub(super) async fn authorize<R: CheckpointChain>(
    checkpoint: Option<(&Poster<R>, Option<&Checkpoint>)>,
    recovery: Option<(
        &crate::sequencer::ReplayedLog,
        &crate::sequencer::SequencerConfig<'_>,
        engine_core::types::AccountId,
    )>,
    anchored: bool,
) -> anyhow::Result<()> {
    if let Some((log, cfg, signer)) = recovery {
        log.validate_recovery(cfg, signer)
            .inspect_err(|e| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}"))?;
        if let Some((poster, _)) = checkpoint {
            let reserved = poster
                .chain
                .reserved_checkpoint()
                .inspect_err(|e| error!(alert = "checkpoint_startup_failed", "refusing to serve: {e:#}"))?;
            log.validate_submission(cfg.checkpoint_parent, reserved.as_ref())
                .inspect_err(|e| error!(alert = "checkpoint_startup_failed", "refusing to serve: {e:#}"))?;
        }
    }
    if let Some((poster, anchor)) = checkpoint.filter(|_| !anchored) {
        poster
            .startup(anchor)
            .await
            .inspect_err(|e| error!(alert = "checkpoint_startup_failed", "refusing to serve: {e:#}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod emission_tests;
#[cfg(test)]
mod governance_tests;
#[cfg(test)]
mod staking_tests;
#[cfg(test)]
mod sub_account_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod unscanned;
