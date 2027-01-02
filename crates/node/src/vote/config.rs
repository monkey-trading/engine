//! `[vote]` in the watcher's config: the `PriceVote` contract, the staker's own account, the release's node config
//! whose venue connections map each quote source to its venues' products, the venues the voter reads reference prices
//! from, and where its alerts and metrics go. `engine vote` acts on it; both it and `engine watch` check it as they load
//! the file (`WatchConfig::load`), so neither starts on a section the voter would refuse.

use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::{Address, U256};
use anyhow::{Context, bail, ensure};
use serde::Deserialize;

use crate::config::{ApiKey, FeedsSection, MetricsSection, OutboxSection, VenuesSection};
use crate::ct_watch::endpoint_url;
use crate::watch::WatchConfig;
use crate::watch::availability::Account;

/// The voter's section.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoterSection {
    /// The deployment's `PriceVote` contract.
    pub contract: Address,
    /// The file holding the staker's own secp256k1 private key in hex. The key's account is the staker's account. The
    /// voter votes with that account's stake. The account needs ether for gas. The account must differ from the
    /// accounts of `[prove]`, `[availability.challenger]`, `[availability.responder]`, `[quotes.challenger]` and
    /// `[dispute]`.
    pub key_file: PathBuf,
    /// The release's node config, as a release writes it: its `[feeds.venues]` connections name each venue's product
    /// for each market and contract. Only its `[feeds]` section is read.
    pub node_config: PathBuf,
    /// The venues whose published history the voter reads; the voter abstains from a quote of a venue with no section.
    #[serde(default)]
    pub sources: SourcesSection,
    /// How often the vote contract is read. Default "30s".
    #[serde(with = "humantime_serde", default = "default_poll_interval")]
    pub poll_interval: Duration,
    /// The ether balance below which `vote_balance_low` warns, e.g. `"0.05"`.
    #[serde(deserialize_with = "crate::config::ether")]
    pub min_balance: U256,
    /// The voter's own alert outbox: a directory apart from `[alerts]`'s, which `engine watch` holds.
    pub outbox: OutboxSection,
    /// The voter's own `GET /metrics` listener, apart from `[metrics]`; none when absent.
    pub metrics: Option<MetricsSection>,
}

/// The venues the voter reads, each at its REST API's origin.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcesSection {
    /// Coinbase's Advanced Trade public market data: `https://api.coinbase.com`.
    pub coinbase: Option<PublicSource>,
    /// Kraken's public REST API: `https://api.kraken.com`.
    pub kraken: Option<PublicSource>,
    /// Massive's REST API: `https://api.massive.com`.
    pub massive: Option<MassiveSource>,
    /// Alpaca's market data API: `https://data.alpaca.markets`.
    pub alpaca: Option<AlpacaSource>,
}

/// A venue whose history needs no key.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSource {
    pub base_url: String,
}

/// Massive, with the file holding its API key.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MassiveSource {
    pub base_url: String,
    pub api_key_file: PathBuf,
}

/// Alpaca, with the files holding its key ID and secret key.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlpacaSource {
    pub base_url: String,
    pub key_id_file: PathBuf,
    pub secret_key_file: PathBuf,
}

/// The `[feeds]` section of a node config, its other sections left unread.
#[derive(Deserialize)]
struct ReleaseFeeds {
    feeds: FeedsSection,
}

/// Thirty seconds.
fn default_poll_interval() -> Duration {
    Duration::from_secs(30)
}

impl VoterSection {
    /// Checks the contract, the interval, the balance, the outbox and each source's origin, within `cfg`.
    /// Error cases:
    /// - the contract is the zero address, the interval or the minimum balance is zero, or `alerts.episode_quiet` does
    ///   not exceed the interval
    /// - the outbox is invalid or is `[alerts]`'s
    /// - a source's origin is not HTTPS (or loopback HTTP with `allow_mock`) or carries credentials, a query or a path
    pub(crate) fn validate(&self, cfg: &WatchConfig, allow_mock: bool) -> anyhow::Result<()> {
        ensure!(!self.contract.is_zero(), "vote.contract is the zero address");
        ensure!(!self.poll_interval.is_zero(), "vote.poll_interval must be positive");
        ensure!(!self.min_balance.is_zero(), "vote.min_balance must be non-zero");
        // Open alerts are asserted on every poll, so the quiet interval must outlast the gap between polls.
        ensure!(cfg.alerts.episode_quiet > self.poll_interval, "alerts.episode_quiet must exceed vote.poll_interval");
        self.outbox.validate().context("vote.outbox")?;
        ensure!(
            self.outbox.dir != cfg.alerts.outbox.dir,
            "vote.outbox.dir is alerts.outbox.dir: the voter and the watcher each own their outbox"
        );
        for (venue, base_url) in self.sources.origins() {
            let url = endpoint_url(base_url, allow_mock).with_context(|| format!("vote.sources.{venue}.base_url"))?;
            ensure!(url.path() == "/", "vote.sources.{venue}.base_url is an origin, with no path");
        }
        Ok(())
    }
}

impl SourcesSection {
    /// Each configured venue's name and origin.
    pub(crate) fn origins(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let coinbase = self.coinbase.as_ref().map(|s| ("coinbase", s.base_url.as_str()));
        let kraken = self.kraken.as_ref().map(|s| ("kraken", s.base_url.as_str()));
        let massive = self.massive.as_ref().map(|s| ("massive", s.base_url.as_str()));
        let alpaca = self.alpaca.as_ref().map(|s| ("alpaca", s.base_url.as_str()));
        [coinbase, kraken, massive, alpaca].into_iter().flatten()
    }
}

/// The venue connections of the node config at `path`: its `[feeds.venues]`, checked as the node checks it. The rest of
/// the file is not read, so a release's config loads on a voter's host, which runs none of the node's stores.
/// Error cases:
/// - the file cannot be read or its `[feeds]` section does not parse, names no venues, or fails the node's check
pub(crate) fn load_venues(path: &Path) -> anyhow::Result<VenuesSection> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let release: ReleaseFeeds = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let venues = release.feeds.venues.with_context(|| format!("{} names no [feeds.venues]", path.display()))?;
    venues.validate().with_context(|| format!("validating {}'s feeds.venues", path.display()))?;
    Ok(venues)
}

/// The credential the file at `path` holds, trimmed, never logged.
/// Error cases:
/// - the file cannot be read or is empty; the error names the file alone
pub(crate) fn read_key(path: &Path) -> anyhow::Result<ApiKey> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let key = text.trim();
    ensure!(!key.is_empty(), "{} is empty", path.display());
    Ok(ApiKey::obtained(key.to_owned()))
}

/// The voter's account, which must be apart from the accounts the watcher sends from: two senders at one account
/// would take each other's nonces.
/// Error cases:
/// - A key file cannot be read or holds no key.
/// - The voter's account is `[prove]`'s, `[availability.challenger]`'s, `[availability.responder]`'s,
///   `[quotes.challenger]`'s or `[dispute]`'s.
pub(crate) fn account(cfg: &WatchConfig, section: &VoterSection) -> anyhow::Result<Account> {
    let chain_id = cfg.custody.chain_id;
    let ours = Account::load(&section.key_file, chain_id).context("vote.key_file")?;
    let prover = cfg.prove.as_ref().map(|prove| ("[prove]", &prove.key_file));
    let challenger = cfg
        .availability
        .as_ref()
        .and_then(|section| section.challenger.as_ref())
        .map(|challenger| ("[availability.challenger]", &challenger.key_file));
    let responder = cfg
        .availability
        .as_ref()
        .and_then(|section| section.responder.as_ref())
        .map(|responder| ("[availability.responder]", &responder.key_file));
    let quotes = cfg
        .quotes
        .as_ref()
        .and_then(|section| section.challenger.as_ref())
        .map(|challenger| ("[quotes.challenger]", &challenger.key_file));
    let disputes = cfg.dispute.as_ref().map(|dispute| ("[dispute]", &dispute.key_file));
    for (name, path) in [prover, challenger, responder, quotes, disputes].into_iter().flatten() {
        let theirs = Account::load(path, chain_id).with_context(|| format!("{name}'s key file"))?.address;
        if theirs == ours.address {
            bail!("[vote] names the account {name} sends from, {theirs}: give it a key of its own");
        }
    }
    Ok(ours)
}
