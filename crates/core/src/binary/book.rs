//! What the engine keeps for binaries beyond their markets: the volatility level of each underlying, the
//! settlement windows being averaged, and where the ladders stand.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{BinaryParams, BinaryUnderlying, ExpiryKind};
use crate::Fixed;
use crate::lodged::Lodged;
use crate::types::{MarketId, Millis};

const MINUTE_MS: Millis = 60_000;
const HOUR_MS: Millis = 3_600_000;
/// The share of a settlement window the index may be missing for before the bet is void, as its divisor: a sixth,
/// which is 5 of a 30-minute window's minutes.
pub const VOID_MISSING_DIVISOR: i64 = 6;

/// The fewest milliseconds between two sets of a level, which bounds the history the step windows read.
pub const MIN_SET_INTERVAL_MS: Millis = 5_000;

/// An underlying's 30-day volatility level, in bps of one, as the operator last set it, with the sets of the last
/// hour, which the next set's steps are measured against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct VolLevel {
    pub level_bps: i64,
    pub set_at_ms: Millis,
    /// Each set `(time, level)`, oldest first, the newest the level in force: those within the last hour and the one
    /// before them, which was in force when the hour began.
    pub history: Vec<(Millis, i64)>,
}

impl VolLevel {
    /// Whether the level still prices at `now`.
    pub fn fresh(&self, underlying: &BinaryUnderlying, now: Millis) -> bool {
        now - self.set_at_ms <= underlying.staleness_ms
    }

    /// The lowest and highest level in force at any time of the `window_ms` ending at `now`.
    /// Each level is read inside the bounds as they stand, so that bounds moved past a level in force leave it where
    /// the nearest bound is, and the next set measures its step from there.
    fn extremes(&self, now: Millis, window_ms: Millis, bounds: (i64, i64)) -> (i64, i64) {
        let start = now - window_ms;
        let before = self.history.iter().rposition(|(at, _)| *at <= start).unwrap_or(0);
        self.history[before..].iter().fold((i64::MAX, i64::MIN), |(low, high), (_, level)| {
            let level = (*level).clamp(bounds.0, bounds.1);
            (low.min(level), high.max(level))
        })
    }

    /// The levels a set at `now` may take: inside the underlying's bounds and within the minute's and the hour's step
    /// of every level in force over the last minute and the last hour. `None` before the first set.
    pub fn range(&self, underlying: &BinaryUnderlying, now: Millis) -> (i64, i64) {
        let (mut low, mut high) = (underlying.atm_vol_floor_bps, underlying.atm_vol_ceiling_bps);
        for (window, step) in
            [(MINUTE_MS, underlying.max_step_per_minute_bps), (HOUR_MS, underlying.max_step_per_hour_bps)]
        {
            let (least, most) =
                self.extremes(now, window, (underlying.atm_vol_floor_bps, underlying.atm_vol_ceiling_bps));
            low = low.max(most - step);
            high = high.min(least + step);
        }
        (low, high)
    }

    /// The level after setting `new_bps` at `now`.
    /// Error cases:
    /// - a level outside the underlying's bounds
    /// - a set less than `MIN_SET_INTERVAL_MS` after the last
    /// - a level more than `max_step_per_minute_bps` from any level in force over the last minute, or
    ///   `max_step_per_hour_bps` from any over the last hour
    pub fn set(
        held: Option<&VolLevel>,
        underlying: &BinaryUnderlying,
        new_bps: i64,
        now: Millis,
    ) -> Result<VolLevel, String> {
        if !(underlying.atm_vol_floor_bps..=underlying.atm_vol_ceiling_bps).contains(&new_bps) {
            return Err("the volatility level is outside the underlying's bounds".into());
        }
        let Some(held) = held else {
            return Ok(VolLevel { level_bps: new_bps, set_at_ms: now, history: vec![(now, new_bps)] });
        };
        if now - held.set_at_ms < MIN_SET_INTERVAL_MS {
            return Err("the volatility level is set at most once in five seconds".into());
        }
        let (low, high) = held.range(underlying, now);
        if !(low..=high).contains(&new_bps) {
            return Err("the volatility level moves faster than the underlying's steps allow".into());
        }
        let mut history = held.history.clone();
        history.push((now, new_bps));
        // Keep the set in force when the hour began and those since.
        let keep_from = history.iter().rposition(|(at, _)| *at <= now - HOUR_MS).unwrap_or(0);
        history.drain(..keep_from);
        Ok(VolLevel { level_bps: new_bps, set_at_ms: now, history })
    }
}

/// A model binaries are quoted under, frozen at the listing of the series that name it: the underlying's price model
/// and bounds, and the tick, as the parameters held them then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FrozenModel {
    pub price_tick_bps: i64,
    /// The underlying's terms without its expiries, which each series freezes of its own.
    pub underlying: BinaryUnderlying,
}

/// The average of an underlying's index over the settlement window of one expiry, as it builds: each interval
/// between commands is weighted by the index in force through it, or counted missing when the market had none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SettlementWindow {
    /// The sum of the index's mid times the milliseconds it held.
    pub sum: Fixed,
    pub covered_ms: Millis,
    pub missing_ms: Millis,
    /// The time the window has been counted to.
    pub upto_ms: Millis,
    /// The window's length, which every strike expiring with it settles on.
    pub window_ms: Millis,
}

impl SettlementWindow {
    /// A window of `window_ms` that starts counting at `start_ms`.
    pub fn starting(start_ms: Millis, window_ms: Millis) -> Self {
        SettlementWindow { upto_ms: start_ms, window_ms, ..Self::default() }
    }

    /// Counts `[upto_ms, to_ms)`: at `mid` through `valid_until_ms`, the time its quotes stop being fresh enough to
    /// price, and as missing from there, or all of it when there is no `mid`.
    pub fn count(&mut self, to_ms: Millis, index: Option<(Fixed, Millis)>) {
        let ms = to_ms - self.upto_ms;
        if ms <= 0 {
            return;
        }
        let covered = index.map_or(0, |(_, valid_until)| (to_ms.min(valid_until) - self.upto_ms).clamp(0, ms));
        if let Some((mid, _)) = index {
            self.sum += mid.mul_int(covered);
        }
        self.covered_ms += covered;
        self.missing_ms += ms - covered;
        self.upto_ms = to_ms;
    }

    /// Whether the index was missing for more of the window than a bet stands, given the window's length.
    pub fn void(&self, window_ms: Millis) -> bool {
        self.missing_ms > window_ms / VOID_MISSING_DIVISOR || self.covered_ms == 0
    }

    /// The average the bets settle at: the time-weighted mean of the index, rounded down to a `Fixed` unit.
    pub fn average(&self) -> Option<Fixed> {
        (self.covered_ms > 0).then(|| self.sum.div_int(self.covered_ms))
    }
}

/// An underlying's settlement windows, by expiry time and kind.
pub type UnderlyingWindows = BTreeMap<Millis, BTreeMap<ExpiryKind, SettlementWindow>>;

/// The binaries' own state, left out of the encoding while unused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BinaryBook {
    /// The id the engine lists its next binary at; zero until the first.
    #[serde(default, skip_serializing_if = "is_zero_offset")]
    pub next_offset: u32,
    /// Each underlying's volatility level. In protocol version `V123` and later, each level has a leaf of its own
    /// (`merkle::Lodging`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<MarketId, Lodged<VolLevel>>,
    /// The models series are quoted under, by id, kept while a series names one or the parameters hold it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<u32, FrozenModel>,
    /// The id the next model takes.
    #[serde(default, skip_serializing_if = "is_zero_offset")]
    pub next_model: u32,
    /// The windows of the expiries listed, by underlying, expiry time and kind: a daily and a weekly expiring together
    /// settle each on its own. In protocol version `V123` and later, each underlying's windows have a leaf of their own
    /// (`merkle::Lodging`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub windows: BTreeMap<MarketId, Lodged<UnderlyingWindows>>,
    /// The daily step each underlying's weekly was last listed with, which its dailies keep to.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub week_steps: BTreeMap<MarketId, Fixed>,
    /// The latest expiry ladders are listed for, by underlying and kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub listed_until: BTreeMap<MarketId, BTreeMap<ExpiryKind, Millis>>,
    /// The parameters binaries were first launched with, which a raised cap may not pass twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<BinaryParams>,
}

fn is_zero_offset(offset: &u32) -> bool {
    *offset == 0
}

impl BinaryBook {
    /// Whether nothing is held, as before `V107`.
    pub fn is_default(&self) -> bool {
        *self == BinaryBook::default()
    }
}
