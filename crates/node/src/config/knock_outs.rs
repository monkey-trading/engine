//! Knock-out markets in a config: listed from their underlyings (`Genesis::derive_knock_outs`) and held to them.
//! The engine prices a knock-out market from its underlying's quotes in the very command that stores them
//! (`Engine::store_family_quotes`), so no venue symbol or mock walk names one.

use anyhow::bail;

use crate::config::NodeConfig;

impl NodeConfig {
    /// Lists the genesis knock-out markets `genesis.knock_outs` names and checks every knock-out market, derived or
    /// written, against its underlying (`Genesis::check_knock_outs`), and that no feed quotes one itself.
    /// Error cases:
    /// - as `Genesis::derive_knock_outs` and `Genesis::check_knock_outs`
    /// - a venue symbol or a mock walk that names a knock-out market
    pub(super) fn resolve_knock_outs(&mut self) -> anyhow::Result<()> {
        self.genesis.derive_knock_outs()?;
        self.genesis.check_knock_outs()?;
        let knock_outs: Vec<_> = self.genesis.markets.iter().filter(|m| m.knock_out.is_some()).collect();
        let venue_symbols = self.feeds.venues.iter().flat_map(|venues| &venues.connections).flat_map(|c| &c.symbols);
        let named = venue_symbols.map(|s| s.market).chain(self.feeds.mock_mids.iter().map(|m| m.market));
        for market in named {
            if let Some(spec) = knock_outs.iter().find(|spec| spec.id == market) {
                bail!(
                    "a feed names knock-out market {market} ({}), which takes its underlying's quotes from the engine",
                    spec.symbol
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
