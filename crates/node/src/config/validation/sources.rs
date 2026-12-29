//! The feeds' venue connections held, at a start on an empty log, to the sources each genesis listing names
//! (`MarketSpec::sources`), which are then the listings in force: a connection quotes a market only as a source its
//! listing names, under that source's product, or for a futures contract under the symbol the listing maps the
//! contract to for it, so the log alone names where each quote came from and the history it can be checked against;
//! and a production build connects every source a listing names. Once the log holds commands, a notice or vote may
//! have changed a market's sources since genesis, so the venue feeds hold each connection to the listings in force
//! instead (`feeds::venue::sources`) and a start refuses nothing for them.

use anyhow::{bail, ensure};
use engine_core::market::{ListedSource, MarketSpec};

use crate::config::feeds::venues_quoting;
use crate::config::validation::left_in_force;
use crate::config::{FeedProvider, NodeConfig};

impl NodeConfig {
    /// Refuses a config about to sequence its genesis on an empty log whose connections contradict its genesis
    /// listings (`refuse_unlisted_sources`), or, when `production` is set, leave a source they name unconnected
    /// (`refuse_unconnected_sources`), so a mistake in a launch config stops the start before anything is sequenced.
    /// Error cases:
    /// - as `refuse_unlisted_sources` and `refuse_unconnected_sources`
    pub fn refuse_genesis_source_mismatch(&self, production: bool) -> anyhow::Result<()> {
        self.refuse_unlisted_sources()?;
        self.refuse_unconnected_sources(production)
    }

    /// Refuses a feeds connection, whatever the provider, that quotes a genesis market whose listing names sources as
    /// a source it does not name, under another symbol than that source's product, or for a futures contract under
    /// another symbol than the listing maps the contract to for the source. A market the genesis does not list, or
    /// whose listing names none, is left to the engine, which takes a quote from any source only while none are named.
    /// Error cases:
    /// - a connection quoting a genesis market as a source its listing does not name
    /// - a connection quoting it under another symbol than its listing names for the source and the contract
    pub(super) fn refuse_unlisted_sources(&self) -> anyhow::Result<()> {
        for conn in self.feeds.venues.iter().flat_map(|venues| &venues.connections) {
            let name = conn.venue.name();
            for quoted in &conn.symbols {
                let named = |market: &&MarketSpec| market.id == quoted.market && !market.sources.is_empty();
                let Some(market) = self.genesis.markets.iter().find(named) else { continue };
                let (id, symbol) = (market.id, &market.symbol);
                let Some(source) = market.source(name) else {
                    bail!("feeds: {name} quotes market {id} ({symbol}), whose listing names no source {name}");
                };
                let (listed, what) = match &quoted.contract {
                    None => (Some(&source.product), "product".to_owned()),
                    Some(contract) => (source.contracts.get(contract), format!("contract {contract}")),
                };
                ensure!(
                    listed == Some(&quoted.symbol),
                    "feeds: {name} quotes market {id} ({symbol}) under {}, but its listing names {name}'s {what} as {}",
                    quoted.symbol,
                    listed.map_or("nothing", String::as_str)
                );
            }
        }
        Ok(())
    }

    /// Refuses, when `production` is set, a genesis market with a source its listing names that no venue connection
    /// quotes for an instrument the source quotes: the market itself, or each futures contract the listing maps to the
    /// source that is in force at `[feeds.venues] quoted_from`, as `refuse_unmet_min_sources` reads them. A knock-out
    /// market takes its underlying's quotes, so no connection quotes it.
    /// Error cases:
    /// - `production` is set and a source a genesis listing names is not connected for an instrument it quotes
    pub(super) fn refuse_unconnected_sources(&self, production: bool) -> anyhow::Result<()> {
        if !production {
            return Ok(());
        }
        let cutoff = self.feeds.venues.as_ref().and_then(|venues| venues.quoted_from).map(|at| at.timestamp_millis());
        let connections = match (&self.feeds.venues, self.feeds.provider) {
            (Some(venues), FeedProvider::Venues) => venues.connections.as_slice(),
            _ => &[],
        };
        let quotes = |source: &ListedSource, instrument: Option<&str>| {
            instrument.is_none_or(|contract| source.contracts.contains_key(contract))
        };
        let unmet: Vec<String> = (self.genesis.markets.iter().filter(|market| market.knock_out.is_none()))
            .flat_map(|market| {
                let live = left_in_force(market, cutoff);
                let quoting = venues_quoting(connections, &live);
                let missing = |source: &ListedSource| {
                    (quoting.iter())
                        .filter(|(instrument, by)| quotes(source, **instrument) && !by.contains(source.name.as_str()))
                        .map(|(instrument, _)| {
                            let contract = instrument.map(|c| format!(" contract {c}")).unwrap_or_default();
                            format!("market {} ({}){contract} from {}", market.id, market.symbol, source.name)
                        })
                        .collect::<Vec<_>>()
                };
                market.sources.iter().flat_map(missing).collect::<Vec<_>>()
            })
            .collect();
        ensure!(
            unmet.is_empty(),
            "a production build refuses a genesis market whose listing names a source no venue connection quotes: {}",
            unmet.join("; ")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
