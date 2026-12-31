//! The watcher's config: one TOML file, loaded and validated once at startup. It holds no key and no
//! secret of the node's, only the deployment to watch (its chain, vault and LogHeads contract and the
//! custody providers it reads them through), the operators whose log it follows, where alerts go, the input proof
//! whose rules it judges each checkpoint's input counters by and, for a watcher that proves what it finds, its own
//! submitting account's key file and the recipient of its rewards.

use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::{Address, U256};
use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use serde::Deserialize;

use crate::config::{CustodyProvider, CustodySection, LoggingSection, MetricsSection, OutboxSection, WebhookRoute};
use crate::ct_watch::endpoint_url;

/// The watcher's whole config file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchConfig {
    /// Where the watcher keeps its copy of the log, the signed heads it has seen and its progress. Nothing
    /// in it is trusted on restart: the copy replays and the progress only says how far the vault's events
    /// were all matched.
    pub data_dir: PathBuf,
    /// How often the chain is read, and so how long after a posting a page can come.
    #[serde(with = "humantime_serde", default = "default_poll_interval")]
    pub poll_interval: Duration,
    /// How long a posted checkpoint's, or head's, commands may be missing from a copy that holds every command
    /// the operator has before `watch_log_missing` pages.
    #[serde(with = "humantime_serde", default = "default_log_grace")]
    pub log_grace: Duration,
    /// The LogHeads contract of the deployment.
    pub log_heads: Address,
    /// The deployment's `InputProof`, which the vault names among its dispute contracts. Present, the watcher judges
    /// each checkpoint the vault accepts by the input counters its copy holds at the checkpoint's seq, against the
    /// contracts the input proof resolves, and pages `watch_inputs_false` for each fault the input proof would strike;
    /// with `[prove]`, it also keeps each checkpoint with the input proof and proves each fault.
    #[serde(default)]
    pub input_proof: Option<Address>,
    /// The deployment's chain and vault, and the RPC providers read as a strict-majority quorum: the node's
    /// own `[custody]` section, of which only `chain_id`, `vault` and `[custody.evm]`'s providers, tags,
    /// `start_block`, `max_block_range` and `rpc_timeout` are read.
    pub custody: CustodySection,
    pub follow: FollowSection,
    pub logging: LoggingSection,
    /// The operator listener for `GET /metrics`. Keep it off any public interface.
    pub metrics: MetricsSection,
    pub alerts: WatchAlerts,
    /// Present, the watcher proves on chain each conflict it holds between two artefacts of one signer epoch, and
    /// collects the rewards of its proofs; absent, it only pages.
    #[serde(default)]
    pub prove: Option<ProveSection>,
    /// The `Availability` contract whose published ranges the copy is held to, and, with a challenger, the ranges the
    /// watcher challenges; none when absent.
    pub availability: Option<crate::watch::availability::AvailabilityWatch>,
    /// The `ReplayDispute` game, in which the watcher challenges each root its replay does not reach and, with
    /// `defend`, defends each it does; none when absent.
    pub dispute: Option<crate::watch::dispute::DisputeWatch>,
    /// The price voter's account and sources, which `engine vote` acts on and both processes check at load; none when
    /// absent.
    #[serde(default)]
    pub vote: Option<crate::vote::VoterSection>,
    /// The quote check. When it is present, the watcher records the trading server's venue sources itself. The
    /// watcher then checks every venue quote in the log against its record and the venues' published history. When it
    /// is absent, the watcher checks no quote.
    #[serde(default)]
    pub quotes: Option<crate::watch::quotes::QuotesSection>,
}

/// What a watcher that proves needs: the fault proof contract, its own submitting account and where its rewards go.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProveSection {
    /// The deployment's `FaultProof` contract, which the vault names among its dispute contracts.
    pub fault_proof: Address,
    /// The file that holds the submitting account's secp256k1 private key in hex. The account is the watcher's own,
    /// funded with ETH for gas: never an operator's key or a trading server's.
    pub key_file: PathBuf,
    /// The address each proof commits its reward to, and that `FaultProof.settle` pays.
    pub recipient: Address,
    /// The balance below which `watch_balance_low` fires, in ether, e.g. `"0.05"`.
    #[serde(deserialize_with = "crate::config::ether")]
    pub min_balance: U256,
    /// Present, the watcher reads v2 answers and frames clients hand it from a file; absent, it takes none.
    #[serde(default)]
    pub client: Option<ClientSection>,
}

/// Where clients hand a watcher that proves their v2 answers and frames.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSection {
    /// The file clients append their v2 answers and frames to, one JSON line each (`watch::client`), read at every
    /// poll.
    pub answers: PathBuf,
}

/// Whose log is followed.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowSection {
    /// The API origins of every operator that may hold the keys, tried in turn: the stream and archive of
    /// the one serving the vault's signer are followed. Every frame verifies against the signer the vault
    /// records, so an origin that serves anything else is refused.
    pub operators: Vec<String>,
    /// Archive mirrors, tried before the operators for what a backfill needs.
    #[serde(default)]
    pub mirrors: Vec<String>,
    /// The public origin of the archive's bucket, `https://host`: the operator's own `[archive].public_url`. A
    /// backfill reads it before the mirrors and the operators, and a watcher that starts when no operator serves
    /// reads the log from it alone, through the newest checkpoint the vault accepted that it holds.
    #[serde(default)]
    pub bucket: Option<String>,
    /// The id of the ML-DSA-65 key the operators' attestation names, as `engine verify-attestation` prints it:
    /// the stream's chain points verify under it. When it is absent, the watcher reads the id that the vault stores for
    /// its current signer epoch. It reads the id when it starts, and again at each poll that finds a new signer epoch,
    /// as after a promotion moves the vault's signer to another key.
    #[serde(default)]
    pub pq_key_id: Option<B256>,
    /// Accept an operator's self-signed or private-CA certificate. Development only; a production build
    /// refuses it.
    #[serde(default)]
    pub danger_accept_invalid_certs: bool,
}

/// Where alerts go: the node's `[alerts]` shape without the settings only the node uses.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchAlerts {
    pub outbox: OutboxSection,
    /// An alert that repeats with no resolve line pages again only after it has been quiet this long.
    #[serde(with = "humantime_serde")]
    pub episode_quiet: Duration,
    /// Where Critical alerts are posted. Required unless the watcher runs with `--allow-mock`.
    pub critical: Option<WebhookRoute>,
    /// Where Warning alerts are posted.
    pub warning: Option<WebhookRoute>,
}

/// Five seconds.
pub(super) fn default_poll_interval() -> Duration {
    Duration::from_secs(5)
}

/// Two minutes.
pub(super) fn default_log_grace() -> Duration {
    Duration::from_secs(120)
}

impl WatchConfig {
    /// Loads and validates the config at `path`. `allow_mock` also accepts plain HTTP to a loopback address
    /// and a certificate check that is off, which only a dev setup uses.
    /// Error cases:
    /// - the file cannot be read or parsed, or a value fails its structural checks
    pub fn load(path: &Path, allow_mock: bool) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Self = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate(allow_mock).with_context(|| format!("validating {}", path.display()))?;
        Ok(cfg)
    }

    /// Checks the intervals, the custody section, the operators and the alert routes.
    /// Error cases:
    /// - an interval is zero, the quiet interval does not exceed the poll interval, or the grace is shorter
    ///   than the poll interval
    /// - custody is not EVM, names fewer than three providers, or has a zero range, interval or timeout, or
    ///   its vault does not parse
    /// - no operator is named, a URL is not HTTPS (or loopback HTTP with `allow_mock`) or carries
    ///   credentials
    /// - a production build is given `danger_accept_invalid_certs`
    /// - a webhook route names no environment variable
    /// - `[prove]` names a zero fault proof contract or recipient, or a zero minimum balance
    /// - `input_proof` is the zero address
    /// - `[vote]` fails its checks (`VoterSection::validate`)
    /// - `[quotes]` fails its checks (`QuotesSection::validate`)
    pub(super) fn validate(&self, allow_mock: bool) -> anyhow::Result<()> {
        ensure!(!self.data_dir.as_os_str().is_empty(), "data_dir is empty");
        ensure!(
            !self.poll_interval.is_zero() && !self.log_grace.is_zero(),
            "poll_interval and log_grace must be positive"
        );
        ensure!(self.log_grace >= self.poll_interval, "log_grace must be at least poll_interval");
        // Open alerts are asserted on every poll, so the quiet interval must outlast the gap between polls, or
        // each assertion would page again.
        ensure!(self.alerts.episode_quiet > self.poll_interval, "alerts.episode_quiet must exceed poll_interval");
        ensure!(self.custody.provider == CustodyProvider::Evm, "a watcher reads the chain: custody.provider is evm");
        let evm = self.custody.evm.as_ref().context("custody.provider = \"evm\" needs a [custody.evm] section")?;
        crate::config::check_providers(&evm.providers, "custody.evm.providers")?;
        ensure!(
            evm.max_block_range > 0 && evm.rpc_timeout > Duration::ZERO,
            "custody.evm.max_block_range and rpc_timeout must be non-zero"
        );
        self.custody.vault.parse::<Address>().context("custody.vault")?;
        ensure!(!self.follow.operators.is_empty(), "follow.operators names no operator");
        for origin in self.follow.operators.iter().chain(&self.follow.mirrors).chain(&self.follow.bucket) {
            endpoint_url(origin, allow_mock).with_context(|| format!("follow origin {origin}"))?;
        }
        ensure!(
            !self.follow.danger_accept_invalid_certs || (allow_mock && !cfg!(feature = "production")),
            "follow.danger_accept_invalid_certs needs --allow-mock, and is refused in a production build"
        );
        self.alerts.outbox.validate().context("alerts.outbox")?;
        if let Some(availability) = &self.availability {
            availability.validate()?;
        }
        if let Some(vote) = &self.vote {
            vote.validate(self, allow_mock)?;
        }
        if let Some(quotes) = &self.quotes {
            quotes.validate(allow_mock)?;
        }
        // A watcher runs outside the enclave, so no bundle delivers a secret to it.
        for route in [&self.alerts.critical, &self.alerts.warning].into_iter().flatten() {
            ensure!(
                route.url_env.is_some() && route.url_secret.is_none(),
                "an alerts route takes url_env: the watcher has no delivered secrets"
            );
        }
        ensure!(self.input_proof.is_none_or(|contract| !contract.is_zero()), "input_proof is the zero address");
        if let Some(prove) = &self.prove {
            ensure!(!prove.fault_proof.is_zero(), "prove.fault_proof is the zero address");
            ensure!(
                !prove.recipient.is_zero(),
                "prove.recipient is the zero address: a reward would be paid to nobody"
            );
            ensure!(!prove.min_balance.is_zero(), "prove.min_balance must be non-zero");
        }
        Ok(())
    }
}
