//! House NAV, exposure, and the caps set from them.
//!
//! In protocol version `V103` and later, a market and its knock-out markets form one family for the house's exposure.
//! Their clients' positions are netted in the underlying's direction, so a bull's long and a bear's short offset. A
//! fill in a knock-out market counts in its underlying's exposure and against its underlying's cap
//! (`Engine::exposure_root`). The stress level reads the same family's use of the underlying's cap (`stress`).

use std::collections::BTreeMap;

use crate::Fixed;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::market::MarketSpec;
use crate::params::ProtocolParams;
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

impl Engine {
    /// House cash, before clients' unrealised PnL.
    pub fn house_cash(&self) -> Fixed {
        self.house_cash
    }

    /// House cash minus clients' unrealised PnL at current marks, in USD. Each market's PnL in its quote
    /// currency is the mark times the quantity, truncated, less the cost. Only its conversion to USD rounds, up,
    /// so NAV, and every cap set from it, rounds down there; a USD market's PnL is not rounded further.
    pub fn house_nav(&self) -> Fixed {
        let client_upnl: Fixed = self
            .markets
            .values()
            .filter_map(|market| market.clients_upnl_at_mark(market.client_qty, market.client_cost))
            .sum();
        self.house_cash - client_upnl
    }

    /// Sum over markets of the house's absolute net notional, in USD, each rounded up. From `V103` a market and
    /// its knock-out markets count as one, their clients' positions netted in the underlying's direction
    /// (`Engine::exposure_group_qty`).
    pub fn house_gross_exposure(&self) -> Fixed {
        // The first pass sums the clients' quantity in each underlying's knock-out markets, counted in the same way as
        // in `exposure_group_qty`. The second pass adds each sum to its underlying's own quantity. Calling
        // `exposure_group_qty` for every market would scan every market once for each market.
        let mut knocked: BTreeMap<MarketId, Fixed> = BTreeMap::new();
        for (id, market) in self.markets.iter() {
            if let Some(knock_out) = self.knock_out_spec(*id).filter(|knock_out| knock_out.underlying != *id) {
                *knocked.entry(knock_out.underlying).or_default() += market.client_qty;
            }
        }
        self.markets
            .iter()
            .filter(|(id, _)| self.knock_out_spec(**id).is_none())
            // A binary's contracts are a premium the house holds against a payout, which its own caps bound.
            .filter(|(_, market)| market.spec.binary_underlying().is_none())
            .filter_map(|(id, market)| {
                let qty = market.client_qty + knocked.get(id).copied().unwrap_or(Fixed::ZERO);
                market.mark.map(|mark| market.usd_at_mark(qty.abs().mul(mark), Rounding::Up))
            })
            .sum()
    }

    /// The market whose house exposure and cap `market`'s fills count in: its underlying for a knock-out market,
    /// itself for any other.
    pub(crate) fn exposure_root(&self, market: MarketId) -> MarketId {
        self.knock_out_spec(market).map_or(market, |knock_out| knock_out.underlying)
    }

    /// The clients' net quantity in `root` and, from `V103`, its knock-out markets, which hold their positions in the
    /// underlying's direction, so a bull's long and a bear's short offset.
    pub(crate) fn exposure_group_qty(&self, root: MarketId) -> Fixed {
        let Some(own) = self.markets.get(&root) else { return Fixed::ZERO };
        if self.protocol_version < ProtocolVersion::V103 {
            return own.client_qty;
        }
        self.markets
            .iter()
            .filter(|(id, market)| **id != root && market.spec.knock_out().is_some_and(|k| k.underlying == root))
            .fold(own.client_qty, |qty, (_, market)| qty + market.client_qty)
    }

    /// The cap on the house's absolute net notional in `spec`'s market at house NAV `nav`: its share
    /// of NAV, or from `V6` the larger of that and the market's floor.
    pub(crate) fn market_cap(&self, spec: &MarketSpec, nav: Fixed) -> Fixed {
        self.floored(nav.mul_bps(spec.house_cap_bps), spec.house_cap_floor)
    }

    /// The cap on the house's gross exposure across markets at house NAV `nav`: its share of NAV,
    /// or from `V6` the larger of that and the total floor.
    pub(crate) fn total_cap(&self, params: &ProtocolParams, nav: Fixed) -> Fixed {
        self.floored(nav.mul_bps(params.house_total_cap_bps), params.house_total_cap_floor)
    }

    /// `share`, or from `V6` the larger of `share` and `floor`.
    fn floored(&self, share: Fixed, floor: Fixed) -> Fixed {
        if self.protocol_version >= ProtocolVersion::V6 { share.max(floor) } else { share }
    }
}
