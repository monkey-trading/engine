//! A listing's checks of its own consistency and ranges.

use crate::Fixed;
use crate::futures::validate_contracts;
use crate::market::{MAX_HOUSE_CAP_BPS, MAX_RATE_BPS, MarketSpec, validate_tiers};
use crate::session::Schedule;
use crate::spread_tier::validate_spread_tiers;
use crate::toxicity::MARKOUT_FLOOR_BPS;

impl MarketSpec {
    /// Checks the listing is internally consistent and every rate is in range.
    /// Error cases:
    /// - an empty symbol, or a schedule that can never open
    /// - a tier table that is empty, out of order, or not unbounded at the end
    /// - a margin rate outside 1..=10000 bps, or a spread rate outside 0..=10000 bps, or outside
    ///   0..=100000 tenths of a bp for a band written in tenths
    /// - `min_sources` of zero, a non-positive `max_age_ms`, or a divergence outside 0..=10000 bps
    /// - a slippage bound outside 0..=10000 bps, or a house cap outside 1..=100000 bps
    /// - a financing markup outside ±10000 bps, or a day basis other than 360 or 365
    /// - a minimum order notional or a house cap floor below zero or above `Fixed::MAX_INPUT`
    /// - futures contracts that are unnamed, named twice, or out of roll order
    /// - a markout floor outside `toxicity::MARKOUT_FLOOR_BPS`
    /// - a weekend margin outside 0..=10000 bps, or other than zero on a market that is always open
    /// - a minimum level distance outside 1..=10000 bps
    /// - a guaranteed-stop spec `GuaranteedStopSpec::validate` refuses
    /// - an option part `OptionSpec::validate` refuses, or a binary part `BinarySpec::validate` refuses
    /// - an option series or binary that is also a knock-out market, or names a guaranteed-stop spec, or a market
    ///   that is both an option series and a binary
    /// - sources `MarketSpec::validate_sources` refuses
    pub fn validate(&self) -> Result<(), String> {
        if self.symbol.is_empty() {
            return Err("symbol is empty".into());
        }
        self.schedule.validate()?;
        validate_tiers("margin_tiers", &self.margin_tiers, 1)?;
        validate_spread_tiers("spread_tiers", &self.spread_tiers)?;
        let rules = &self.price_rules;
        if rules.min_sources == 0 || rules.max_age_ms <= 0 {
            return Err("price_rules needs min_sources >= 1 and max_age_ms > 0".into());
        }
        if !(0..=MAX_RATE_BPS).contains(&rules.max_divergence_bps)
            || !(0..=MAX_RATE_BPS).contains(&self.max_slippage_bps)
        {
            return Err("max_divergence_bps and max_slippage_bps must be in 0..=10000".into());
        }
        if !(1..=MAX_HOUSE_CAP_BPS).contains(&self.house_cap_bps) {
            return Err("house_cap_bps must be in 1..=100000".into());
        }
        if !(-MAX_RATE_BPS..=MAX_RATE_BPS).contains(&self.financing.markup_bps) {
            return Err("financing.markup_bps must be within ±10000".into());
        }
        if !matches!(self.financing.day_basis, 360 | 365) {
            return Err("financing.day_basis must be 360 or 365".into());
        }
        if self.min_order_notional.is_negative() || self.min_order_notional > Fixed::MAX_INPUT {
            return Err("min_order_notional out of range".into());
        }
        if self.house_cap_floor.is_negative() || self.house_cap_floor > Fixed::MAX_INPUT {
            return Err("house_cap_floor out of range".into());
        }
        if self.markout_floor_bps.is_some_and(|floor| !MARKOUT_FLOOR_BPS.contains(&floor)) {
            return Err(format!("markout_floor_bps must be in {MARKOUT_FLOOR_BPS:?}"));
        }
        if !(0..=MAX_RATE_BPS).contains(&self.weekend_margin_bps) {
            return Err("weekend_margin_bps must be in 0..=10000".into());
        }
        if let Some(option) = &self.option {
            option.validate()?;
        }
        if let Some(binary) = &self.binary {
            binary.validate()?;
        }
        if self.option.is_some() && (self.knock_out.is_some() || self.guaranteed_stop.is_some()) {
            return Err("an option series is neither a knock-out market nor one that offers guaranteed stops".into());
        }
        if self.binary.is_some() && (self.knock_out.is_some() || self.guaranteed_stop.is_some()) {
            return Err("a binary is neither a knock-out market nor one that offers guaranteed stops".into());
        }
        if self.option.is_some() && self.binary.is_some() {
            return Err("a market is not both an option series and a binary".into());
        }
        if self.weekend_margin_bps != 0 && self.schedule == Schedule::AlwaysOpen {
            return Err("weekend_margin_bps needs a weekly schedule".into());
        }
        if self.min_level_distance_bps.is_some_and(|bps| !(1..=MAX_RATE_BPS).contains(&bps)) {
            return Err("min_level_distance_bps must be in 1..=10000".into());
        }
        if let Some(spec) = &self.guaranteed_stop {
            spec.validate()?;
        }
        validate_contracts(&self.contracts)?;
        self.validate_sources()
    }
}
