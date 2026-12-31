//! The sources the monitor holds the feeds to. It exports each market's quote times for the sources the config feeds
//! it from, which for the mock it reads from the listing in force at each sample, as the mock quotes from it. Under a
//! production build with venue feeds, it raises Warning `feed_source_unconnected` for a source a market's current
//! listing names that no connection quotes for an instrument it quotes now, unless a change waiting for the market
//! leaves the source out, so a connection removed ahead of the relisting that drops its source raises nothing.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::Engine;
use engine_core::engine::MarketState;
use engine_core::market::ListedSource;
use engine_core::types::MarketId;
use tracing::{info, warn};

use crate::config::{FeedProvider, NodeConfig, VenueConnection};
use crate::feeds;
use crate::feeds::venue::pending_sources;
use crate::monitor::Sample;

/// What the config feeds, as the monitor reads it.
#[derive(Clone, Debug, Default)]
pub struct Fed {
    /// The sources the config feeds each market from (`feeds::with_knock_outs`).
    configured: BTreeMap<MarketId, BTreeSet<String>>,
    /// Whether the mock feeds them, which quotes each market from the sources its listing in force names.
    mock: bool,
    /// Under a production build with venue feeds, each market, contract and venue a connection quotes.
    connected: Option<BTreeSet<(MarketId, Option<String>, String)>>,
    /// The sources an earlier run left alerted as named with no connection quoting them, which the alert outbox
    /// restored at this start (`Fed::restoring`).
    restored: BTreeSet<(MarketId, String)>,
}

/// A source a market's listing in force names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedSource {
    pub name: String,
    /// What it quotes now: the market itself, or the front and next contracts the listing maps to it.
    pub instruments: Vec<Option<String>>,
    /// Whether the change last to apply of those waiting for the market leaves it out.
    pub leaving: bool,
}

/// The sources alerted as named by a market's listing with no connection quoting them, and whether a check has run:
/// the first of a run reasserts every healthy source's health, ending an episode an earlier run left open.
#[derive(Default)]
pub struct Unconnected {
    alerted: BTreeSet<(MarketId, String)>,
    checked: bool,
}

impl Fed {
    /// What `cfg` feeds, holding the connections to the listings in force under a `production` build.
    pub fn of(cfg: &NodeConfig, production: bool) -> Self {
        let venues = cfg.feeds.venues.as_ref().filter(|_| cfg.feeds.provider == FeedProvider::Venues);
        let connected = venues.filter(|_| production).map(|venues| {
            let quoted = |conn: &VenueConnection| {
                let venue = conn.venue.name().to_owned();
                conn.symbols.iter().map(move |s| (s.market, s.contract.clone(), venue.clone())).collect::<Vec<_>>()
            };
            venues.connections.iter().flat_map(quoted).collect()
        });
        let configured = feeds::with_knock_outs(&cfg.feeds, &cfg.genesis.markets);
        Fed { configured, mock: cfg.feeds.provider == FeedProvider::Mock, connected, restored: BTreeSet::new() }
    }

    /// `self`, holding the episodes in `open`, the keys the alert outbox restored, of `feed_source_unconnected`: the
    /// run's first check resolves each that it does not raise, as a relisting a stopped node missed may have dropped
    /// the source.
    pub fn restoring(mut self, open: &[String]) -> Self {
        let named = |key: &str| {
            let fields = key.strip_prefix("feed_source_unconnected{")?.strip_suffix('}')?;
            let (market, venue) = fields.strip_prefix("market=")?.split_once(",venue=")?;
            Some((market.parse().ok()?, venue.to_owned()))
        };
        self.restored.extend(open.iter().filter_map(|key| named(key)));
        self
    }

    /// The sources the config feeds each market from, with no connections held to the listings.
    #[cfg(test)]
    pub fn venues(configured: BTreeMap<MarketId, BTreeSet<String>>) -> Self {
        Fed { configured, ..Fed::default() }
    }

    /// The markets a configured feed prices.
    pub fn markets(&self) -> BTreeSet<MarketId> {
        self.configured.keys().copied().collect()
    }

    /// The sources each market is fed from at `sample`: for the mock, the sources each listing in force names, or the
    /// mock's own for one that names none.
    pub fn sources(&self, sample: &Sample) -> BTreeMap<MarketId, BTreeSet<String>> {
        if !self.mock {
            return self.configured.clone();
        }
        let listed = |id: &MarketId| sample.markets.iter().find(|market| market.id == *id);
        let names = |id: &MarketId| {
            let named = listed(id).map(|market| market.named.iter().map(|named| named.name.clone()).collect());
            feeds::mock_venues(named.unwrap_or_default()).into_iter().collect()
        };
        self.configured.keys().map(|id| (*id, names(id))).collect()
    }
}

impl Unconnected {
    /// Warns once for each source a market's current listing names, and a change waiting for it does not
    /// leave out, that no connection `fed` holds quotes for an instrument it quotes now, and resolves it once one does
    /// or the listing no longer names it. The run's first check also resolves every named source that is healthy and every
    /// source `fed` restored that it does not raise, which ends an episode an earlier run left open, as a relisting
    /// that dropped the source while the node was down would otherwise leave it. A knock-out market takes its
    /// underlying's quotes, so it is passed over.
    pub fn check(&mut self, sample: &Sample, fed: &Fed) {
        let Some(connected) = &fed.connected else { return };
        let mut now = BTreeSet::new();
        let markets = || sample.markets.iter().filter(|market| market.underlying.is_none());
        // At the run's first check an episode an earlier run left open may be ended: every named source counts as
        // alerted for its resolution, none for its firing.
        let mut ended = BTreeSet::new();
        if !std::mem::replace(&mut self.checked, true) {
            let named = markets().flat_map(|market| market.named.iter().map(move |named| (market.id, &named.name)));
            ended = named.map(|(id, name)| (id, name.clone())).chain(fed.restored.iter().cloned()).collect();
        }
        for market in markets() {
            for named in market.named.iter().filter(|named| !named.leaving) {
                let quoted = |instrument: &Option<String>| {
                    connected.contains(&(market.id, instrument.clone(), named.name.clone()))
                };
                if named.instruments.iter().all(quoted) {
                    continue;
                }
                now.insert((market.id, named.name.clone()));
                if self.alerted.insert((market.id, named.name.clone())) {
                    let (id, venue) = (market.id, named.name.as_str());
                    warn!(
                        alert = "feed_source_unconnected",
                        market = id,
                        venue,
                        "{}'s listing names {venue} as a source, but no connection quotes it from {venue}",
                        market.symbol
                    );
                }
            }
        }
        ended.extend(self.alerted.difference(&now).cloned());
        for (id, venue) in ended.difference(&now) {
            let venue = venue.as_str();
            info!(alert_resolved = "feed_source_unconnected", market = *id, venue, "connected, or no longer named");
        }
        self.alerted = now;
    }
}

/// The sources `market`'s current listing names, each with what it quotes now and whether a change waiting for the
/// market, `id`, leaves it out (`feeds::venue::pending_sources`).
pub(super) fn named_now(engine: &Engine, id: MarketId, market: &MarketState) -> Vec<NamedSource> {
    let pending = pending_sources(engine, id);
    let contracts: Vec<&str> = match &market.futures {
        Some(futures) => [Some(futures.contract.as_str()), market.next_contract().map(|next| next.contract.as_str())]
            .into_iter()
            .flatten()
            .collect(),
        None => Vec::new(),
    };
    let instruments = |source: &ListedSource| match market.futures {
        None => vec![None],
        Some(_) => {
            contracts.iter().filter(|c| source.contracts.contains_key(**c)).map(|c| Some((*c).to_owned())).collect()
        }
    };
    (market.spec.sources.iter())
        .map(|source| NamedSource {
            name: source.name.clone(),
            instruments: instruments(source),
            leaving: pending.last().is_some_and(|last| last.iter().all(|listed| listed.name != source.name)),
        })
        .collect()
}
