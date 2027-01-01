//! This module defines the `[quotes]` section of the watcher's config, and checks it at load. The section holds what a
//! watcher needs to check every venue quote that the trading server logged.
//!
//! The section names the trading server's published node config, whose venue connections the watcher opens itself. It
//! names the watcher's own vendor keys, the venues' published history, and the `PriceVote` contract whose rule set
//! judges each quote. For a watcher that challenges, it also names the account that bonds its challenges.
//!
//! The section is checked at load (`QuotesSection::validate`). The watcher rejects a config in which no connection of
//! the node config opens. It also rejects one in which an opened venue, whose history the second check reads, has no
//! `[quotes.sources]` section. The challenger's account must be apart from every other account that the watcher sends
//! from (`account`).
//!
//! This module does not open the connections. The recorder (`recorder`) does that.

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

/// The shortest retention, ten minutes. It covers a quote's window, the publication margin, and the copy's usual lag
/// behind the stream.
const MIN_RETENTION: Duration = Duration::from_secs(600);

/// The watcher's check of the trading server's venue quotes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotesSection {
    /// The deployment's `PriceVote` contract. Its current rule set sets each quote's window and tolerance, and a
    /// challenger opens its challenges on it.
    pub price_vote: Address,
    /// The trading server's published config. The watcher opens the connections that its `[feeds.venues]` names, and
    /// lists the markets that its `[genesis]` names. It reads nothing else of the file.
    pub node_config: PathBuf,
    /// The files that hold the watcher's own vendor keys. Each file goes under the name of the delivered secret that
    /// the node config's connection names in `api_key_secret`, or in a key pair's `key_id_secret` and
    /// `secret_key_secret`. For a connection that names an environment variable instead, in `api_key_env`, or in a key
    /// pair's `key_id_env` and `secret_key_env`, the file goes under the variable's name. The watcher never reads a key
    /// from its own environment. A connection whose key is not given here is not opened, and its sources' quotes are
    /// reported as unchecked.
    #[serde(default)]
    pub keys: BTreeMap<String, PathBuf>,
    /// The venues' published history, read in the same way as `engine vote` reads it. The second check reads it for a
    /// quote that the watcher's own record finds outside its tolerance.
    pub sources: SourcesSection,
    /// How long the watcher stores each source's books, at least ten minutes. It should be as long as the watcher's
    /// copy of the log may trail the operator's stream. A quote older than the record is reported as unchecked.
    #[serde(with = "humantime_serde", default = "default_retention")]
    pub retention: Duration,
    /// When present, the watcher challenges each quote that both checks find outside its tolerance. When absent, the
    /// watcher only pages.
    #[serde(default)]
    pub challenger: Option<QuoteChallenger>,
}

/// The account that bonds the watcher's price challenges, funded with USDC for the bonds and ether for gas.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteChallenger {
    /// A file that holds the account's secp256k1 private key in hex, read once at the start and never logged. The
    /// account must be apart from every other account that the watcher or `engine vote` sends from. The watcher's
    /// start rejects an account that another of its sections uses, and the voter's start rejects the challenger's
    /// account.
    pub key_file: PathBuf,
}

/// Returns the default retention, two hours.
fn default_retention() -> Duration {
    Duration::from_secs(7_200)
}

impl QuotesSection {
    /// Checks the contract, the retention, the node config's connections and the history's origins.
    /// Error cases:
    /// - The contract is the zero address.
    /// - The retention is shorter than ten minutes.
    /// - The node config cannot be read, or its `[feeds.venues]` fails the node's check (`vote::config::load_venues`).
    /// - A key's file name is empty.
    /// - No connection of the node config opens under the keys given.
    /// - A connection that opens is of Coinbase, Kraken, Massive or Alpaca, and `sources` has no section for its venue.
    ///   The second check reads the published history of these four venues only.
    /// - A history source's origin has a path, or is not HTTPS. Loopback HTTP passes only with `allow_mock`.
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
        // The second check needs a section for each venue whose history it can read. A venue that it cannot read, such
        // as Bitstamp, CME or TraderMade, needs none. A quote from such a venue that the record finds outside its
        // tolerance counts as unchecked. It is never paged or challenged.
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

/// Returns the challenger's account. The account must be apart from the accounts that `[prove]`,
/// `[availability.challenger]`, `[availability.responder]` and `[dispute]` send from, because two senders at one
/// account would take each other's nonces. The voter's key is not read here. The voter rejects the challenger's
/// account itself (`vote::config::account`).
/// Error cases:
/// - A key file cannot be read or holds no key.
/// - The challenger's account is another section's.
pub(crate) fn account(cfg: &WatchConfig, challenger: &QuoteChallenger) -> anyhow::Result<Account> {
    let chain_id = cfg.custody.chain_id;
    let ours = Account::load(&challenger.key_file, chain_id).context("quotes.challenger.key_file")?;
    let others = [
        cfg.prove.as_ref().map(|prove| ("[prove]", &prove.key_file)),
        cfg.availability
            .as_ref()
            .and_then(|section| section.challenger.as_ref())
            .map(|challenger| ("[availability.challenger]", &challenger.key_file)),
        cfg.availability
            .as_ref()
            .and_then(|section| section.responder.as_ref())
            .map(|responder| ("[availability.responder]", &responder.key_file)),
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
