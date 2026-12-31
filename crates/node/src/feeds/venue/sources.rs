//! A connection's quotes held to the sources each market's current listing names (`MarketSpec::sources`). The engine
//! knows a quote only by its source's name, so a symbol whose source the listing names under another product, or for
//! a futures contract under another symbol, would price the market from another instrument under a name the engine
//! takes: its quotes are withheld under Critical `feed_source_mismatch` until the listing and the connection agree,
//! and the market may go unpriced meanwhile. A symbol whose source the listing does not name is held back under
//! Warning `feed_source_unnamed`, as the engine would reject its quotes. A change waiting for the market, a passed
//! vote's listing or a listing notice that has not lapsed, counts as naming what it names, so a connection added ahead
//! of the relisting is held back with no alert. A market whose listing names no sources takes a quote from any, so
//! nothing is held back for it. The sequencer checks each quote again at its stamp (`contradicts`), so one sent just
//! before a relisting is not taken under the source's name after it.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::Engine;
use engine_core::command::AdminCommand;
use engine_core::engine::MarketState;
use engine_core::market::ListedSource;
use engine_core::types::MarketId;
use tokio::time::Instant;
use tracing::{debug, error, info};

use crate::feeds::venue::VenueFeed;

/// The alert a symbol whose source the listing names under another symbol is withheld under.
pub(crate) const MISMATCH: &str = "feed_source_mismatch";
/// The alert a symbol whose source the listing does not name is held back under.
const UNNAMED: &str = "feed_source_unnamed";

/// What a market's current listing names as its sources and contracts, and the sources each change waiting for it
/// names (`pending_sources`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Named {
    pub listed: Vec<ListedSource>,
    /// Whether the market prices from futures, and the contracts its listing names.
    pub futures: bool,
    pub contracts: Vec<String>,
    pub pending: Vec<Vec<ListedSource>>,
}

/// Each listed market's `Named`, as a feed judges its symbols by before the engine first answers it.
pub type Listings = BTreeMap<MarketId, Named>;

/// What the current listing, and a change waiting for the market, say of a symbol a connection quotes it under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// The listing names no sources, or names the connection's source under the symbol.
    Agrees,
    /// The listing does not, but a waiting change names the source under the symbol: held back with no alert.
    Pending,
    /// Neither names the source for the instrument.
    Unnamed,
    /// The listing does not name the symbol's contract, and no waiting change maps it to the source.
    ContractUnnamed,
    /// The listing, or the waiting change where the listing does not name the source for the instrument, names it
    /// under this other symbol.
    Mismatch(String),
}

impl Named {
    /// Whether the listing names `contract`, as `MarketState::names_contract` reads it.
    fn names_contract(&self, contract: Option<&str>) -> bool {
        match contract {
            None => !self.futures,
            Some(contract) => self.futures && self.contracts.iter().any(|listed| listed == contract),
        }
    }
}

impl VenueFeed {
    /// Judges every symbol against `listings` before the engine answers, so no quote of a mismatched symbol goes
    /// ahead of the answer: a market `listings` does not hold, and a contract its listing does not name that no
    /// waiting change maps, are left for the answer to judge. Each symbol whose market `listings` holds, and that
    /// neither source alert holds back, then logs its health, so an episode a run before the start left open ends.
    pub(super) fn judge_sources(&mut self, listings: &Listings) {
        let source = self.conn.venue.name();
        let (mut mismatched, mut unnamed) = (BTreeMap::new(), BTreeSet::new());
        for (symbol, instrument) in &self.instruments {
            let Some(market) = listings.get(&instrument.market) else { continue };
            let contract = instrument.contract.as_deref();
            let listed = (market.listed.as_slice(), market.names_contract(contract));
            let pending: Vec<&[ListedSource]> = market.pending.iter().map(Vec::as_slice).collect();
            match judge(listed, &pending, source, contract, symbol) {
                Verdict::Agrees | Verdict::ContractUnnamed => {}
                Verdict::Pending => {
                    self.idle.insert(symbol.clone());
                }
                Verdict::Unnamed => {
                    unnamed.insert(symbol.clone());
                }
                Verdict::Mismatch(listed) => {
                    mismatched.insert(symbol.clone(), listed);
                }
            }
        }
        self.hold_sources(mismatched, unnamed);
        // A symbol whose market `listings` holds, and that neither source alert holds back, reasserts its health, which
        // ends an episode an earlier run left open; one whose market `listings` does not hold waits for the answer.
        // A feed that sends every symbol raises neither alert, so it has no episode to end.
        if self.send_held {
            return;
        }
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        for (symbol, instrument) in
            self.instruments.iter().filter(|(_, instrument)| listings.contains_key(&instrument.market))
        {
            let market = instrument.market;
            for alert in [MISMATCH, UNNAMED] {
                if !self.held_back.get(alert).is_some_and(|held| held.contains(symbol)) {
                    info!(alert_resolved = alert, venue, feed, symbol, market, "no source rule holds this symbol back");
                }
            }
        }
    }

    /// Withholds the `mismatched` symbols, each with the symbol the listing names its source under, under Critical
    /// `feed_source_mismatch`, and holds back the `unnamed` ones under Warning `feed_source_unnamed`: each alerted once
    /// as it is newly held, and resolved and taken again as it is released. A feed that sends every symbol
    /// (`Held::send_held`) logs both at debug level instead.
    pub(super) fn hold_sources(&mut self, mismatched: BTreeMap<String, String>, unnamed: BTreeSet<String>) {
        let message = "the market's listing does not name this source for the symbol's instrument, so its quotes are \
                       held back";
        self.hold_back(UNNAMED, message, unnamed);
        let (venue, feed) = (self.conn.venue.name(), self.conn.url.as_str());
        let held = self.held_back.entry(MISMATCH).or_default();
        let now_held: BTreeSet<String> = mismatched.keys().cloned().collect();
        let released: Vec<String> = held.difference(&now_held).cloned().collect();
        let added: Vec<String> = now_held.difference(held).cloned().collect();
        *held = now_held;
        for symbol in added {
            let instrument = &self.instruments[&symbol];
            let (market, listed) = (instrument.market, &mismatched[&symbol]);
            if self.send_held {
                debug!(reason = MISMATCH, venue, feed, symbol, market, listed, "sent all the same");
                continue;
            }
            let what =
                instrument.contract.as_ref().map_or("product".to_owned(), |c| format!("symbol for contract {c}"));
            error!(
                alert = MISMATCH,
                venue,
                feed,
                symbol,
                market,
                "market {market}'s listing names {venue}'s {what} as {listed}, but this connection quotes \
                 {symbol}: its quotes for the market are withheld until the two agree"
            );
        }
        for symbol in released {
            let market = self.instruments[&symbol].market;
            if self.send_held {
                debug!(reason = MISMATCH, venue, feed, symbol, market, "no longer withheld for a mismatch");
            } else {
                info!(alert_resolved = MISMATCH, venue, feed, symbol, market, "no longer withheld for a mismatch");
            }
            self.last_quote.insert(symbol, Instant::now());
        }
    }
}

/// Each market `engine` lists, with what its listing and a change waiting for it name.
pub fn listings(engine: &Engine) -> Listings {
    let named = |(id, market): (&MarketId, &MarketState)| {
        let contracts = market.spec.contracts.iter().map(|listed| listed.contract.clone()).collect();
        let pending = pending_sources(engine, *id).into_iter().map(<[ListedSource]>::to_vec).collect();
        let (listed, futures) = (market.spec.sources.clone(), market.futures.is_some());
        (*id, Named { listed, futures, contracts, pending })
    };
    engine.markets().iter().map(named).collect()
}

/// The sources each change waiting for `market` names, in the order they apply: a listing notice for it that has not
/// lapsed, then each passed vote's listing of it waiting to apply, each that names any. The last is the sources the
/// market will take once every change has applied.
pub(crate) fn pending_sources(engine: &Engine, market: MarketId) -> Vec<&[ListedSource]> {
    let notice =
        engine.operator_bounds().markups.get(&market).filter(|notice| !engine.notice_lapsed(notice.effective_at));
    let voted = engine.governance().pending.iter().filter_map(|change| match &change.command {
        AdminCommand::UpsertMarket(spec) if spec.id == market => Some(spec),
        AdminCommand::RelistMarkets { specs } => specs.iter().find(|spec| spec.id == market),
        _ => None,
    });
    let voted = voted.map(|spec| spec.sources.as_slice());
    notice.and_then(|notice| notice.sources.as_deref()).into_iter().chain(voted).filter(|s| !s.is_empty()).collect()
}

/// Judges a connection of `venue` quoting `contract`, or the market itself, under `symbol`, against the sources the
/// current listing names (`listed`), whether it names the contract (`names_contract`, `MarketState::names_contract`),
/// and the sources each change waiting for the market names (`pending`): any of them naming the source under the
/// symbol holds it back with no alert.
pub(super) fn judge(
    (listed, names_contract): (&[ListedSource], bool),
    pending: &[&[ListedSource]],
    venue: &str,
    contract: Option<&str>,
    symbol: &str,
) -> Verdict {
    let mut waiting = pending.iter().filter_map(|pending| named(pending, venue, contract));
    let pending = waiting.clone().find(|pending| *pending == symbol).or_else(|| waiting.next());
    if !names_contract {
        return match pending {
            Some(pending) if pending == symbol => Verdict::Pending,
            Some(pending) => Verdict::Mismatch(pending.to_owned()),
            None => Verdict::ContractUnnamed,
        };
    }
    if listed.is_empty() {
        return Verdict::Agrees;
    }
    let current = named(listed, venue, contract);
    if current == Some(symbol) {
        return Verdict::Agrees;
    }
    match (current, pending) {
        (_, Some(pending)) if pending == symbol => Verdict::Pending,
        (Some(listed), _) | (None, Some(listed)) => Verdict::Mismatch(listed.to_owned()),
        (None, None) => Verdict::Unnamed,
    }
}

/// The symbol `listed` names `venue` under for `contract`, or for the market itself, when it is another than `symbol`:
/// a quote from that connection would price the market from another instrument under a name the engine takes.
pub(crate) fn contradicts<'s>(
    listed: &'s [ListedSource],
    venue: &str,
    contract: Option<&str>,
    symbol: &str,
) -> Option<&'s str> {
    named(listed, venue, contract).filter(|listed| *listed != symbol)
}

/// The symbol `sources` names `venue` under for `contract`, or for the market itself: its product, or the symbol it
/// maps the contract to.
fn named<'s>(sources: &'s [ListedSource], venue: &str, contract: Option<&str>) -> Option<&'s str> {
    let source = sources.iter().find(|source| source.name == venue)?;
    match contract {
        None => Some(source.product.as_str()),
        Some(contract) => source.contracts.get(contract).map(String::as_str),
    }
}

#[cfg(test)]
mod tests;
