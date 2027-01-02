//! From `V122`, the sources a listing takes venue quotes from (`MarketSpec::sources`): each by the name its quotes
//! carry, with the source's own product for the market and, for a futures market, its own symbol for each contract it
//! quotes, so the log alone maps a quote to the history its source publishes. A market whose listing names sources
//! refuses a quote from any other, or for a contract the listing does not map to its source (`Engine::store_quotes`).
//! Each such rejection is a `PricesRejected` event whose reason names the source. The rejection of one quote does not
//! reject the price's other quotes.
//!
//! Every first listing from `V122` names them, but a knock-out market's, which are its underlying's, as it prices from
//! its underlying's quotes, and an option series' or a binary's, which take no venue quote. An `UpsertMarket` that
//! relists an underlying carries its sources to its knock-out markets in the same command (`Engine::knock_out_family`).
//! A market listed before `V122` names none and takes a quote from any source until a relisting names them; only a
//! listing notice or a vote changes a market's sources (`listing_bounds`), and no relisting goes back to naming none.
//!
//! A relisting drops each stored quote that its listing no longer accepts (`MarketState::drop_unlisted_quotes`). It
//! does this for both the front contract and the next contract. The dropped quotes are those from a source that the
//! listing leaves out, and those for a contract that the listing no longer maps to their source.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::engine::{Engine, MarketState};
use crate::market::MarketSpec;
use crate::price::SourceQuote;
use crate::protocol::ProtocolVersion;

/// A source a listing takes venue quotes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListedSource {
    /// The name its quotes carry (`SourceQuote::source`).
    pub name: String,
    /// The source's own product for the market: its symbol for a market priced from spot quotes, and its root for one
    /// priced from futures.
    pub product: String,
    /// For a market priced from futures, the source's own symbol for each contract it quotes, by the contract's code.
    /// Empty for a market priced from spot quotes, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contracts: BTreeMap<String, String>,
}

impl MarketSpec {
    /// The source the listing names `name`, if it does.
    pub fn source(&self, name: &str) -> Option<&ListedSource> {
        self.sources.iter().find(|source| source.name == name)
    }

    /// Checks the sources the listing names, if it names any: at least `min_sources` of them, each named once with a
    /// product, and for a market priced from futures each listed contract mapped to a symbol by at least `min_sources`
    /// of them and no other contract mapped.
    /// Error cases:
    /// - sources named for an option series or a binary
    /// - fewer sources than `min_sources`
    /// - a source with no name or no product, or one named twice
    /// - a contract mapped by a source of a market not priced from futures
    /// - a source mapping a contract the market does not list, or mapping one to no symbol
    /// - a listed contract mapped by fewer sources than `min_sources`
    pub(crate) fn validate_sources(&self) -> Result<(), String> {
        if self.sources.is_empty() {
            return Ok(());
        }
        if self.derived_mark() {
            return Err("an option series or a binary takes no venue quotes, so names no sources".into());
        }
        let needed = self.price_rules.min_sources;
        if self.sources.len() < needed {
            return Err(format!("a listing names at least min_sources ({needed}) sources"));
        }
        let mut named = BTreeSet::new();
        for source in &self.sources {
            if source.name.is_empty() || source.product.is_empty() {
                return Err("a listed source has a name and a product".into());
            }
            if !named.insert(source.name.as_str()) {
                return Err(format!("source {} is named twice", source.name));
            }
            if self.contracts.is_empty() && !source.contracts.is_empty() {
                return Err(format!("source {} maps contracts of a market not priced from futures", source.name));
            }
            for (contract, symbol) in &source.contracts {
                if !self.contracts.iter().any(|listed| listed.contract == *contract) {
                    return Err(format!(
                        "source {} maps contract {contract}, which the market does not list",
                        source.name
                    ));
                }
                if symbol.is_empty() {
                    return Err(format!("source {} maps contract {contract} to no symbol", source.name));
                }
            }
        }
        for listed in &self.contracts {
            let mapped = self.sources.iter().filter(|source| source.contracts.contains_key(&listed.contract)).count();
            if mapped < needed {
                return Err(format!(
                    "contract {} is mapped by fewer sources than min_sources ({needed})",
                    listed.contract
                ));
            }
        }
        Ok(())
    }

    /// Why the listing refuses `quote`'s source, or `None` when it takes it: a listing that names no sources takes a
    /// quote from any, and one that does a quote from a source it names.
    pub(crate) fn unlisted_source(&self, quote: &SourceQuote) -> Option<String> {
        (!self.sources.is_empty() && self.source(&quote.source).is_none())
            .then(|| format!("quote from {}, a source the market's listing does not name", quote.source))
    }

    /// Why the listing refuses `quote`'s contract from its source, or `None` when it takes it: a listing that names
    /// sources takes a quote for a contract only from a source it maps the contract to.
    pub(crate) fn unmapped_contract(&self, quote: &SourceQuote) -> Option<String> {
        let (source, contract) = (self.source(&quote.source)?, quote.contract.as_deref()?);
        (!source.contracts.contains_key(contract)).then(|| {
            format!(
                "quote from {} for contract {contract}, which the market's listing does not map to it",
                quote.source
            )
        })
    }
}

impl MarketState {
    /// Drops the quotes held, of either contract, from a source the listing does not take them from.
    pub(crate) fn drop_unlisted_quotes(&mut self) {
        let spec = &self.spec;
        let takes =
            |quote: &SourceQuote| spec.unlisted_source(quote).is_none() && spec.unmapped_contract(quote).is_none();
        self.quotes.retain(|_, quote| takes(quote));
        if let Some(futures) = &mut self.futures {
            futures.next_quotes.retain(|_, quote| takes(quote));
        }
    }
}

impl Engine {
    /// Checks the sources a listing of `spec` names against the version and the market's listing: none before `V122`;
    /// from it, a first listing of a market that is neither a knock-out market, which takes its underlying's
    /// (`Engine::check_knock_out_listing`), nor an option series or a binary names them, and a relisting of a market
    /// whose listing names them names them too.
    /// Error cases:
    /// - sources named before `V122`
    /// - from `V122`, a first listing that names none, or a relisting that names none of a market whose listing does
    pub(crate) fn check_listing_sources(&self, spec: &MarketSpec) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V122 {
            if !spec.sources.is_empty() {
                return Err(format!("a listing's sources need protocol {:?}", ProtocolVersion::V122));
            }
            return Ok(());
        }
        if !spec.sources.is_empty() || spec.knock_out.is_some() || spec.derived_mark() {
            return Ok(());
        }
        match self.markets.get(&spec.id) {
            None => Err("a listing names the sources its market takes quotes from".into()),
            Some(listed) if !listed.spec.sources.is_empty() => Err("a relisting names its market's sources".into()),
            Some(_) => Ok(()),
        }
    }
}
