//! A market's launch bands as the bounds on its later listings: a knock-out market's follow its underlying's.

use super::LaunchBands;
use crate::close_spread::launch_close_charge_tenth_bps;
use crate::engine::Engine;
use crate::market::MarketSpec;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// `spec` as its market's launch bands, with its launch close charge under the parameters in
    /// force, none before parameters are set, from `V76` its price rules, and from `V79` its minimum level
    /// distance.
    pub(crate) fn launch_of(&self, spec: &MarketSpec) -> LaunchBands {
        if let Some(launch) = spec.knock_out.and_then(|k| self.operator_bounds.launch_bands.get(&k.underlying)) {
            return LaunchBands { margin_tiers: spec.margin_tiers.clone(), ..launch.clone() };
        }
        LaunchBands {
            price_rules: (self.protocol_version >= ProtocolVersion::V76).then_some(spec.price_rules),
            spread_tiers: spec.spread_tiers.clone(),
            margin_tiers: spec.margin_tiers.clone(),
            close_charge_tenth_bps: self
                .params
                .as_ref()
                .map_or(0, |params| launch_close_charge_tenth_bps(params, spec)),
            min_level_distance_bps: spec
                .min_level_distance_bps
                .filter(|_| self.protocol_version >= ProtocolVersion::V79),
            guaranteed_stop: spec.guaranteed_stop.filter(|_| self.protocol_version >= ProtocolVersion::V97),
        }
    }
}
