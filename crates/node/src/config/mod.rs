//! Node configuration: one TOML file, loaded and validated once at startup. Three parts are protocol
//! and go into the log: the client auth (`node.auth`, with `custody.chain_id` and `custody.vault`
//! under `eip712`) and the operator (`operator.public_key`, with the same chain id and vault),
//! each recorded when the log first activates a protocol version that needs it and fixed for the
//! life of the log; and the `[genesis]` section, sequenced after protocol activation. Everything
//! else configures this node only. The SHA-256 of the file is bound into the enclave's
//! attestation, so a verifier can match it against a published copy of the file.

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::VerifyingKey;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::eip712;
use engine_core::hybrid::PqPublicKey;
use engine_core::types::AccountId;
use k256::ecdsa;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use crate::log::ReplayWorkers;

mod benchmarks;
mod binary_vol;
mod carry;
mod tee;
pub use benchmarks::{BenchmarkSection, BenchmarkSource, Publisher};
pub use binary_vol::{BinaryVolSection, BinaryVolUnderlying};
pub use carry::CarrySection;
pub use tee::TeeSection;
mod access;
mod availability;
mod price_vote;
pub use self::{access::AccessSection, availability::AvailabilitySection, price_vote::PriceVoteSection};
mod prover;
mod replay_dispute;
pub use prover::{Accelerator, CloudCredentials, CloudProver, LocalProver, Placement, ProverImage, ProverSection};
pub use replay_dispute::ReplayDisputeSection;
mod archive;
mod daily_snapshots;
pub use self::{archive::ArchiveSection, daily_snapshots::DailySnapshotsSection, standby::StandbySection};
mod custody;
mod standby;
pub(crate) use custody::check_providers;
pub use custody::{EvmCustodySection, FaultProofCustodySection, FinalityTag, RpcProviderSection, VoteCustodySection};
mod feeds;
pub use feeds::*;
mod key_pair;
pub use key_pair::KeyPairSection;
mod genesis;
pub use genesis::{Benchmark, Genesis, KnockOutListings};
mod knock_outs;
mod marks;
pub use marks::{BackfillSection, Depths, MarksSection, VendorBackfill};
mod stats;
pub(crate) use marks::{default_marks_retention_1h, default_marks_retention_1m, default_marks_retention_1s};
use stats::MIN_STATS_INTERVAL;
pub use stats::StatsSection;
pub(crate) use stats::VOLUME_WINDOW_HOURS;
mod api;
pub use api::{ApiSection, RateLimit};
mod api_defaults;
use api_defaults::MIN_OPERATORS_INTERVAL;
mod checkpoints;
pub use checkpoints::{CheckpointSection, LivenessSection, LogHeadsSection};
pub(crate) use checkpoints::{default_liveness_read_interval, ether};
mod seed_relay;
pub use seed_relay::SeedRelaySection;
mod storage;
pub use storage::StorageSection;
mod telemetry;
pub use crate::config::telemetry::*;
mod proxy;
pub use proxy::ProxyProtocolSection;
mod tls;
pub use tls::{AcmeSection, AcmeTestCa, ApiTlsSection};
mod sealing;
pub use sealing::{HandoverSection, SealingSection};
mod secrets;
pub(crate) use secrets::{NamedSecret, SecretUse, Values, redact};
pub use secrets::{SecretName, SecretUrl, SecretValue, SecretsSection};

/// Built with the `production` feature: mock TEE, custody, and feed providers are refused.
#[cfg(feature = "production")]
const PRODUCTION_BUILD: bool = true;
#[cfg(not(feature = "production"))]
const PRODUCTION_BUILD: bool = false;
/// A production build has day-long turns, whichever crate turned `engine-core`'s `short-turns` on.
const _: () = assert!(
    !PRODUCTION_BUILD || engine_core::turns::TURN_MS == engine_core::turns::DAY_MS,
    "a production build refuses the short-turns feature"
);

/// 100 ms, the default and the least `api.quote_interval`.
pub(crate) const MIN_QUOTE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Trusts the `account` field on requests. Local development only: it needs the mock TEE and
    /// mock custody. Under rules with access screening (`ProtocolVersion::supports_access`: `V24`,
    /// and `V26` on) the engine still requires the account's signature on every client action and
    /// eligibility declaration, so the field alone acts for an account only under rules without it.
    None,
    /// Requests must carry an EIP-712 signature from the account's key.
    Eip712,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeeProvider {
    /// No hardware; attestation reports are clearly marked as fake.
    Mock,
    /// Linux configfs-tsm (`/sys/kernel/config/tsm/report`), which serves both Intel TDX and AMD
    /// SEV-SNP confidential VMs.
    ConfigfsTsm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustodyProvider {
    /// No chain. Exposes a dev deposit endpoint and logs withdrawals.
    Mock,
    /// Credits canonical vault deposits from an EVM chain. Withdrawals are refused until they are paid on-chain.
    Evm,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub node: NodeSection,
    pub api: ApiSection,
    pub logging: LoggingSection,
    pub tee: TeeSection,
    pub operator: OperatorSection,
    pub custody: CustodySection,
    pub checkpoints: Option<CheckpointSection>,
    /// On-chain log-head commitments (#541): posts the newest released head so a truncated log
    /// cannot restart unnoticed; reads the head through the custody RPC quorum.
    pub log_heads: Option<LogHeadsSection>,
    /// A rotation-set member's liveness caller (#595), which witnesses, promotes and relays heads.
    pub liveness: Option<LivenessSection>,
    pub availability: Option<AvailabilitySection>,
    pub price_vote: Option<PriceVoteSection>,
    pub replay_dispute: Option<ReplayDisputeSection>,
    pub feeds: FeedsSection,
    pub time: TimeSection,
    pub history: HistorySection,
    /// The dashboard series and position maps derived from the log; all defaults when absent.
    #[serde(default)]
    pub stats: StatsSection,
    pub snapshots: Option<SnapshotSection>,
    /// The daily snapshots the node publishes beside its archive, for a replay's ranges; none when absent.
    pub daily_snapshots: Option<DailySnapshotsSection>,
    /// The bucket in object storage the node uploads its log to; none when absent.
    pub archive: Option<ArchiveSection>,
    pub metrics: MetricsSection,
    pub alerts: AlertsSection,
    /// Enables startup synchronization with an external signed publisher worker.
    pub benchmarks: Option<BenchmarkSection>,
    /// The source of the separate worker that keeps binary options' volatility levels (`engine admin
    /// sync-binary-vol`); none when absent.
    pub binary_vol: Option<BinaryVolSection>,
    pub access: Option<AccessSection>,
    /// Standby mode (`--standby`): follow the operator in effect's stream into a local copy of the
    /// published log, ready to take over from its last vault-accepted checkpoint.
    pub standby: Option<StandbySection>,
    /// The seed relayer, which runs beside the node in either mode.
    pub seed_relay: Option<SeedRelaySection>,
    /// Sequenced as admin commands after protocol activation on a log's first boot, all or nothing,
    /// so the rules every fill ran under are part of the public record.
    pub genesis: Genesis,
    /// SHA-256 of the file `load` read, which the attestation binds; not a config key.
    #[serde(skip)]
    pub file_sha256: [u8; 32],
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeSection {
    pub listen: SocketAddr,
    /// The log's segment files and `manifest.jsonl`. Completed segments and the manifest are the
    /// public archive, served at `/v1/archive/`; every segment is kept, unless `[archive]
    /// local_window` lets one the archive's bucket holds leave the host.
    pub log_dir: PathBuf,
    /// Start a new log segment once the current one holds this many commands.
    pub segment_commands: u64,
    /// Write a signed state root every N commands, or at the first multiple of N after the last
    /// one is final at the withdrawal finality tag, with `[checkpoints]`.
    pub checkpoint_every: u64,
    /// Interval of `Tick` commands that drive sessions and rollovers.
    #[serde(with = "humantime_serde")]
    pub tick: Duration,
    pub auth: AuthMode,
    /// Threads that check command seals ahead of a replay of the log or a copy of it: recovery's, a
    /// member's replica build and a taken copy's check. One per core this process may use when unset.
    #[serde(default)]
    pub replay_workers: ReplayWorkers,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingSection {
    /// A `tracing` filter directive, e.g. `"info"` or `"info,engine_node=debug"`.
    pub level: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorSection {
    /// Operator rotation is off at launch: one operator runs the enclave while the product
    /// settles. When it's switched on, operators hand over by passing the log and the sealed
    /// signing key between attested enclaves.
    pub rotation_enabled: bool,
    /// The operator's secp256k1 public key, SEC1-encoded hex, which signs every admin command
    /// `engine admin` sends. The node holds no operator secret. A standby names its own key:
    /// the promotion that names it records the pending rotation to it.
    pub public_key: String,
    /// The operator's ML-DSA-65 public key, standard base64 of its 1,952 bytes, the second half of the pair
    /// that signs from protocol `V108`, which the log records by its id. Without it the node activates no
    /// version from `V108` on and the operator signs with ECDSA alone.
    ///
    /// At each start, `ReplayedLog::validate_recovery` checks this key against the log. The operator's address in
    /// these checks is the one that `public_key` gives. The function rejects a log that records the operator's
    /// address with an ML-DSA-65 key id other than this key's. It also rejects a log whose pending rotation is to the
    /// operator's address with another key id. Neither of those two checks rejects a log that records the operator's
    /// address and this key as the current operator. Neither rejects a log in which one of these identifies the
    /// operator's address and this key as the next operator:
    ///
    /// - the pending rotation;
    /// - a daily turn or an election that has yet to take effect;
    /// - an installation by the registry that the log's scan has not yet reached, on the same chain and vault.
    ///
    /// The function also rejects this key when the log runs daily turns. It does so only while the log's current
    /// operator, at any address, has no ML-DSA-65 key id recorded.
    #[serde(default)]
    pub pq_public_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustodySection {
    pub provider: CustodyProvider,
    pub chain_id: u64,
    /// The vault contract that holds collateral.
    pub vault: String,
    /// The chain connection; present exactly when `provider = "evm"`.
    pub evm: Option<EvmCustodySection>,
    /// The sub-account factory the node records once `V98` is in force, checked against the chain under EVM
    /// custody with the runtime code it and its implementation run.
    pub sub_accounts: Option<SubAccountsSection>,
}

/// Trusted time: the Roughtime servers the host clock is checked against.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeSection {
    /// The most a sequenced timestamp may differ from Roughtime-verified time. A reply slower than
    /// this cannot place the clock within it, so it is also how long each query waits. A round's sample
    /// counts only if it is at least a second narrower than this, leaving room for the clock's own error, so
    /// it is at least `trusted_time::MIN_MAX_DRIFT`.
    #[serde(with = "humantime_serde")]
    pub max_drift: Duration,
    /// The longest time between rounds of queries to the servers, or `max_drift` and up to a second more while a
    /// query is outstanding. Each round starts at its own share of a second, up to a second early.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Servers run by independent operators; a sample needs replies from a strict majority.
    ///
    /// This file sits on host storage; the attestation binds its SHA-256, so a verifier checks these
    /// keys against a published copy of the config.
    pub servers: Vec<RoughtimeServer>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoughtimeServer {
    pub name: String,
    /// `host:port`, queried over UDP.
    pub address: String,
    /// The server's long-term Ed25519 public key, in base64 as its operator publishes it.
    #[serde(deserialize_with = "public_key")]
    pub public_key: VerifyingKey,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySection {
    /// Where the node keeps the account history index and the derived marks cache, both rebuilt
    /// from the log: removing the directory while the node is stopped rebuilds them from the log.
    pub dir: PathBuf,
    /// How long an event stays in the index, counted back from the sequenced time of the newest
    /// command it holds. The log keeps every event regardless. After a change, the node discards the
    /// index and rebuilds it from the log.
    #[serde(with = "humantime_serde")]
    pub retention: Duration,
    /// The per-market index-mark history the node serves at `/v1/markets/{id}/marks`; absent runs
    /// the cache with its default retentions and no provider backfill.
    #[serde(default)]
    pub marks: Option<MarksSection>,
}

/// Optional signed recovery caches; signer pins must come from verified attestation.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotSection {
    /// The cache directory, apart from the log. The account history index and the segment catalog
    /// live here too, as authenticated databases (`authenticated-<generation>.sqlite`), in place of
    /// the SQLite index in `history.dir`; the marks cache stays in `history.dir`.
    pub dir: PathBuf,
    /// How many caches are kept; older ones are pruned as each new one is published.
    pub retain: NonZeroUsize,
    /// The sequenced time between captures: a capture is due at the first checkpoint this long
    /// after the last one, at a start's first checkpoint and at shutdown. Zero captures at every
    /// checkpoint. A restart replays at most about this much flow past the newest cache.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// The largest signed cache file written or read.
    pub max_bytes: NonZeroUsize,
    /// Enclave identities verified through their attestation, each its address and its ML-DSA-65 key's
    /// PQ key id (`{ address = "0x…", pq_key_id = "0x…" }`); recovery uses only a cache, history head
    /// or catalog head one of them signed with both halves. Empty, caches are written but every start
    /// replays the whole log. Snapshots never permit deleting a segment, and `engine replay` still
    /// audits the whole log.
    pub trusted_signers: Vec<crate::tee::SignerPair>,
}

impl NodeConfig {
    /// Reads and validates the config file at `path`, and records the SHA-256 of the bytes it read.
    /// Error cases:
    /// - the file cannot be read, or is not valid TOML for this schema (unknown keys included);
    ///   the error names the line but never quotes it, since a line may hold a credential
    /// - `logging.level` is not a valid filter directive, or one that disables the node's errors
    /// - `node.tick`, `node.checkpoint_every`, `node.segment_commands`, `feeds.interval`,
    ///   `time.max_drift`, `time.interval`, or an `api` timeout is zero, `time.max_drift` is under
    ///   `trusted_time::MIN_MAX_DRIFT`, or `time.interval` plus twice `time.max_drift` is not under 60s
    /// - `node.auth` is `none` with a TEE or custody provider other than `mock`
    /// - `tee.provider` is not `mock` and `operator.public_key` is a published test key, listed in
    ///   `config/test-keys.toml`
    /// - `[alerts.critical]` is missing with a TEE or custody provider other than `mock`
    /// - `feeds.venues` is missing for `provider = "venues"`, fails validation, or has a
    ///   `min_quote_spacing` outside `10ms..feeds.venues.timeout`
    /// - `time.servers` has fewer than two servers, lists a public key twice, or has an address
    ///   that is not `host:port`
    /// - `history.retention` is zero, or too long to count in milliseconds
    /// - the custody section does not match its provider (see `validate_custody`)
    /// - `operator.public_key` or `custody.vault` does not parse
    /// - `genesis.knock_outs` names an underlying that cannot have knock-outs, or a knock-out market differs from its
    ///   underlying in a term it must share, or in the venue symbols that quote it (see `resolve_knock_outs`)
    /// - genesis lists a market id, a market symbol, or a benchmark name twice, or two close-spread ceilings for
    ///   one market
    /// - the engine would reject a genesis command at the protocol version that the node activates for the config's
    ///   operator (see `check_genesis_commands_at`)
    /// - `[api.tls.acme]` fails validation (see `AcmeSection::validate`)
    /// - `[api.proxy_protocol]` or `api.fresh_accounts` fails validation
    /// - this is a production build and a TEE, custody, or feed provider is `mock`, an allowed
    ///   origin is not `https`, `[api.tls.acme]` is missing, a trusted proxy range is loopback or too
    ///   wide, `api.fresh_accounts` is above the production values (see `ApiSection::refuse_dev_fresh_budgets`),
    ///   `api.request_bursts` is above them (see `ApiSection::refuse_dev_request_bursts`), `api.quote_max_markets` or
    ///   `custody.evm.max_block_range` above its (see `refuse_dev_quote_markets`, `refuse_wide_custody_scans`),
    ///   `liveness.fallback_interval` is above its (see `LivenessSection::refuse_slow_fallback_fixer`), the
    ///   access screening slots are below the production value, their shares above theirs or the reserve below it
    ///   (see `AccessSection::refuse_dev_screening_slots`), a genesis market is quoted by fewer venues than its
    ///   `min_sources` (see `refuse_unmet_min_sources`), an enabled vendor backfill has no keyed connection of its
    ///   venue (see `refuse_unkeyed_backfills`), a connection's venue has no measured pong order (see
    ///   `refuse_unmeasured_venues`), or a field reads a secret from the environment (see `refuse_environment_secrets`)
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: NodeConfig = toml::from_str(&text)
            .map_err(|e| parse_error(&e, &text))
            .with_context(|| format!("parsing {}", path.display()))?;
        cfg.resolve_knock_outs().with_context(|| format!("validating {}", path.display()))?;
        cfg.validate().with_context(|| format!("validating {}", path.display()))?;
        cfg.api.refuse_insecure_origins(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.refuse_mocks(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.refuse_unmet_min_sources(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.refuse_unkeyed_backfills(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.refuse_unmeasured_venues(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.api.refuse_self_signed(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.api.refuse_unsafe_proxy(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.api.refuse_dev_fresh_budgets(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.api
            .refuse_dev_request_bursts(PRODUCTION_BUILD)
            .with_context(|| format!("validating {}", path.display()))?;
        cfg.api.refuse_dev_quote_markets(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        cfg.refuse_wide_custody_scans(PRODUCTION_BUILD).with_context(|| format!("validating {}", path.display()))?;
        if let Some(liveness) = &cfg.liveness {
            liveness
                .refuse_slow_fallback_fixer(PRODUCTION_BUILD)
                .with_context(|| format!("validating {}", path.display()))?;
        }
        if let Some(access) = &cfg.access {
            access
                .refuse_dev_screening_slots(PRODUCTION_BUILD)
                .with_context(|| format!("validating {}", path.display()))?;
        }
        cfg.refuse_environment_secrets_at_load(PRODUCTION_BUILD)
            .with_context(|| format!("validating {}", path.display()))?;
        cfg.check_log_volume(PRODUCTION_BUILD && !cfg!(test))?;
        cfg.file_sha256 = Sha256::digest(text.as_bytes()).into();
        Ok(cfg)
    }

    /// The client auth this config asks the log to record: unsigned, or signed under the domain of
    /// `custody.vault` on `custody.chain_id`.
    /// Error cases:
    /// - `custody.vault` is not an address
    pub fn client_auth(&self) -> anyhow::Result<ClientAuth> {
        Ok(match self.node.auth {
            AuthMode::None => ClientAuth::Unsigned,
            AuthMode::Eip712 => {
                let vault: AccountId = self.custody.vault.parse().context("custody.vault")?;
                ClientAuth::Eip712 { chain_id: self.custody.chain_id, vault }
            }
        })
    }

    /// The operator this config asks the log to record: the address of `operator.public_key`, signing
    /// under the domain of `custody.vault` on `custody.chain_id`, with the id of `operator.pq_public_key`
    /// when it names one.
    /// Error cases:
    /// - `operator.public_key` is not a SEC1-encoded secp256k1 public key in hex
    /// - `operator.pq_public_key` is not base64 of an ML-DSA-65 public key
    /// - `custody.vault` is not an address
    pub fn operator(&self) -> anyhow::Result<Operator> {
        let address = public_key_address(&self.operator.public_key).context("operator.public_key")?;
        let vault: AccountId = self.custody.vault.parse().context("custody.vault")?;
        let pq_key_id = self.operator_pq_key()?.map(|key| key.key_id());
        Ok(Operator { address, chain_id: self.custody.chain_id, vault, pq_key_id })
    }

    /// `operator.pq_public_key`, if the config names one.
    /// Error cases:
    /// - it is not standard base64 of 1,952 bytes
    pub fn operator_pq_key(&self) -> anyhow::Result<Option<PqPublicKey>> {
        let Some(text) = &self.operator.pq_public_key else { return Ok(None) };
        let bytes = STANDARD.decode(text.trim()).ok().and_then(|bytes| PqPublicKey::from_bytes(&bytes));
        bytes.map(Some).context("operator.pq_public_key: not standard base64 of a 1952-byte ML-DSA-65 public key")
    }
}

/// A TOML error reduced to its message and line. The error's own text quotes the offending
/// source line, which may hold a credential such as `custody.evm.providers[].rpc_url`.
fn parse_error(e: &toml::de::Error, text: &str) -> anyhow::Error {
    let line = e.span().map(|span| text[..span.start].matches('\n').count() + 1);
    match line {
        Some(line) => anyhow::anyhow!("line {line}: {}", e.message()),
        None => anyhow::anyhow!("{}", e.message()),
    }
}

/// The account address of `key`, a SEC1-encoded secp256k1 public key in hex, compressed or not.
/// Error cases:
/// - `key` is not one
fn public_key_address(key: &str) -> anyhow::Result<AccountId> {
    let key = hex::decode(key.trim_start_matches("0x"))
        .ok()
        .and_then(|bytes| ecdsa::VerifyingKey::from_sec1_bytes(&bytes).ok())
        .context("not a SEC1-encoded secp256k1 public key in hex")?;
    Ok(eip712::address(&key))
}

/// Decodes a base64 Ed25519 public key.
/// Error cases:
/// - the text is not base64, does not decode to 32 bytes, or is not a valid Ed25519 key
fn public_key<'de, D: Deserializer<'de>>(deserializer: D) -> Result<VerifyingKey, D::Error> {
    let bytes = STANDARD.decode(String::deserialize(deserializer)?).map_err(D::Error::custom)?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| D::Error::custom("an Ed25519 public key is 32 bytes"))?;
    VerifyingKey::from_bytes(&bytes).map_err(D::Error::custom)
}

mod fresh_accounts;
pub use fresh_accounts::{Budget, FreshAccountBudgets};
mod request_bursts;
pub use request_bursts::RequestBursts;
mod origins;
mod test_keys;
pub(crate) use test_keys::{is_published_operator, is_published_pq_key};
mod sub_accounts;
pub use sub_accounts::SubAccountsSection;
mod validation;
mod volumes;

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod custody_tests;
#[cfg(test)]
mod feeds_cutoff_tests;
#[cfg(test)]
mod feeds_tests;
#[cfg(test)]
mod key_pair_tests;
#[cfg(test)]
mod marks_tests;
#[cfg(test)]
mod origins_tests;
#[cfg(test)]
mod production_tests;
#[cfg(test)]
mod proxy_tests;
#[cfg(test)]
mod standby_tests;
#[cfg(test)]
mod telemetry_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tls_tests;

#[cfg(test)]
mod mock_key_tests;
