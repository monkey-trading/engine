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

use crate::config::{
    CloudCredentials, CustodyProvider, CustodySection, LoggingSection, MetricsSection, OutboxSection, ProverSection,
    WebhookRoute,
};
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
    /// the operator has before `watch_log_missing` pages. It is also how long the watcher measures the copy's pace
    /// toward a posted checkpoint. The watcher then judges whether, at that pace, the copy reaches the checkpoint in
    /// time for a challenge (`check`).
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

/// Says where clients hand a watcher that proves their v2 answers and frames.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSection {
    /// The file that clients append their v2 answers and frames to, one JSON line each (`watch::client`). The watcher
    /// reads it at every poll.
    pub answers: PathBuf,
    /// When this is set, the watcher also serves `POST /v1/evidence` over HTTPS and appends each answer or frame that
    /// verifies to the file (`watch::submit`). When it is absent, the watcher reads only what clients append
    /// themselves.
    #[serde(default)]
    pub listen: Option<ListenSection>,
}

/// Describes the HTTPS route on which a watcher accepts clients' v2 answers and frames (`watch::submit`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListenSection {
    /// The address that the route listens on. Port 0 picks a free port, which tests read back.
    pub address: std::net::SocketAddr,
    /// The PEM file of the certificate chain that the route serves, leaf first.
    pub certificate: PathBuf,
    /// The PEM file of the certificate's private key.
    pub key: PathBuf,
    /// The browser origins that may submit, each as `https://host`. By default the list is empty, so no page may submit.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// The ranges of a pass-through proxy whose PROXY protocol v2 header names each client, as `[api.proxy_protocol]`
    /// does for a trading server. A connection from one of the ranges must begin with a header, and the route believes
    /// the header only from there. When this is absent, each client is the peer of its connection.
    #[serde(default)]
    pub proxy_protocol: Option<crate::config::ProxyProtocolSection>,
    /// How many requests one client address may send in a minute.
    #[serde(default = "default_requests")]
    pub requests_per_minute: u32,
    /// How many body bytes one client address may send in a minute.
    #[serde(default = "default_address_bytes")]
    pub bytes_per_minute: u64,
    /// How many connections one client address may open in a minute. The route closes a connection beyond that one
    /// before its handshake.
    #[serde(default = "default_connections")]
    pub connections_per_minute: u32,
    /// How many body bytes all clients together may send in a minute, counted for bodies that parse as a record.
    #[serde(default = "default_total_bytes")]
    pub total_bytes_per_minute: u64,
    /// The length at which the client's file counts as full. The route then answers 503 until the operator empties the
    /// file in place (`ops/runbooks/watcher.md`).
    #[serde(default = "default_file")]
    pub max_file_bytes: u64,
    /// The longest body that the route accepts. It is at most the longest line that the watcher reads
    /// (`lines::MAX_LINE`).
    #[serde(default = "default_body")]
    pub max_body_bytes: usize,
    /// How many calls of the chain submissions may make in a minute. An epoch's signing key costs one call, and an
    /// ML-DSA signature costs up to three calls of the vault's verifier. A request that needs more calls than are
    /// left is answered 503.
    #[serde(default = "default_chain_reads")]
    pub chain_reads_per_minute: u32,
    /// How many records the route may append to the client's file in a minute. It is at most what the poll reads in
    /// that time, which is `client::MAX_LINES` a poll. A request over it is answered 503.
    #[serde(default = "default_stored")]
    pub stored_per_minute: u32,
}

/// Returns the default of `requests_per_minute`.
const fn default_requests() -> u32 {
    10
}

/// Returns the default of `connections_per_minute`.
const fn default_connections() -> u32 {
    30
}

/// Returns the default of `bytes_per_minute`.
const fn default_address_bytes() -> u64 {
    256 * 1024
}

/// Returns the default of `total_bytes_per_minute`.
const fn default_total_bytes() -> u64 {
    4 * 1024 * 1024
}

/// Returns the default of `max_file_bytes`.
const fn default_file() -> u64 {
    1024 * 1024 * 1024
}

/// Returns the default of `max_body_bytes`.
const fn default_body() -> usize {
    64 * 1024
}

/// Returns the default of `chain_reads_per_minute`.
const fn default_chain_reads() -> u32 {
    36
}

/// Returns the default of `stored_per_minute`.
const fn default_stored() -> u32 {
    120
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
    /// - the dispute's cloud prover takes its key from a delivered secret
    /// - `[prove]` names a zero fault proof contract or recipient, or a zero minimum balance
    /// - `[prove.client.listen]` fails `ListenSection::validate`, its `stored_per_minute` is more than a poll reads, or
    ///   a production run is given a proxy range that holds loopback or is wider than a proxy's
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
        if let Some(ProverSection::Cloud(cloud)) = self.dispute.as_ref().and_then(|dispute| dispute.prover.as_ref()) {
            ensure!(
                matches!(cloud.credentials, CloudCredentials::File(_)),
                "dispute.prover.credentials must name a file, since the watcher has no delivered secrets"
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
            if let Some(listen) = prove.client.as_ref().and_then(|client| client.listen.as_ref()) {
                listen.validate()?;
                listen.validate_for(allow_mock, self.poll_interval)?;
            }
        }
        Ok(())
    }
}

impl ListenSection {
    /// Checks the settings against the run that uses them. The route may append at most what the poll reads, which is
    /// 16 lines a poll at the poll interval. A run without `--allow-mock` trusts no proxy range that holds loopback or
    /// is wider than a proxy's.
    /// Error cases:
    /// - `stored_per_minute` is more than the poll reads in a minute
    /// - the run is not a mock run, and a proxy range holds loopback or is wider than a proxy's
    pub(super) fn validate_for(&self, allow_mock: bool, poll_interval: Duration) -> anyhow::Result<()> {
        let polls = (60.0 / poll_interval.as_secs_f64().max(0.001)).floor();
        ensure!(
            f64::from(self.stored_per_minute) <= polls * crate::watch::client::MAX_LINES as f64,
            "prove.client.listen.stored_per_minute is more than a poll reads: {} lines every {:?}",
            crate::watch::client::MAX_LINES,
            poll_interval
        );
        if !allow_mock && let Some(proxy) = &self.proxy_protocol {
            proxy.refuse_unsafe_in("prove.client.listen.proxy_protocol")?;
        }
        Ok(())
    }

    /// Checks the limits are usable, the proxies are named and the origins are origins.
    /// Error cases:
    /// - a limit is zero, the body limit is over `lines::MAX_LINE`, or a byte limit is under the body limit
    /// - the trusted proxies are none or every address
    /// - an origin is not `https://host` or `http://host`, is not in lower case, has a path, or names its scheme's default
    ///   port
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        ensure!(self.requests_per_minute > 0, "prove.client.listen.requests_per_minute must be non-zero");
        ensure!(self.bytes_per_minute > 0, "prove.client.listen.bytes_per_minute must be non-zero");
        ensure!(self.connections_per_minute > 0, "prove.client.listen.connections_per_minute must be non-zero");
        ensure!(self.total_bytes_per_minute > 0, "prove.client.listen.total_bytes_per_minute must be non-zero");
        let one_answer = (crate::watch::submit::SIGNER_READS + crate::watch::submit::PQ_READS) as u32;
        ensure!(
            self.chain_reads_per_minute >= one_answer,
            "prove.client.listen.chain_reads_per_minute must be at least {one_answer}, the calls that one answer with an \
             ML-DSA signature may need"
        );
        ensure!(self.stored_per_minute > 0, "prove.client.listen.stored_per_minute must be non-zero");
        ensure!(self.max_file_bytes > 0, "prove.client.listen.max_file_bytes must be non-zero");
        ensure!(
            (1..=crate::watch::lines::MAX_LINE).contains(&self.max_body_bytes),
            "prove.client.listen.max_body_bytes must be from 1 to {} bytes, the longest line the watcher reads",
            crate::watch::lines::MAX_LINE
        );
        let (body, address, total) = (self.max_body_bytes as u64, self.bytes_per_minute, self.total_bytes_per_minute);
        ensure!(
            address >= body && total >= body,
            "prove.client.listen: bytes_per_minute and total_bytes_per_minute must each be at least max_body_bytes, or a \
             body of that size could never be accepted"
        );
        if let Some(proxy) = &self.proxy_protocol {
            proxy.validate_in("prove.client.listen.proxy_protocol")?;
        }
        for origin in &self.allowed_origins {
            let host = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://"));
            // A browser sends an origin as a lower-case scheme and host with an optional port, and nothing else.
            let spelled = |host: &str| {
                !host.is_empty()
                    && host.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-' | ':' | '[' | ']')
                    })
            };
            // A browser leaves out the port when it is the scheme's default, so an allowed origin that includes that
            // port never matches.
            let default_port = origin.ends_with(if origin.starts_with("https://") { ":443" } else { ":80" });
            ensure!(
                host.is_some_and(spelled) && !default_port,
                "prove.client.listen.allowed_origins names {origin:?}, which is not an origin like https://host. Write \
                 the scheme and host in lower case, with no port or a port other than the scheme's default, which is \
                 443 for https and 80 for http"
            );
        }
        Ok(())
    }
}
