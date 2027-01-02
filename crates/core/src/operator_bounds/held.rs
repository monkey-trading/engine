//! Bounds on relisting a market that holds positions: its price rules leave it priced, and it stays on
//! its benchmark.

use crate::engine::Engine;
use crate::market::{LazySpec, MarketSpec};
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

impl Engine {
    /// Checks a relisting leaves priced the markets that hold positions and depend on its price: the
    /// market itself, and the markets that convert at it. Price rules no tighter than those in force
    /// (no more sources, no shorter freshness, no narrower divergence) always do. Tighter ones must
    /// still give the market an index, from the quotes it keeps through the relisting, as trading
    /// reads it, unless every affected market that holds positions is reduce-only, and from `V88`
    /// whether or not it is: a market with no index sets no mark, so its close-outs wait.
    /// Error cases:
    /// - tighter price rules that give no index, in a market that holds positions and accepts new
    ///   risk, or from `V88` holds positions at all, or that such markets convert at
    /// - from `V107`, tighter price rules that give no index, in a market with binaries listed on it
    pub(crate) fn check_priceable(&self, spec: &MarketSpec) -> Result<(), String> {
        let Some(market) = self.markets.get(&spec.id) else { return Ok(()) };
        let (old, new) = (market.spec.price_rules(), &spec.price_rules);
        if !old.looser_than(new) {
            return Ok(());
        }
        // The market as the relisting leaves it: `UpsertMarket` drops the quotes stale under the old
        // limit when a relisting raises it.
        let mut relisted = market.clone();
        relisted.spec = LazySpec::new(spec.clone());
        if self.protocol_version >= ProtocolVersion::V33 && new.max_age_ms > old.max_age_ms {
            relisted.drop_quotes_older_than(self.now, old.max_age_ms);
        }
        let index = relisted.index(self.now).ok();
        for (&affected_id, affected) in self.markets.iter() {
            let own = affected_id == spec.id;
            let converts = affected.spec.quote_currency().fx_market() == Some(spec.id);
            if !own && !converts {
                continue;
            }
            // No index prices nothing; an index too high to convert a currency prices nothing in it.
            let unpriced = match index {
                None => true,
                Some(index) => converts && !affected.spec.quote_currency().converts_at(index.mid),
            };
            // From `V107` bets on a market's binaries hold it as positions do.
            let bets = own && self.lists_binaries(spec.id);
            let held = self.holds_positions(affected_id) || bets;
            let exempt = self.protocol_version < ProtocolVersion::V88 && self.is_reduce_only(affected);
            if !unpriced || !held || exempt {
                continue;
            }
            if bets && self.protocol_version >= ProtocolVersion::V88 {
                return Err(format!("market {} lists binaries and would have no price under its price rules", spec.id));
            }
            if self.protocol_version >= ProtocolVersion::V88 {
                return Err(format!(
                    "market {} has open positions and would have no price under the price rules of market {}",
                    affected_id, spec.id
                ));
            }
            return Err(if own {
                format!(
                    "market {} has open positions, so price rules it cannot price under need it reduce-only first",
                    spec.id
                )
            } else {
                format!(
                    "market {} has open positions and converts at market {}, which the price rules cannot price under, so it needs to be reduce-only first",
                    affected_id, spec.id
                )
            });
        }
        Ok(())
    }

    /// Whether market `id` holds positions: from `V116` as its leaf counts them, so the test reads no account.
    pub(crate) fn holds_positions(&self, id: MarketId) -> bool {
        if self.protocol_version >= ProtocolVersion::V116 {
            return self
                .markets
                .get(&id)
                .is_some_and(|market| market.spec.binary_underlying().is_none() && market.holders > 0);
        }
        let holders = &self.hot_indexes.as_ref().expect("apply builds derived indexes").holders;
        holders.get(&id).is_some_and(|accounts| !accounts.is_empty())
    }

    /// From `V46`, checks a relisting leaves a market that holds positions on its benchmark: a first
    /// rate is bound only by its range, so a new name would reach those positions past the cap. No
    /// limit on the move would do, since fresh names walk any such limit within one second.
    /// Error cases:
    /// - a different benchmark, in a market that holds positions
    pub(crate) fn check_held_benchmark(&self, spec: &MarketSpec) -> Result<(), String> {
        let Some(market) = self.markets.get(&spec.id) else { return Ok(()) };
        let current = &market.spec.financing().benchmark;
        if self.protocol_version < ProtocolVersion::V46 || *current == spec.financing.benchmark {
            return Ok(());
        }
        if self.holds_positions(spec.id) {
            return Err(format!("market {} has open positions, so it stays on benchmark {current}", spec.id));
        }
        Ok(())
    }
}
