//! Opt-in local Anvil scenario over `node::run`; no production configuration enables these hooks.

mod admission;
pub(crate) mod client;
mod custody_audit;
mod custody_indexes;
mod exit;
pub(crate) mod exit_log;
mod exit_wallet;
mod flows;
mod guardian;
mod handover;
mod interval_links;
mod keys;
mod link_takeover;
pub(crate) mod node;
mod ports;
pub(crate) mod rpc;
pub(crate) mod services;
mod stamps;
mod standby;
mod sub_accounts;
mod supersession;
mod window;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::config::{CustodyProvider, FeedProvider, NodeConfig, TeeProvider};

pub(crate) const CHILD_CONFIG: &str = "ENGINE_WITHDRAWAL_SCENARIO_CHILD_CONFIG";
pub(crate) const CHILD_FEED: &str = "ENGINE_WITHDRAWAL_SCENARIO_CHILD_FEED";
pub(crate) const CHILD_ALERTS: &str = "ENGINE_WITHDRAWAL_SCENARIO_CHILD_ALERTS";
/// `new-key`, or `predecessor=<host:port>`: the child's one-off choice of keys.
const CHILD_KEYS: &str = "ENGINE_WITHDRAWAL_SCENARIO_CHILD_KEYS";
/// The child's stand-in launch measurement, as `--mock-launch-digest` takes it.
pub(crate) const CHILD_LAUNCH_DIGEST: &str = "ENGINE_WITHDRAWAL_SCENARIO_CHILD_LAUNCH_DIGEST";
/// Runs the child as the standby for the operator in effect, following its stream.
const CHILD_STANDBY: &str = "ENGINE_WITHDRAWAL_SCENARIO_CHILD_STANDBY";
pub(crate) const CHILD_TEST: &str = "sequencer::withdrawal_scenario::node_child";
/// The file beside a scenario child's config naming the version it holds its log at (`held_version`).
pub(crate) const HELD_VERSION: &str = "activates_up_to";

/// The version a scenario child holds its log at, below its operator's, while a file `activates_up_to` naming it sits
/// beside the child's config; `None` in any other process.
pub(crate) fn held_version() -> Option<ProtocolVersion> {
    let config = PathBuf::from(std::env::var_os(CHILD_CONFIG)?);
    let text = std::fs::read_to_string(config.parent()?.join(HELD_VERSION)).ok()?;
    serde_json::from_value(serde_json::Value::String(text.trim().to_owned())).ok()
}

#[derive(Deserialize, Serialize)]
struct Barrier {
    account: AccountId,
    nonce: u64,
}

/// Blocks the armed child after RAM approval and before the first command log append.
/// Error cases:
/// - the test barrier cannot be read or its reached marker cannot be synced
pub(crate) fn before_approval_log(sequenced: &Sequenced, events: &[Event]) -> anyhow::Result<()> {
    let request = match &sequenced.cmd {
        Command::Withdraw { account, auth: Some(auth), .. } => Some((*account, auth.nonce)),
        Command::AccessWithdraw { request, .. } => request.auth.as_ref().map(|auth| (request.account, auth.nonce)),
        _ => None,
    };
    let Some((account, nonce)) = request else { return Ok(()) };
    if !events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. })) {
        return Ok(());
    }
    let Some(config) = std::env::var_os(CHILD_CONFIG) else { return Ok(()) };
    let config = PathBuf::from(config);
    let dir = config.parent().context("scenario config parent")?;
    let arm = dir.join("barrier.arm");
    let bytes = match std::fs::read(&arm) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let expected: Barrier = serde_json::from_slice(&bytes)?;
    if expected.account != account || expected.nonce != nonce {
        return Ok(());
    }
    let mut reached = OpenOptions::new().write(true).create_new(true).open(dir.join("barrier.reached"))?;
    reached.write_all(&serde_json::to_vec(sequenced)?)?;
    reached.sync_all()?;
    // The parent must SIGKILL this actual node process; the approval has not entered its log.
    loop {
        std::thread::park_timeout(Duration::from_secs(1));
    }
}

/// Whether the scenario has armed this child to stop at its next checkpoint that closes an interval
/// (`hold_before_interval_checkpoint`).
pub(crate) fn interval_armed() -> bool {
    scenario_file("interval.arm")
}

/// Whether the scenario has this child withhold every checkpoint for now, as a restart's wait for its first
/// reconciliation does, however soon that reconciliation comes.
pub(crate) fn checkpoints_withheld() -> bool {
    scenario_file("interval.withhold")
}

/// Whether the file `name` sits beside this scenario child's config.
fn scenario_file(name: &str) -> bool {
    let config = std::env::var_os(CHILD_CONFIG).map(PathBuf::from);
    config.and_then(|config| Some(config.parent()?.join(name))).is_some_and(|file| file.exists())
}

/// Blocks the armed child at its checkpoint that closes an interval at `seq`, once its log holds the command durably
/// and before the checkpoint entry, as a crash between the two leaves the log.
/// Error cases:
/// - the reached marker cannot be written or synced
pub(crate) fn hold_before_interval_checkpoint(seq: u64) -> anyhow::Result<()> {
    let config = PathBuf::from(std::env::var_os(CHILD_CONFIG).context("a scenario child")?);
    let dir = config.parent().context("scenario config parent")?;
    let mut reached = OpenOptions::new().write(true).create_new(true).open(dir.join("interval.reached"))?;
    reached.write_all(seq.to_string().as_bytes())?;
    reached.sync_all()?;
    // The parent must SIGKILL this actual node process; the checkpoint has not entered its log.
    loop {
        std::thread::park_timeout(Duration::from_secs(1));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-withdrawals.sh runs the parent only"]
async fn dev_scenario_signed_withdrawals_and_fifo() -> anyhow::Result<()> {
    timeout(Duration::from_secs(900), async {
        flows::payments_and_crashes().await?;
        flows::shortfall_and_fifo().await?;
        window::window_and_cap().await?;
        supersession::a_refused_checkpoint_is_superseded().await?;
        interval_links::a_missing_link_is_rebuilt().await?;
        link_takeover::a_new_key_starts_from_a_link().await?;
        guardian::pause_and_retirement().await
    })
    .await
    .context("whole withdrawal scenario exceeded fifteen minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-key-lifecycle.sh runs the parent only"]
async fn dev_scenario_key_lifecycle() -> anyhow::Result<()> {
    timeout(Duration::from_secs(900), keys::key_lifecycle())
        .await
        .context("the key lifecycle scenario exceeded fifteen minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-exit.sh runs the parent only"]
async fn dev_scenario_exit_against_the_last_posted_root() -> anyhow::Result<()> {
    timeout(Duration::from_secs(600), exit::exit_against_the_last_posted_root())
        .await
        .context("the exit scenario exceeded ten minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-custody-indexes.sh runs the parent only"]
async fn dev_scenario_custody_indexes_exit_proof() -> anyhow::Result<()> {
    timeout(Duration::from_secs(600), custody_indexes::exit_proof_from_the_committed_indexes())
        .await
        .context("the custody indexes exit scenario exceeded ten minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-sub-accounts.sh runs the parent only"]
async fn dev_scenario_sub_accounts_and_the_exit() -> anyhow::Result<()> {
    // It waits out a ten-minute MONKEY period in real time.
    timeout(Duration::from_secs(1_500), sub_accounts::sub_accounts_and_the_exit())
        .await
        .context("the sub-accounts scenario exceeded twenty-five minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-standby-operator.sh runs the parent only"]
async fn dev_scenario_a_standby_takes_over_from_a_failed_operator() -> anyhow::Result<()> {
    timeout(Duration::from_secs(900), standby::standby_takes_over())
        .await
        .context("the standby takeover scenario exceeded fifteen minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local Anvil end-to-end; scripts/dev-operator-handover.sh runs the parent only"]
async fn dev_scenario_an_elected_operator_takes_over() -> anyhow::Result<()> {
    timeout(Duration::from_secs(1_500), handover::elected_operator_takes_over())
        .await
        .context("the operator handover scenario exceeded twenty-five minutes")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "child entry point; launched only by the local withdrawal scenario"]
async fn node_child() -> anyhow::Result<()> {
    let path = PathBuf::from(std::env::var_os(CHILD_CONFIG).context("scenario child config is required")?);
    let mut cfg = NodeConfig::load(&path)?;
    if std::env::var_os(CHILD_STANDBY).is_some() {
        ensure!(cfg.tee.provider == TeeProvider::Mock, "local mock TEE only");
        ensure!(cfg.custody.provider == CustodyProvider::Evm && cfg.custody.chain_id == 31337, "local Anvil only");
        let alerts = std::env::var(CHILD_ALERTS).context("scenario alert webhook")?;
        ensure!(alerts.starts_with("http://127.0.0.1:"), "scenario alert webhook is loopback only");
        let telemetry = crate::telemetry::init_telemetry(&cfg, |name| {
            (name == "ENGINE_ALERTS_CRITICAL_URL").then(|| alerts.clone())
        })?;
        // On the heap: the node's future is large, and this test thread's stack is not.
        return Box::pin(crate::standby::run(cfg, telemetry, crate::KeyStart::default())).await;
    }
    ensure!(
        cfg.tee.provider == TeeProvider::Mock && (cfg.tee.use_published_mock_key || cfg.tee.sealing.is_some()),
        "local mock signer only: the published key, or the stand-in for sealing"
    );
    let mock_launch_digest = match std::env::var(CHILD_LAUNCH_DIGEST) {
        Ok(text) => Some(crate::parse_launch_digest(&text).map_err(anyhow::Error::msg)?),
        Err(_) => None,
    };
    let keys = match std::env::var(CHILD_KEYS).ok().as_deref() {
        None => crate::KeyStart { mock_launch_digest, ..Default::default() },
        Some("new-key") => crate::KeyStart { new_key: true, mock_launch_digest, ..Default::default() },
        Some(other) => {
            let address = other.strip_prefix("predecessor=").context("unknown scenario key start")?;
            crate::KeyStart { predecessor: Some(address.to_owned()), mock_launch_digest, ..Default::default() }
        }
    };
    ensure!(cfg.custody.provider == CustodyProvider::Evm && cfg.custody.chain_id == 31337, "local Anvil only");
    let endpoint = std::env::var(CHILD_FEED).context("scenario feed endpoint")?;
    ensure!(endpoint.starts_with("ws://127.0.0.1:"), "scenario feed is loopback only");
    let alerts = std::env::var(CHILD_ALERTS).context("scenario alert webhook")?;
    ensure!(alerts.starts_with("http://127.0.0.1:"), "scenario alert webhook is loopback only");
    // Production config still enforces venue-owned WSS domains. Only this test child substitutes
    // a loopback Bitstamp server after validation, keeping the real feed parser and node wiring.
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.feeds.venues = Some(toml::from_str(&format!(
        "timeout='5s'\nreconnect_min='40ms'\nreconnect_max='200ms'\nstale_after='3s'\nmin_quote_spacing='10ms'\n\
         ping_interval='1s'\nmax_delay='3s'\n\
         [[connections]]\nvenue='bitstamp'\nurl={endpoint:?}\nsymbols=[{{market=1,symbol='btcusd'}}]"
    ))?);
    let telemetry =
        crate::telemetry::init_telemetry(&cfg, |name| (name == "ENGINE_ALERTS_CRITICAL_URL").then(|| alerts.clone()))?;
    // On the heap: the node's future is large, and this test thread's stack is not.
    Box::pin(crate::node::run_with_cpu(cfg, telemetry, None, keys)).await
}
