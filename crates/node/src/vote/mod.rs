//! `engine vote`: a staker's voter in the price challenges of `contracts/src/PriceVote.sol`, a process of its own beside
//! `engine watch`, outside the enclave and holding no key of the node's. It reads the watcher's config, whose `[vote]`
//! section names the vote contract and the staker's own account, and the copy of the log the watcher keeps, which it
//! never writes. For each challenge it decides whether the named quote lay outside its asset class's tolerance around
//! its venue's published prices (`decide`), keeps the decision and its salt (`store`), commits and reveals; and for
//! every challenge, voted in or not, it resolves or closes it once the contract allows, then settles its own commitment
//! and those whose slash pays its pool, and claims; a claim credits its USDC in the bond escrow, which it then pays out
//! to its own account (`voter`). `engine vote --show <id>` prints a kept decision.
//!
//! The chain is read through the custody providers as a strict-majority quorum at one agreed block a poll, as the
//! watcher reads it, and its calls go to every provider (`chain`). Alerts: Critical `vote_unrevealed` while a
//! commitment's reveal has not landed with less than a quarter of its window left, Warning `vote_failed` for a step
//! that failed, Warning `vote_abstained` for a challenge whose venue the voter cannot read, Warning `vote_balance_low`,
//! and Critical `vote_stopped` when the process stops.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, ensure};
use clap::Args;
use tokio::time::{Instant, sleep};
use tracing::{error, info, warn};

use crate::custody::WatchReader;
use crate::telemetry::{Telemetry, init_worker_telemetry};
use crate::watch::WatchConfig;

pub(crate) mod chain;
mod config;
pub(crate) use self::config::load_venues;
pub use self::config::{AlpacaSource, MassiveSource, PublicSource, SourcesSection, VoterSection};
pub(crate) mod copy;
pub(crate) mod decide;
pub(crate) mod sources;
mod store;
#[cfg(test)]
pub(crate) mod tests;
mod voter;

pub(crate) use self::voter::Voter;

/// How long the alerts already logged get to be delivered after a shutdown signal.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

#[derive(Args)]
pub struct VoteArgs {
    /// The watcher's config, whose `[vote]` section configures the voter.
    #[arg(short, long)]
    config: PathBuf,
    /// Accept plain HTTP to loopback, for development against stand-ins. Refused in a production build.
    #[arg(long)]
    allow_mock: bool,
    /// Print the decision kept for challenge `<ID>` and exit.
    #[arg(long, value_name = "ID")]
    show: Option<u64>,
}

/// `run` on a multi-threaded runtime of its own.
/// Error cases:
/// - the runtime cannot be built, or see `run`
pub fn run_blocking(args: VoteArgs) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(args))
}

/// Runs the voter until a shutdown signal or until alert routing stops, then delivers the alerts already logged; with
/// `--show`, prints a kept decision instead.
/// Error cases:
/// - `--allow-mock` in a production build, the config has no `[vote]` or does not load, or with `--show` the voter
///   keeps no decision of the challenge
/// - a webhook variable, the outbox, the metrics listener, the voter's account, its sources, the node config or its
///   store cannot be loaded or opened, or alert routing stops
pub async fn run(args: VoteArgs) -> anyhow::Result<()> {
    ensure!(!(args.allow_mock && cfg!(feature = "production")), "--allow-mock is refused in a production build");
    let cfg = WatchConfig::load(&args.config, args.allow_mock)?;
    let section = cfg.vote.as_ref().context("the config has no [vote] section")?;
    if let Some(id) = args.show {
        println!("{}", store::show(&cfg.data_dir.join("vote"), id)?);
        return Ok(());
    }
    let Telemetry { metrics, alerts, pages_critical } =
        init_worker_telemetry(&cfg.logging.level, &cfg.alerts.critical, &cfg.alerts.warning, |var| {
            std::env::var(var).ok()
        })?;
    if !pages_critical {
        ensure!(args.allow_mock, "no alerts.critical webhook: nobody would be paged for an unrevealed commitment");
        warn!("no alerts.critical webhook: Critical alerts are only logged");
    }
    let listener = match &section.metrics {
        Some(listen) => Some(crate::metrics::bind(listen.listen).await?),
        None => None,
    };
    let mut routing = alerts.spawn(cfg.alerts.episode_quiet, &section.outbox).await?;
    // Ends an episode a previous run's `vote_stopped` left open in the outbox.
    info!(alert_resolved = "vote_stopped", "the voter started");
    let voting = async {
        match listener {
            Some(listener) => crate::metrics::alongside(listener, metrics, vote(&cfg, section)).await,
            None => vote(&cfg, section).await,
        }
    };
    let outcome = tokio::select! {
        result = voting => result,
        stopped = routing.stopped() => Err(stopped),
        () = crate::watch::shutdown_signal() => Ok(()),
    };
    if let Err(e) = &outcome {
        error!(alert = "vote_stopped", "the voter stopped, so its commitments go unrevealed: {e:#}");
    }
    routing.drain(SHUTDOWN_GRACE).await;
    outcome
}

/// Opens the voter and votes forever.
/// Error cases:
/// - the voter's account, the custody section, the node config, a source's key or the store does not load
async fn vote(cfg: &WatchConfig, section: &VoterSection) -> anyhow::Result<()> {
    let account = self::config::account(cfg, section)?;
    let address = account.address;
    let chain = WatchReader::connect_as(&cfg.custody, cfg.log_heads, "vote").context("the custody quorum")?;
    let mut voter = Voter::open(section, &cfg.data_dir, account, chain)?;
    info!(account = %address, contract = %section.contract, "the voter follows the price challenges");
    loop {
        let started = Instant::now();
        voter.step().await;
        sleep(section.poll_interval.saturating_sub(started.elapsed())).await;
    }
}
