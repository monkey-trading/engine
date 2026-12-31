//! The `[quotes]` section: what a watcher needs to check every venue quote the trading server logged. It names the
//! trading server's published config, whose venue connections the watcher opens itself, the watcher's own vendor keys,
//! the venues' published history, the `PriceVote` contract whose rule set judges each quote and, for a watcher that
//! challenges, the account that bonds its challenges.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::{Context, bail, ensure};
use serde::Deserialize;

use crate::ct_watch::endpoint_url;
use crate::vote::SourcesSection;
use crate::vote::sources::Sources;
use crate::watch::WatchConfig;
use crate::watch::prove::account::Account;
use crate::watch::quotes::recorder;

/// The shortest retention: a quote's window, the publication margin and the copy's usual lag behind the stream.
const MIN_RETENTION: Duration = Duration::from_secs(600);

/// The watcher's check of the trading server's venue quotes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotesSection {
    /// The deployment's `PriceVote` contract: its current rule set sets each quote's window and tolerance, and a
    /// challenger opens its challenges on it.
    pub price_vote: Address,
    /// The trading server's published config. The watcher opens the connections its `[feeds.venues]` names and lists
    /// the markets its `[genesis]` names; it reads nothing else of the file.
    pub node_config: PathBuf,
    /// The files holding the watcher's own vendor keys, each under the name of the delivered secret the node config's
    /// connection names (`api_key_secret`, or a key pair's `key_id_secret` and `secret_key_secret`), or of the
    /// environment variable it names (`api_key_env`, or a key pair's `key_id_env` and `secret_key_env`): the watcher
    /// never reads a key from its own environment. A connection whose key is not given here is not opened, and its
    /// sources' quotes are reported unchecked.
    #[serde(default)]
    pub keys: BTreeMap<String, PathBuf>,
    /// The venues' published history, read as `engine vote` reads it, for the second check of a quote the watcher's
    /// own record finds outside its tolerance.
    pub sources: SourcesSection,
    /// How long the watcher keeps each source's books: at least ten minutes, and as long as its copy of the log may
    /// trail the operator's stream. A quote older than the record is reported unchecked.
    #[serde(with = "humantime_serde", default = "default_retention")]
    pub retention: Duration,
    /// Present, the watcher challenges each quote that both checks find outside its tolerance; absent, it only pages.
    #[serde(default)]
    pub challenger: Option<QuoteChallenger>,
}

/// The account that bonds the watcher's price challenges: funded with USDC for the bonds and ether for gas.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteChallenger {
    /// A file holding the account's secp256k1 private key in hex, read once at the start and never logged: an account
    /// apart from every other account the watcher or `engine vote` sends from, which the start refuses to share.
    pub key_file: PathBuf,
}

/// Two hours.
fn default_retention() -> Duration {
    Duration::from_secs(7_200)
}

impl QuotesSection {
    /// Checks the contract, the retention, the node config's connections and the history's origins.
    /// Error cases:
    /// - the contract is the zero address, or the retention is shorter than ten minutes
    /// - the node config cannot be read, or its `[feeds.venues]` fails the node's check (`vote::config::load_venues`)
    /// - a key's file name is empty
    /// - no connection of the node config opens under the keys given
    /// - a connection that opens is of a venue whose published history the second check reads, and `sources` has no
    ///   section for it
    /// - a history source's origin is not HTTPS (or loopback HTTP with `allow_mock`), or has a path
    pub(crate) fn validate(&self, allow_mock: bool) -> anyhow::Result<()> {
        ensure!(!self.price_vote.is_zero(), "quotes.price_vote is the zero address");
        ensure!(self.retention >= MIN_RETENTION, "quotes.retention must be at least ten minutes");
        let venues = crate::vote::load_venues(&self.node_config).context("quotes.node_config")?;
        for (name, path) in &self.keys {
            ensure!(!path.as_os_str().is_empty(), "quotes.keys.{name} names no file");
        }
        let opened = recorder::opening(self, &venues);
        ensure!(
            !opened.is_empty(),
            "quotes.keys gives no key that a connection of quotes.node_config names, so none opens: add the keys of \
             at least one"
        );
        // A recorded source with no history to check it against could never be confirmed, so a quote of it the
        // record finds outside its tolerance would go unchallenged.
        for conn in venues.connections.iter().filter(|conn| opened.contains(&conn.venue.name())) {
            let venue = conn.venue.name();
            let Some(section) = Sources::section(conn.venue) else { continue };
            ensure!(
                self.sources.origins().any(|(name, _)| name == section),
                "quotes.node_config opens a {venue} connection, whose published history the second check reads: add \
                 a [quotes.sources.{section}] section"
            );
        }
        for (venue, base_url) in self.sources.origins() {
            let url = endpoint_url(base_url, allow_mock).with_context(|| format!("quotes.sources.{venue}.base_url"))?;
            ensure!(url.path() == "/", "quotes.sources.{venue}.base_url is an origin, with no path");
        }
        Ok(())
    }
}

/// The challenger's account, which must be apart from the accounts `[prove]`, `[availability.challenger]` and
/// `[dispute]` send from: two senders at one account would take each other's nonces. The voter's key is not read here;
/// the voter refuses an account of the challenger's (`vote::config::account`).
/// Error cases:
/// - a key file cannot be read or holds no key, or the challenger's account is another section's
pub(crate) fn account(cfg: &WatchConfig, challenger: &QuoteChallenger) -> anyhow::Result<Account> {
    let chain_id = cfg.custody.chain_id;
    let ours = Account::load(&challenger.key_file, chain_id).context("quotes.challenger.key_file")?;
    let others = [
        cfg.prove.as_ref().map(|prove| ("[prove]", &prove.key_file)),
        cfg.availability
            .as_ref()
            .and_then(|section| section.challenger.as_ref())
            .map(|challenger| ("[availability.challenger]", &challenger.key_file)),
        cfg.dispute.as_ref().map(|dispute| ("[dispute]", &dispute.key_file)),
    ];
    for (section, path) in others.into_iter().flatten() {
        let other = Account::load(path, chain_id).with_context(|| format!("{section}'s key file"))?;
        if other.address == ours.address {
            bail!(
                "[quotes.challenger] names the account {section} sends from, {}: give it a key of its own",
                ours.address
            );
        }
    }
    Ok(ours)
}

#[cfg(test)]
mod tests;
