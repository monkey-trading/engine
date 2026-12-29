//! The per-connection feed alerts a release leaves without a connection. A feed raises each of them under the
//! connection's `venue` and `feed` (its URL), the `symbol` it quotes and the `market` it prices, and resolves it only
//! while that connection runs, so an episode an earlier run left open for a symbol this config no longer quotes would
//! stay open for good: the outbox restores it at each start and no code logs its key again.

use std::collections::{BTreeMap, BTreeSet};

use tracing::info;

use crate::config::{FeedProvider, FeedsSection};

/// Resolves each episode in `restored` (the keys the alert outbox held open at the start) of a per-connection feed
/// alert whose `feed` and `symbol` no connection of `feeds` quotes, under the alert's own name. An episode of a symbol
/// a connection still quotes is left to the feed, which resolves it once the symbol is healthy.
pub fn resolve_dropped(feeds: &FeedsSection, restored: &[String]) {
    let venues = feeds.venues.as_ref().filter(|_| feeds.provider == FeedProvider::Venues);
    let quoted: BTreeSet<(&str, &str)> = venues
        .into_iter()
        .flat_map(|venues| &venues.connections)
        .flat_map(|conn| conn.symbols.iter().map(move |quoted| (conn.url.as_str(), quoted.symbol.as_str())))
        .collect();
    for key in restored {
        let Some((alert, fields)) = per_connection(key) else { continue };
        let (venue, feed, symbol, market) = (fields["venue"], fields["feed"], fields["symbol"], fields["market"]);
        if !quoted.contains(&(feed, symbol)) {
            info!(
                alert_resolved = alert,
                venue, feed, symbol, market, "no connection of this release quotes this symbol"
            );
        }
    }
}

/// The alert and fields of the episode `key` (`name{field=value,...}`), when it is a per-connection feed alert: one
/// named `venue_...` or `feed_source_...` whose fields are exactly `feed`, `market`, `symbol` and `venue`.
fn per_connection(key: &str) -> Option<(&str, BTreeMap<&str, &str>)> {
    let (alert, fields) = key.strip_suffix('}')?.split_once('{')?;
    if !(alert.starts_with("venue_") || alert.starts_with("feed_source_")) {
        return None;
    }
    let fields: BTreeMap<&str, &str> = fields.split(',').filter_map(|field| field.split_once('=')).collect();
    fields.keys().copied().eq(["feed", "market", "symbol", "venue"]).then_some((alert, fields))
}

#[cfg(test)]
mod tests;
