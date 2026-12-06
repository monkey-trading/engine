//! The bounds the binary parameters keep.

use super::{BPS, BinaryExpiry, BinaryParams, BinaryUnderlying, DistanceTable, ExpiryKind, MAX_UNDERLYINGS, TailFloor};
use crate::Fixed;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;
/// The most a level, a ratio or a factor may be: 500 vol points, or five times.
const MAX_LEVEL_BPS: i64 = 50_000;

fn ascending<T: Ord + Copy>(values: impl Iterator<Item = T>) -> bool {
    let values: Vec<T> = values.collect();
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn check_table(table: &DistanceTable, what: &str) -> Result<(), String> {
    if table.is_empty() || !ascending(table.iter().map(|row| row.0)) || table.iter().any(|row| row.0 <= 0) {
        return Err(format!("{what} needs rows of ascending positive distances"));
    }
    if table.iter().any(|row| !(0..=BPS).contains(&row.1)) {
        return Err(format!("{what} holds prices in 0..=10000 bps"));
    }
    Ok(())
}

impl TailFloor {
    /// Checks both tables.
    /// Error cases:
    /// - a life that is not positive, or a table that is empty, unordered or outside 0..=10000 bps
    pub fn validate(&self) -> Result<(), String> {
        if self.life_ms <= 0 {
            return Err("a tail floor's life must be positive".into());
        }
        check_table(&self.up_bps, "tail floor up_bps")?;
        check_table(&self.down_bps, "tail floor down_bps")
    }
}

impl BinaryExpiry {
    /// Checks the terms of one expiry kind.
    /// Error cases:
    /// - a window or cut-off that is not positive, a window above the cut-off, or a cut-off of two weeks or more
    /// - a spread outside 1..=10000 bps or a base spread above the largest
    /// - a rung spacing or ladder length that is not positive, or a ladder over 100 deviations
    /// - a daily with no strike steps or a weekly that is not a whole multiple of the daily step
    /// - a payout cap outside 1..=1000000 tenths of a bp, or a USDC ceiling that is not positive
    /// - an offset outside 0..=10000 bps, or one on a daily
    pub fn validate(&self) -> Result<(), String> {
        if self.settlement_window_ms <= 0 || self.cutoff_ms < self.settlement_window_ms {
            return Err("an expiry's window must be positive and within its cut-off".into());
        }
        if self.cutoff_ms >= 14 * DAY_MS {
            return Err("an expiry's cut-off must be under two weeks".into());
        }
        if !(1..=BPS).contains(&self.base_spread_bps) || !(self.base_spread_bps..=BPS).contains(&self.max_spread_bps) {
            return Err("an expiry's spreads must be in 1..=10000 bps, the base no wider than the largest".into());
        }
        if self.rung_spacing_sd_bps <= 0 || !(1..=1_000_000).contains(&self.ladder_half_length_sd_bps) {
            return Err("an expiry's rung spacing and ladder length must be positive".into());
        }
        match self.kind {
            ExpiryKind::Daily => {
                if self.strike_steps_tenths.is_empty()
                    || !ascending(self.strike_steps_tenths.iter().copied())
                    || self.strike_steps_tenths[0] <= 0
                    || self.strike_step_whole_multiple_of_daily
                {
                    return Err("a daily names ascending positive strike steps and no multiple of a daily".into());
                }
                if self.strike_offset_of_daily_rung_bps != 0 {
                    return Err("a daily's grid is not offset".into());
                }
            }
            ExpiryKind::Weekly => {
                if !self.strike_step_whole_multiple_of_daily || !self.strike_steps_tenths.is_empty() {
                    return Err("a weekly's step is a whole multiple of the daily step".into());
                }
                if !(0..BPS).contains(&self.strike_offset_of_daily_rung_bps) {
                    return Err("a weekly's offset is in 0..10000 bps of a daily rung".into());
                }
            }
        }
        if !(1..=1_000_000).contains(&self.max_strike_payout_tenth_bps)
            || !(1..=1_000_000).contains(&self.max_expiry_payout_tenth_bps)
        {
            return Err("an expiry's payout caps are 1..=1000000 tenths of a bp of NAV".into());
        }
        if !self.max_strike_payout_usdc.is_positive() || self.max_strike_payout_usdc > Fixed::MAX_INPUT {
            return Err("an expiry's USDC ceiling must be positive".into());
        }
        Ok(())
    }
}

impl BinaryUnderlying {
    /// Checks one underlying's model and expiries.
    /// Error cases:
    /// - a lag move outside 1..=1000 tenths of a bp, or level bounds that are not 0 < floor < ceiling <= 50000
    /// - steps that are not positive and within the bounds' span, or a staleness outside one minute to a day
    /// - a ratio table that is empty, unordered by life, or holds a ratio outside 1..=50000
    /// - hour factors that are not 24 values in 1..=50000
    /// - tail floors unordered by life, or holding a table `TailFloor::validate` refuses, or no tail floor
    /// - no expiry, one named twice, or one `BinaryExpiry::validate` refuses
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=1000).contains(&self.lag_move_tenth_bps) {
            return Err("lag_move_tenth_bps must be in 1..=1000".into());
        }
        if self.atm_vol_floor_bps <= 0
            || self.atm_vol_floor_bps >= self.atm_vol_ceiling_bps
            || self.atm_vol_ceiling_bps > MAX_LEVEL_BPS
        {
            return Err("the volatility level bounds need 0 < floor < ceiling <= 50000 bps".into());
        }
        let span = self.atm_vol_ceiling_bps - self.atm_vol_floor_bps;
        if !(1..=span).contains(&self.max_step_per_minute_bps) || !(1..=span).contains(&self.max_step_per_hour_bps) {
            return Err("the level's steps must be positive and within the bounds' span".into());
        }
        if !(MINUTE_MS..=DAY_MS).contains(&self.staleness_ms) {
            return Err("staleness_ms must be in one minute to a day".into());
        }
        if self.vol_ratio_by_life_bps.is_empty()
            || !ascending(self.vol_ratio_by_life_bps.iter().map(|row| row.0))
            || self.vol_ratio_by_life_bps.iter().any(|row| row.0 <= 0 || !(1..=MAX_LEVEL_BPS).contains(&row.1))
        {
            return Err("vol_ratio_by_life_bps needs ascending positive lives and ratios in 1..=50000".into());
        }
        if self.hour_factor_bps.len() != 24 || self.hour_factor_bps.iter().any(|f| !(1..=MAX_LEVEL_BPS).contains(f)) {
            return Err("hour_factor_bps needs 24 factors in 1..=50000".into());
        }
        if self.tail_floors.is_empty() || !ascending(self.tail_floors.iter().map(|floor| floor.life_ms)) {
            return Err("tail_floors need at least one entry, ascending by life".into());
        }
        self.tail_floors.iter().try_for_each(TailFloor::validate)?;
        if self.expiries.is_empty() || !ascending(self.expiries.iter().map(|e| e.kind)) {
            return Err("an underlying names each expiry kind once, daily first".into());
        }
        if self.expiries.iter().any(|e| e.kind == ExpiryKind::Weekly) && self.expiry(ExpiryKind::Daily).is_none() {
            return Err("a weekly needs a daily, whose step it is a multiple of".into());
        }
        self.expiries.iter().try_for_each(BinaryExpiry::validate)
    }
}

impl BinaryParams {
    /// Checks the tick and every underlying.
    /// Error cases:
    /// - a tick outside 1..=100 bps, no underlying, more than [`MAX_UNDERLYINGS`], or one named twice
    /// - any error case of `BinaryUnderlying::validate`
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.price_tick_bps) {
            return Err("binaries.price_tick_bps must be in 1..=100".into());
        }
        if self.underlyings.is_empty() || self.underlyings.len() > MAX_UNDERLYINGS {
            return Err(format!("binaries name 1..={MAX_UNDERLYINGS} underlyings"));
        }
        if !ascending(self.underlyings.iter().map(|u| u.market)) {
            return Err("binaries name each underlying once, ascending by market".into());
        }
        self.underlyings.iter().try_for_each(BinaryUnderlying::validate)
    }
}
