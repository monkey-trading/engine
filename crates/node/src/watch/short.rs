//! This module builds the watcher's whole config from its short form, which a release's watcher image starts from.
//! The short form holds what only the person who runs the watcher can give. That is the RPC providers, the alert
//! routes, the key files of any accounts that prove, challenge, answer challenges or play replay disputes, and the
//! prover that proves the disputes' last steps. `engine watch --release <dir>` reads the short form and the release's node
//! configurations in `<dir>`. It builds the whole `WatchConfig` from them, and then checks it in the same way as a
//! config written in full.
//!
//! A deployment is the set of the release's configurations that specify one chain and one vault. Each of those
//! configurations is an operator that may hold the keys. The watcher follows each operator's API origin, which is
//! `https://` followed by the configuration's `[api.tls.acme]` domain. The short form identifies one configuration of
//! the deployment, and that configuration gives every other value:
//!
//! - its `[custody]` section, with the user's providers in place of the configuration's own;
//! - its `[log_heads]` contract, its `[checkpoints] input_proof` and its `[availability]` contract;
//! - its `FaultProof` contract, which a watcher that proves submits to;
//! - its `[replay_dispute]` contract, the `ReplayDispute` game that a disputing watcher plays;
//! - its `[archive]` public origin, the archive's bucket.
//!
//! A release does not contain the operators' ML-DSA-65 key. The watcher therefore reads that key's id from the vault
//! (`FollowSection::pq_key_id`). A vault deployed before it stored key ids needs the id in the short form.
//!
//! A release configuration marks a value that it has yet to set with `# OWNER` or `# REPLACE`, and
//! `scripts/release-files.py` rejects a tag that still carries one. A deployment with such a mark in any of its
//! configurations is rejected here too, because its values are not set yet.

use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::alerts::{Routes, Severity};
use crate::config::{
    AcmeSection, ArchiveSection, AvailabilitySection, CheckpointSection, CloudCredentials, CustodySection,
    LogHeadsSection, LoggingSection, MetricsSection, OutboxSection, ProverSection, ReplayDisputeSection,
    RpcProviderSection, WebhookRoute, ether,
};
use crate::watch::availability::{AvailabilityWatch, ChallengerSection, ResponderSection, default_grace};
use crate::watch::config::{
    FollowSection, ProveSection, WatchAlerts, WatchConfig, default_log_grace, default_poll_interval,
};
use crate::watch::dispute::DisputeWatch;
use crate::watch::prove::account::Account;

/// The marks for a value that a release configuration has yet to set. `scripts/release-files.py` rejects a tag whose
/// configurations still carry one.
const MARKERS: [&str; 2] = ["# OWNER", "# REPLACE"];
/// How many pages the alert outbox keeps across both routes, as `config/watch.toml` sets it.
const OUTBOX_PAGES: u64 = 2048;
/// How many bytes of pages the alert outbox keeps, 16 MiB, as `config/watch.toml` sets it.
const OUTBOX_BYTES: u64 = 16 * 1024 * 1024;
/// How old a page in the alert outbox may grow before it is dropped, as `config/watch.toml` sets it.
const OUTBOX_AGE: Duration = Duration::from_secs(3600);
/// How long an alert must stay quiet before it pages again, as `config/watch.toml` sets it.
const EPISODE_QUIET: Duration = Duration::from_secs(600);

/// The short config: what only the person who runs the watcher can give.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShortConfig {
    /// The release configuration whose deployment is watched, by its file name without `.toml`. Any configuration of
    /// the deployment identifies the deployment. The default is `production`.
    #[serde(default = "default_deployment")]
    deployment: String,
    /// Three or more RPC providers for the deployment's chain, run by different companies. Each must serve `eth_getLogs`
    /// over the release's `max_block_range`, and state back to its `start_block`. The providers take the place of the
    /// release's own `[custody.evm]` providers.
    providers: Vec<RpcProviderSection>,
    alerts: ShortAlerts,
    /// When present, the watcher proves on chain what it finds, from the account whose key file it gives.
    #[serde(default)]
    prove: Option<ShortProve>,
    /// When present, the watcher challenges a range of the log that the operator has not served, from a second account.
    #[serde(default)]
    challenge: Option<ChallengerSection>,
    /// The account that answers availability challenges. With it, the watcher publishes from its copy of the log each
    /// challenged range that the operator has not published. It sends from an account of its own.
    #[serde(default)]
    respond: Option<ResponderSection>,
    /// When present, the watcher plays the replay dispute game from an account that no other section uses. It proves
    /// the games' last steps with the prover that the section sets.
    #[serde(default)]
    dispute: Option<ShortDispute>,
    /// Where the watcher keeps its copy of the log and its progress. The alert outbox is its `alerts` directory.
    /// The default is `data`.
    #[serde(default = "default_data_dir")]
    data_dir: PathBuf,
    /// The operator listener for `GET /metrics`. The default is `127.0.0.1:9465`.
    #[serde(default = "default_metrics")]
    metrics: MetricsSection,
    /// The id of the operators' ML-DSA-65 key, as `engine verify-attestation` prints it. Only a vault that stores no
    /// key ids needs it. Without it, the watcher reads the id from the vault.
    #[serde(default)]
    pq_key_id: Option<B256>,
    /// Accept an operator's self-signed certificate. It is for development only, and a production build rejects it.
    #[serde(default)]
    danger_accept_invalid_certs: bool,
}

/// Where alerts go. Each route gives the environment variable that holds its webhook URL.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortAlerts {
    /// Where Critical alerts are posted. Required unless the watcher runs with `--allow-mock`.
    critical: Option<WebhookRoute>,
    /// Where Warning alerts are posted.
    warning: Option<WebhookRoute>,
}

/// The account a watcher that proves submits from.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortProve {
    /// The file that holds the account's secp256k1 private key in hex. The account is the watcher's own, funded with
    /// ETH for gas.
    key_file: PathBuf,
    /// The address that each proof commits its reward to. The default is the account's own address.
    #[serde(default)]
    recipient: Option<Address>,
    /// The balance below which `watch_balance_low` fires, in ether. The default is `"0.05"`.
    #[serde(default = "default_min_balance", deserialize_with = "ether")]
    min_balance: U256,
}

/// The account a watcher that disputes plays from, and the prover that proves its games' last steps.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortDispute {
    /// The file that holds the account's secp256k1 private key in hex. The account is apart from every other account
    /// that the watcher sends from, and funded with USDC for the bonds and ETH for gas.
    key_file: PathBuf,
    /// Whether the watcher also defends a challenge of a checkpoint that its copy reaches. The default is not to.
    #[serde(default)]
    defend: bool,
    /// The release's prover, in the same form as `[dispute.prover]` in a full config. A watcher run from the watcher
    /// image proves on a cloud instance, since the image holds no prover.
    prover: ProverSection,
}

/// What the watcher reads of one of a release's node configurations. Serde leaves the other sections unread. Each
/// section the watcher takes a value from is read as the node's own type, which rejects an unknown key. A key that the
/// node renames therefore fails the read, and never reads as absent.
#[derive(Deserialize)]
struct ReleaseConfig {
    custody: CustodySection,
    api: Option<ReleaseApi>,
    log_heads: Option<LogHeadsSection>,
    checkpoints: Option<CheckpointSection>,
    availability: Option<AvailabilitySection>,
    replay_dispute: Option<ReplayDisputeSection>,
    archive: Option<ArchiveSection>,
}

/// A node configuration's `[api]`, of which only the ACME domain is read. The node's `[api]` section has many keys the
/// watcher has no use for, so this reads the domain alone.
#[derive(Deserialize)]
struct ReleaseApi {
    tls: Option<ReleaseTls>,
}

/// A node configuration's `[api.tls]`.
#[derive(Deserialize)]
struct ReleaseTls {
    acme: Option<AcmeSection>,
}

/// One of the release's node configurations: its file name, its text and what the watcher reads of it.
struct Released {
    file: String,
    text: String,
    config: ReleaseConfig,
}

/// Returns `production`, the release configuration watched when the short form identifies none.
fn default_deployment() -> String {
    "production".to_owned()
}

/// Returns `data`, a directory beside the short config in the watcher image's working directory.
fn default_data_dir() -> PathBuf {
    PathBuf::from("data")
}

/// Returns the loopback listener `127.0.0.1:9465`, which `config/watch.toml` also sets.
fn default_metrics() -> MetricsSection {
    MetricsSection { listen: ([127, 0, 0, 1], 9465).into() }
}

/// Returns 0.05 ether in wei, the minimum balance that `ops/runbooks/watcher.md` gives.
fn default_min_balance() -> U256 {
    U256::from(50_000_000_000_000_000u64)
}

/// Builds the whole config from the short config at `path` and the release's node configurations in `release`. It then
/// checks the config as `WatchConfig::load` checks a config written in full, under the same `allow_mock`.
/// Error cases:
/// - a file cannot be read or parsed, or the short config identifies a configuration that the release does not hold
/// - a configuration of the deployment still carries a mark, or sets no `[api.tls.acme]` domain
/// - the identified configuration sets no `[custody.evm]` section or `[log_heads]` contract
/// - `[prove]` is given for a deployment that sets no `FaultProof` contract, or its key file holds no key
/// - `[challenge]` is given for a deployment that sets no `Availability` contract
/// - `[dispute]` is given for a deployment that sets no `ReplayDispute` contract
/// - the whole config fails `WatchConfig::validate`
pub(super) fn resolve(path: &Path, release: &Path, allow_mock: bool) -> anyhow::Result<WatchConfig> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let short: ShortConfig = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let released = read_release(release)?;
    let cfg = build(short, released).with_context(|| format!("reading the deployment from {}", release.display()))?;
    cfg.validate(allow_mock).with_context(|| format!("validating the config {} builds", path.display()))?;
    Ok(cfg)
}

/// Reads every node configuration in the directory `release`, in file name order.
/// Error cases:
/// - the directory cannot be listed, or a configuration cannot be read or parsed
fn read_release(release: &Path) -> anyhow::Result<Vec<Released>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(release).with_context(|| format!("listing {}", release.display()))? {
        let path = entry.with_context(|| format!("listing {}", release.display()))?.path();
        if path.extension().is_some_and(|extension| extension == "toml") {
            paths.push(path);
        }
    }
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            Ok(Released { file, text, config })
        })
        .collect()
}

/// Builds the whole config that `short` gives over the release's configurations `released`, without checking it.
/// Error cases:
/// - as `resolve`'s, but for the parsing and `WatchConfig::validate`
fn build(short: ShortConfig, mut released: Vec<Released>) -> anyhow::Result<WatchConfig> {
    let named_file = format!("{}.toml", short.deployment);
    let index = released.iter().position(|config| config.file == named_file).with_context(|| {
        let held: Vec<&str> = released.iter().map(|config| config.file.as_str()).collect();
        format!("the release holds no {named_file}; it holds {}", held.join(", "))
    })?;
    let deployment = vault_of(&released[index])?;
    let mut operators = Vec::new();
    for member in &released {
        if vault_of(member)? != deployment {
            continue;
        }
        if let Some((number, line)) =
            member.text.lines().enumerate().find(|(_, line)| MARKERS.iter().any(|marker| line.contains(marker)))
        {
            anyhow::bail!(
                "{} still marks a value to set at line {}, `{}`: this release has not set the deployment's values",
                member.file,
                number + 1,
                line.trim()
            );
        }
        let acme = member.config.api.as_ref().and_then(|api| api.tls.as_ref()).and_then(|tls| tls.acme.as_ref());
        let acme = acme.with_context(|| format!("{} names no [api.tls.acme] domain to follow", member.file))?;
        operators.push(format!("https://{}", acme.domain));
    }
    let Released { file, config, .. } = released.swap_remove(index);
    let log_heads = config.log_heads.as_ref().with_context(|| format!("{file} names no [log_heads] section"))?;
    let mut custody = config.custody;
    let evm = custody.evm.as_mut().with_context(|| format!("{file} names no [custody.evm] section"))?;
    let fault_proof =
        evm.staking.as_ref().and_then(|staking| staking.registry.fault_proof.as_ref()).map(|section| section.contract);
    evm.providers = short.providers;
    let prove = short
        .prove
        .map(|prove| {
            let fault_proof =
                fault_proof.with_context(|| format!("{file} names no FaultProof contract for [prove] to prove to"))?;
            let recipient = match prove.recipient {
                Some(recipient) => recipient,
                None => Account::load(&prove.key_file, custody.chain_id).context("prove.key_file")?.address,
            };
            Ok::<_, anyhow::Error>(ProveSection {
                fault_proof,
                key_file: prove.key_file,
                recipient,
                min_balance: prove.min_balance,
                client: None,
            })
        })
        .transpose()?;
    let availability = match (config.availability.as_ref(), short.challenge, short.respond) {
        (Some(availability), challenger, responder) => {
            Some(AvailabilityWatch { contract: availability.contract, grace: default_grace(), challenger, responder })
        }
        (None, Some(_), _) => anyhow::bail!("{file} names no [availability] contract for [challenge] to challenge on"),
        (None, None, Some(_)) => anyhow::bail!("{file} names no [availability] contract for [respond] to answer on"),
        (None, None, None) => None,
    };
    let dispute = short
        .dispute
        .map(|dispute| {
            let replay = config
                .replay_dispute
                .as_ref()
                .with_context(|| format!("{file} names no [replay_dispute] contract for [dispute] to play"))?;
            Ok::<_, anyhow::Error>(DisputeWatch {
                contract: replay.contract,
                key_file: dispute.key_file,
                defend: dispute.defend,
                prover: Some(dispute.prover),
                stand_in_prover_key_file: None,
            })
        })
        .transpose()?;
    // TODO(#2371): turn the watcher's heartbeat on here by default.
    Ok(WatchConfig {
        data_dir: short.data_dir.clone(),
        poll_interval: default_poll_interval(),
        log_grace: default_log_grace(),
        log_heads: log_heads.contract,
        input_proof: config.checkpoints.as_ref().and_then(|checkpoints| checkpoints.input_proof),
        custody,
        follow: FollowSection {
            operators,
            mirrors: Vec::new(),
            bucket: config.archive.as_ref().map(|archive| archive.public_url.origin().ascii_serialization()),
            pq_key_id: short.pq_key_id,
            danger_accept_invalid_certs: short.danger_accept_invalid_certs,
        },
        logging: LoggingSection { level: "info".to_owned() },
        metrics: short.metrics,
        alerts: WatchAlerts {
            outbox: OutboxSection {
                dir: short.data_dir.join("alerts"),
                max_pages: OUTBOX_PAGES,
                max_bytes: OUTBOX_BYTES,
                max_age: OUTBOX_AGE,
            },
            episode_quiet: EPISODE_QUIET,
            critical: short.alerts.critical,
            warning: short.alerts.warning,
        },
        prove,
        availability,
        dispute,
        vote: None,
        // The short form checks no venue quote. A watcher that checks quotes writes its config in full.
        quotes: None,
    })
}

/// Returns the chain and vault that a release configuration specifies.
/// Error cases:
/// - its vault is not an address
fn vault_of(released: &Released) -> anyhow::Result<(u64, Address)> {
    let vault = released.config.custody.vault.parse().with_context(|| format!("{}'s custody.vault", released.file))?;
    Ok((released.config.custody.chain_id, vault))
}

/// Returns what `cfg` watches and where it pages, as `engine watch --check` prints it. It serves a config written in
/// full as well as one built from the short form. It reads nothing from the network. `env` gives the alert routes'
/// environment variables.
/// Error cases:
/// - a route's variable holds no valid webhook URL, or no Critical route is set without `allow_mock`
/// - a key file of `[prove]`, `[availability.challenger]`, `[availability.responder]`, `[dispute]` or
///   `[quotes.challenger]` holds no key, or two hold one account's key (`availability::apart`)
/// - a file that the dispute's prover reads at its start is missing or unusable (`check_prover`)
pub(super) fn check(
    cfg: &WatchConfig,
    allow_mock: bool,
    env: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<String> {
    let routes = Routes::from_routes(&cfg.alerts.critical, &cfg.alerts.warning, env)?;
    crate::watch::availability::apart(cfg)?;
    if let Some(prover) = cfg.dispute.as_ref().and_then(|dispute| dispute.prover.as_ref()) {
        check_prover(prover)?;
    }
    ensure!(
        allow_mock || routes.has(Severity::Critical),
        "no alerts.critical webhook: nobody would be paged for a false checkpoint"
    );
    let named = |contract: Option<Address>| contract.map_or_else(|| "none".to_owned(), |contract| contract.to_string());
    let key = cfg.follow.pq_key_id.map_or_else(|| "read from the vault".to_owned(), |id| id.to_string());
    let proving = match &cfg.prove {
        Some(prove) => {
            let account = Account::load(&prove.key_file, cfg.custody.chain_id).context("prove.key_file")?;
            format!("to FaultProof {} from {}, rewards to {}", prove.fault_proof, account.address, prove.recipient)
        }
        None => "off".to_owned(),
    };
    let disputing = match &cfg.dispute {
        Some(dispute) => {
            let account = Account::load(&dispute.key_file, cfg.custody.chain_id).context("[dispute] key_file")?;
            let defending = if dispute.defend { "defending" } else { "not defending" };
            let proving = match (&dispute.prover, &dispute.stand_in_prover_key_file) {
                (Some(ProverSection::Local(_)), _) => "proving last steps on this machine",
                (Some(ProverSection::Cloud(_)), _) => "proving last steps on cloud instances",
                (None, Some(_)) => "proving last steps with the stand-in prover",
                (None, None) => "proving no last step",
            };
            format!("on {} from {}, {defending}, {proving}", dispute.contract, account.address)
        }
        None => "off".to_owned(),
    };
    let route = |route: &Option<WebhookRoute>| route.as_ref().and_then(|route| route.url_env.clone());
    let alerts = format!(
        "alerts: Critical through {}, Warning through {}",
        route(&cfg.alerts.critical).unwrap_or_else(|| "none".to_owned()),
        route(&cfg.alerts.warning).unwrap_or_else(|| "none".to_owned())
    );
    let challenging = match cfg.availability.as_ref().and_then(|availability| availability.challenger.as_ref()) {
        Some(challenger) => {
            let account =
                Account::load(&challenger.key_file, cfg.custody.chain_id).context("the challenger's key_file")?;
            format!("from {}", account.address)
        }
        None => "off".to_owned(),
    };
    let answering = match cfg.availability.as_ref().and_then(|availability| availability.responder.as_ref()) {
        Some(responder) => {
            let account =
                Account::load(&responder.key_file, cfg.custody.chain_id).context("the responder's key_file")?;
            format!("from {}", account.address)
        }
        None => "off".to_owned(),
    };
    let quoting = match &cfg.quotes {
        Some(quotes) => match &quotes.challenger {
            Some(challenger) => {
                let account =
                    Account::load(&challenger.key_file, cfg.custody.chain_id).context("quotes.challenger.key_file")?;
                format!("on PriceVote {}, challenging from {}", quotes.price_vote, account.address)
            }
            None => format!("on PriceVote {}, not challenging", quotes.price_vote),
        },
        None => "off".to_owned(),
    };
    Ok([
        format!("chain {}, vault {}", cfg.custody.chain_id, cfg.custody.vault),
        format!("operators: {}", cfg.follow.operators.join(", ")),
        format!("archive bucket: {}", cfg.follow.bucket.as_deref().unwrap_or("none")),
        format!("operators' ML-DSA-65 key id: {key}"),
        format!("LogHeads: {}", cfg.log_heads),
        format!("input proof: {}", named(cfg.input_proof)),
        format!("availability: {}", named(cfg.availability.as_ref().map(|availability| availability.contract))),
        format!("proving: {proving}"),
        format!("availability challenges: {challenging}"),
        format!("availability answers: {answering}"),
        format!("replay disputes: {disputing}"),
        format!("quote checks: {quoting}"),
        alerts,
        format!("data: {}", cfg.data_dir.display()),
    ]
    .join("\n"))
}

/// Checks the files that a dispute's prover reads at its start, which the watcher image holds none of: a cloud prover's
/// key file, which must hold a key the backend can use, and a local prover's `engine-guest` and guest programs. No
/// message quotes the key.
/// Error cases:
/// - a cloud prover's key file cannot be read or holds no usable key
/// - a local prover's `engine_guest` or a guest is not a file
fn check_prover(prover: &ProverSection) -> anyhow::Result<()> {
    match prover {
        ProverSection::Cloud(cloud) => {
            if let CloudCredentials::File(path) = &cloud.credentials {
                crate::dispute::prove::cloud::check_key_file(path).context("dispute.prover.credentials")?;
            }
        }
        ProverSection::Local(local) => {
            for path in std::iter::once(&local.engine_guest).chain(&local.guests) {
                ensure!(path.is_file(), "the dispute's local prover reads {}, which is no file", path.display());
            }
        }
    }
    Ok(())
}
