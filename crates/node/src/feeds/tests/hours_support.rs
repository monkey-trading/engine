//! The genesis the market-hours feed tests boot on: the dev genesis's crypto markets and the listings a test names,
//! each naming as its sources the venues the tests quote from.

use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::market::MarketSpec;
use engine_core::types::MarketId;

use crate::config::Genesis;
use crate::feeds::tests::rwa_support::{self, from_sources};
use crate::test_support::dev_config;

/// The venues the tests here quote from, which every listing here names from `V122`.
const VENUES: [&str; 5] = ["alpaca", "bitstamp", "kraken", "massive", "tradermade"];

/// Dev genesis market `id`'s listing, naming `VENUES` as its sources.
pub(super) fn listing(id: MarketId) -> MarketSpec {
    venues(rwa_support::listing(id))
}

/// `spec` naming `VENUES` as its sources, each quoting its futures contracts under their codes.
pub(super) fn venues(spec: MarketSpec) -> MarketSpec {
    from_sources(spec, &VENUES)
}

/// The dev genesis's crypto markets and `markets`.
pub(super) fn genesis(markets: Vec<MarketSpec>) -> Genesis {
    let mut genesis = dev_config().genesis;
    genesis.markets.retain(|market| [1, 2].contains(&market.id));
    genesis.close_spread_ceilings.retain(|ceiling| [1, 2].contains(&ceiling.market));
    // Every listed market takes a ceiling, or the genesis registry refuses to install.
    genesis
        .close_spread_ceilings
        .extend(markets.iter().map(|market| CloseSpreadCeiling { market: market.id, max_close_spread_bps: 30 }));
    genesis.markets.extend(markets);
    genesis
}
