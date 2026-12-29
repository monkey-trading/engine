//! The sources the dev config's genesis names, which a test's quotes come from.

use engine_core::command::Command;
use engine_core::market::MarketSpec;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;

use crate::config::Genesis;
use crate::sequencer::genesis::listed_under;
use crate::sequencer::genesis_commands;

/// Two sources the dev config's genesis listing of `market` names, which a test's quotes for it come from, as the
/// engine refuses a quote from a source a listing does not name: Coinbase and Kraken for the crypto markets, Massive
/// and Alpaca for AAPL, and Massive and TraderMade for the others.
pub fn sources_of(market: MarketId) -> [&'static str; 2] {
    match market {
        1 | 2 => ["coinbase", "kraken"],
        40 => ["massive", "alpaca"],
        _ => ["massive", "tradermade"],
    }
}

/// `spec` as a test lists it under `version`: naming no sources before `V122`, when a listing could name none.
pub fn listed_at(spec: MarketSpec, version: ProtocolVersion) -> MarketSpec {
    if version < ProtocolVersion::V122 { MarketSpec { sources: Vec::new(), ..spec } } else { spec }
}

/// `genesis_commands` as a log at `version` sequences `genesis`, each listing as `listed_at` gives it.
pub fn genesis_commands_at(genesis: &Genesis, version: ProtocolVersion) -> Vec<Command> {
    listed_under(version, genesis_commands(genesis))
}
