//! The caps on the worst-case shortfall of the house's guaranteed stops.
//!
//! A cap check reads one stored value for each market, `MarketState::guaranteed_notional`. That value is the sum, over
//! the market's guaranteed stops, of each position's units times its stop's level, in the market's quote currency.
//! Each position's part is rounded up. A market's worst-case shortfall is computed in three steps:
//!
//! 1. The stored notional is converted to USD at the FX mark of the market's quote currency, rounded up.
//! 2. The result is multiplied by the market's gap budget, `gap_budget_bps`.
//! 3. That product is rounded up again.
//!
//! The engine checks the caps when a fill or a levels request would add guaranteed notional. It rejects the fill or
//! request as `Reject::GuaranteedStopCap` when the shortfall would pass either cap:
//!
//! - the market's cap, the share `cap_bps` of the market's house cap;
//! - the total cap over every market, the share `guaranteed_stop_total_cap_bps` of the house's total cap.
//!
//! A levels request that moves a guaranteed stop further from the price is not checked against the caps, even when the
//! move adds notional. Such a move leaves the house's exposure to a gap where it was.
//!
//! Both caps are computed from the house NAV at the time of the check. In protocol version `V103` and later, a market
//! and its knock-out markets share the market's house cap. Their guaranteed stops therefore share one market cap.

use crate::Fixed;
use crate::engine::{Engine, MarketState};
use crate::event::{GuaranteedStopCapScope, Reject};
use crate::fixed::Rounding;
use crate::types::MarketId;

impl Engine {
    /// The worst-case shortfall in USD, rounded up, of `market`'s guaranteed stops holding `notional` units of
    /// its quote currency at their levels: that notional times the market's gap budget.
    fn guaranteed_worst_case(market: &MarketState, notional: Fixed) -> Fixed {
        let Some(spec) = market.spec.guaranteed_stop() else { return Fixed::ZERO };
        market.usd_at_mark(notional, Rounding::Up).mul_bps_rounded(spec.gap_budget_bps, Rounding::Up)
    }

    /// Checks `market`'s guaranteed stops, with `delta` more notional, keep their worst-case shortfall within
    /// the market's cap, its share of the market's house cap, and every market's within the total cap, its
    /// share of the house's total cap, both at house NAV now.
    /// Error cases:
    /// - a market that names no guaranteed-stop spec
    /// - the market's worst-case shortfall past its cap, or the total past the total cap
    pub(crate) fn check_guaranteed_caps(&self, market: MarketId, delta: Fixed) -> Result<(), Reject> {
        let params = self.params.as_ref().expect("callers check params are set");
        let state = &self.markets[&market];
        let spec = state.spec.guaranteed_stop().ok_or_else(|| Reject::GuaranteedStopUnavailable {
            reason: "the market offers no guaranteed stops".into(),
        })?;
        let nav = self.house_nav();
        let after = Self::guaranteed_worst_case(state, state.guaranteed_notional + delta);
        // From `V103` a market and its knock-out markets, which share its house cap, share its guaranteed-stop cap too.
        let root = self.exposure_root(market);
        let family: Fixed = std::iter::once(root)
            .chain(self.knock_outs_of(root))
            .filter(|id| *id != market)
            .map(|id| Self::guaranteed_worst_case(&self.markets[&id], self.markets[&id].guaranteed_notional))
            .fold(after, |sum, other| sum + other);
        let market_cap = self.market_cap(&self.markets[&root].spec, nav).mul_bps_rounded(spec.cap_bps, Rounding::Down);
        if family > market_cap {
            return Err(Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Market });
        }
        let total = self.markets.iter().fold(Fixed::ZERO, |total, (id, other)| {
            total + if *id == market { after } else { Self::guaranteed_worst_case(other, other.guaranteed_notional) }
        });
        let total_cap =
            self.total_cap(params, nav).mul_bps_rounded(params.guaranteed_stop_total_cap_bps, Rounding::Down);
        if total > total_cap {
            return Err(Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Total });
        }
        Ok(())
    }

    /// The worst-case shortfall in USD of every market's guaranteed stops together, and the total cap it is held
    /// to, at house NAV now: what the house state reads.
    pub fn guaranteed_stop_exposure(&self) -> (Fixed, Fixed) {
        let total = self
            .markets
            .values()
            .fold(Fixed::ZERO, |total, market| total + Self::guaranteed_worst_case(market, market.guaranteed_notional));
        let cap = self.params.as_ref().map_or(Fixed::ZERO, |params| {
            self.total_cap(params, self.house_nav())
                .mul_bps_rounded(params.guaranteed_stop_total_cap_bps, Rounding::Down)
        });
        (total, cap)
    }

    /// Moves `market`'s guaranteed notional from an account's contribution `before` a change to its `after`.
    pub(crate) fn move_guaranteed(&mut self, market: MarketId, before: Fixed, after: Fixed) {
        if before != after {
            self.markets.get_mut(&market).expect("a position's market is listed").guaranteed_notional += after - before;
        }
    }

    /// Whether every market's guaranteed notional is the sum of its accounts' contributions: a check for tests.
    #[doc(hidden)]
    pub fn guaranteed_notional_matches(&self) -> bool {
        self.markets.iter().all(|(id, market)| {
            let sum = self
                .accounts
                .keys()
                .fold(Fixed::ZERO, |sum, account| sum + self.guaranteed_contribution(*account, *id));
            sum == market.guaranteed_notional
        })
    }
}
