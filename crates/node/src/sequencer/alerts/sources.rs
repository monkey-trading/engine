//! A venue's quote held, at its stamp, to the symbol the market's current listing names its source under. A feed holds
//! its symbols to the listings the engine last answered it with (`feeds::venue::sources`), so a quote it sent before
//! a relisting can reach the sequencer after it: one whose source the listing then names under another symbol for its
//! instrument would price the market from another instrument under a name the engine takes, so it is dropped, after
//! any change due at its stamp applies, under Critical `feed_source_mismatch`, paged once an episode under the key the
//! feed raises it under, whose resolution by the feed ends it. A symbol compare on the sequencer's thread, waiting on
//! nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use engine_core::command::Command;
use engine_core::types::MarketId;
use tracing::error;

use crate::feeds::venue::{MISMATCH, contradicts};
use crate::sequencer::Sequencer;
use crate::sequencer::messages::QuoteOrigin;

/// The episodes of `feed_source_mismatch` the sequencer paged: the symbols each connection, by market, venue and
/// feed, was paged for, since a futures connection quotes a market under one symbol for each contract.
#[derive(Default)]
pub(in crate::sequencer) struct SourcesAlert {
    paged: BTreeMap<(MarketId, &'static str, Arc<str>), BTreeSet<String>>,
}

impl Sequencer {
    /// Whether `cmd`, a venue's quote from `origin`, is dropped at its stamp because the market's current listing
    /// names the connection's venue under another symbol for the quote's instrument (`contradicts`). Pages Critical
    /// `feed_source_mismatch` the first time an episode drops one; an agreeing quote from the same connection and
    /// symbol ends the episode.
    pub(in crate::sequencer) fn withholds(&mut self, cmd: &Command, origin: &QuoteOrigin) -> bool {
        let Command::Prices { market, quotes } = cmd else { return false };
        let Some(state) = self.engine.markets().get(market) else { return false };
        let symbol = origin.symbol.as_str();
        for quote in quotes.iter().filter(|quote| quote.source == origin.venue) {
            let key = (*market, origin.venue, origin.feed.clone());
            let Some(listed) = contradicts(&state.spec.sources, &quote.source, quote.contract.as_deref(), symbol)
            else {
                if let Some(paged) = self.sources_alert.paged.get_mut(&key) {
                    paged.remove(symbol);
                    if paged.is_empty() {
                        self.sources_alert.paged.remove(&key);
                    }
                }
                continue;
            };
            let paged = self.sources_alert.paged.entry(key).or_default();
            if !paged.contains(symbol) {
                paged.insert(origin.symbol.clone());
                let (venue, feed) = (origin.venue, &*origin.feed);
                error!(
                    alert = MISMATCH,
                    venue,
                    feed,
                    symbol,
                    market = *market,
                    "market {market}'s listing names {venue} as {listed}, but a quote reached the sequencer from a \
                     connection quoting {symbol}: dropped at its stamp"
                );
            }
            return true;
        }
        false
    }
}
