//! This module holds the remaining-state leaf's views of the state that contains parts with leaves of their own
//! (`merkle::lodged`).
//!
//! Each view encodes its state in the same way as the engine does, but leaves out each part that has a leaf of its own.
//! A map whose values are such parts encodes each moved part's key with the value `null`, so the leaf still lists every
//! key. With no part moved, each view encodes exactly as the engine does. The roots of protocol versions up to `V122`
//! therefore stay the same.

use std::collections::BTreeMap;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use crate::Fixed;
use crate::close_spread::PendingCeiling;
use crate::corporate::{CorporateBounds, is_launch};
use crate::engine::Engine;
use crate::holding_fee::CurvePoint;
use crate::lodged::Lodged;
use crate::market::{MarketSpec, is_zero_bps};
use crate::merkle::Lodging;
use crate::options::OptionConfig;
use crate::params::{ProtocolParams, Rollover, StressLevel, ToxicityParams, is_default_max_resting_orders};
use crate::portfolio::PortfolioGrid;
use crate::pre_open::PreOpenWindows;
use crate::types::{MarketId, Millis};
use crate::volume_tier::VolumeTier;

/// A view of a map whose values are parts with leaves of their own. Each moved part encodes as `null`. Every other entry
/// encodes in the same way as in the map itself.
pub(in crate::merkle::state) struct Keyed<'a, K, V> {
    engine: &'a Engine,
    map: &'a BTreeMap<K, Lodged<V>>,
    part: fn(&K) -> Lodging,
}

/// A view of the parameters without the parts that have leaves of their own.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(in crate::merkle::state) struct ParamsRest<'a> {
    profit_fee_bps: i64,
    closeout_level_bps: i64,
    house_total_cap_bps: i64,
    stress_levels: &'a [StressLevel],
    stress_move_window_ms: i64,
    stress_cooldown_ms: i64,
    toxicity: &'a ToxicityParams,
    rollover: &'a Rollover,
    #[serde(skip_serializing_if = "Fixed::is_zero")]
    house_total_cap_floor: Fixed,
    #[serde(skip_serializing_if = "is_default_max_resting_orders")]
    max_resting_orders: usize,
    #[serde(skip_serializing_if = "<[CurvePoint]>::is_empty")]
    profit_fee_curve: &'a [CurvePoint],
    #[serde(skip_serializing_if = "<[VolumeTier]>::is_empty")]
    volume_tiers: &'a [VolumeTier],
    #[serde(skip_serializing_if = "launch_bounds")]
    corporate_bounds: &'a CorporateBounds,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    portfolio_grid: Option<&'a Lodged<PortfolioGrid>>,
    #[serde(skip_serializing_if = "is_zero_bps")]
    guaranteed_stop_total_cap_bps: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: &'a Option<OptionConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    binaries: Option<&'a Lodged<Option<crate::binary::BinaryParams>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pre_open: &'a Option<PreOpenWindows>,
}

/// A view of the close-spread ceiling adoption that waits out its notice. The view leaves out the listing once the
/// listing has a leaf of its own.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(in crate::merkle::state) struct CeilingRest<'a> {
    market: MarketId,
    max_close_spread_bps: i64,
    effective_at: Millis,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    listing: Option<&'a Lodged<Option<MarketSpec>>>,
}

impl<K: Serialize, V: Serialize> Serialize for Keyed<'_, K, V> {
    /// Encodes the map with each part that has a leaf of its own as `null`.
    /// Error cases:
    /// - the serializer returns an error for the map or an entry
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.map.len()))?;
        for (key, value) in self.map {
            if self.engine.is_lodged(&(self.part)(key)) {
                map.serialize_entry(key, &())?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

#[cfg(feature = "bounds")]
impl<K, V> schemars::JsonSchema for Keyed<'_, K, V> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "LodgedKeys".into()
    }

    /// Returns the shape once every part has moved, which is each key with the value `null`.
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "object", "additionalProperties": { "type": "null" } })
    }
}

impl<K, V> Keyed<'_, K, V> {
    /// Returns whether the map holds no entry. The remaining-state leaf leaves an empty map out.
    pub(in crate::merkle::state) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Returns whether `bounds` are the launch values, which the parameters' encoding leaves out.
fn launch_bounds(bounds: &&CorporateBounds) -> bool {
    is_launch(bounds)
}

impl Engine {
    /// Returns the view of `map` that the remaining-state leaf holds. The function `part` gives each entry's part.
    pub(in crate::merkle::state) fn keyed<'a, K, V>(
        &'a self,
        map: &'a BTreeMap<K, Lodged<V>>,
        part: fn(&K) -> Lodging,
    ) -> Keyed<'a, K, V> {
        Keyed { engine: self, map, part }
    }

    /// Returns `lodged` when `part` has no leaf of its own and `empty` returns false for it. Returns `None` when `part`
    /// has a leaf of its own, and also when `empty` returns true. A part with a leaf of its own is not read.
    pub(in crate::merkle::state) fn unlodged<'a, T>(
        &self,
        lodged: &'a Lodged<T>,
        part: Lodging,
        empty: impl FnOnce(&T) -> bool,
    ) -> Option<&'a Lodged<T>> {
        (!self.is_lodged(&part) && !empty(lodged)).then_some(lodged)
    }

    /// Returns the view of the parameters that the remaining-state leaf holds, or `None` before parameters are set.
    pub(in crate::merkle::state) fn params_rest(&self) -> Option<ParamsRest<'_>> {
        let ProtocolParams {
            profit_fee_bps,
            closeout_level_bps,
            house_total_cap_bps,
            stress_levels,
            stress_move_window_ms,
            stress_cooldown_ms,
            toxicity,
            rollover,
            house_total_cap_floor,
            max_resting_orders,
            profit_fee_curve,
            volume_tiers,
            corporate_bounds,
            portfolio_grid,
            guaranteed_stop_total_cap_bps,
            options,
            binaries,
            pre_open,
        } = self.params.as_ref()?;
        Some(ParamsRest {
            profit_fee_bps: *profit_fee_bps,
            closeout_level_bps: *closeout_level_bps,
            house_total_cap_bps: *house_total_cap_bps,
            stress_levels,
            stress_move_window_ms: *stress_move_window_ms,
            stress_cooldown_ms: *stress_cooldown_ms,
            toxicity,
            rollover,
            house_total_cap_floor: *house_total_cap_floor,
            max_resting_orders: *max_resting_orders,
            profit_fee_curve,
            volume_tiers,
            corporate_bounds,
            portfolio_grid: self.unlodged(portfolio_grid, Lodging::ParamsGrid, PortfolioGrid::is_empty),
            guaranteed_stop_total_cap_bps: *guaranteed_stop_total_cap_bps,
            options,
            binaries: self.unlodged(binaries, Lodging::ParamsBinaries, Option::is_none),
            pre_open,
        })
    }

    /// Returns the view of the waiting close-spread ceiling adoption that the remaining-state leaf holds, or `None`
    /// while no adoption waits.
    pub(in crate::merkle::state) fn ceiling_rest(&self) -> Option<CeilingRest<'_>> {
        let PendingCeiling { market, max_close_spread_bps, effective_at, listing } = self.pending_ceiling.as_ref()?;
        Some(CeilingRest {
            market: *market,
            max_close_spread_bps: *max_close_spread_bps,
            effective_at: *effective_at,
            listing: self.unlodged(listing, Lodging::CeilingListing, Option::is_none),
        })
    }
}
