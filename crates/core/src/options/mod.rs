//! Option series, from `V104`: a listed market whose mark is derived, not quoted. A series names its
//! underlying market, a call or a put, a strike and an expiry; its mark is the price of a European
//! option on the underlying's index, from the volatility surface the operator has set for its expiry
//! and the sequenced time, recomputed whenever the underlying is marked. The model is Black-Scholes
//! with a zero rate on the underlying's index as the forward (`pricing`), in the maths `Fixed` gives
//! (`fixed::maths`), so every node derives the same mark from the log alone.
//!
//! A series is not tradable yet: its market is never open, so it takes no order and holds no
//! position. A series also accepts no venue quote (`Engine::store_quotes`) and no corporate action
//! (`Engine::schedule_corporate_action`). A series is never a knock-out market and offers no
//! guaranteed stops (`MarketSpec::validate`). A series is never the underlying of a knock-out market
//! (`Engine::check_knock_out_listing`). The underlying of a series is never a knock-out market or
//! another series (`Engine::check_option_listing`). Its mark is what the vault's exit will value a
//! position at, and what later versions trade against. Trading, settlement at expiry and the bound on
//! expired series follow.

mod bounds;
mod marks;
mod pricing;
mod surface;

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::lodged::Lodged;
use crate::types::{MarketId, Millis};

pub(crate) use bounds::spend_options_notice;
pub use pricing::{MS_PER_YEAR, price};
pub use surface::vol_at;

/// The furthest ahead an option's expiry may lie when it is listed: two years.
pub const MAX_HORIZON_MS: Millis = 2 * 365 * 86_400_000;
/// The largest volatility a configuration may allow: 500% a year. With the horizon it keeps the
/// total variance under the pricing's domain.
pub const MAX_VOL: Fixed = Fixed::from_int(5);
/// The most option series a configuration may allow to be listed ever.
pub const MAX_SERIES_LIMIT: u32 = 10_000;

/// Whether a series pays when the underlying ends above or below its strike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    Call,
    Put,
}

/// What makes a market an option series. Quantities are in units of the underlying, as a CFD's are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OptionSpec {
    /// The market whose index the option is on: a listed USD market that is neither an option series nor a knock-out market.
    pub underlying: MarketId,
    pub kind: OptionKind,
    /// The price (USD) the option pays above or below at expiry.
    pub strike: Fixed,
    pub expiry: DateTime<Utc>,
}

impl OptionSpec {
    /// The expiry in sequenced milliseconds.
    pub fn expiry_ms(&self) -> Millis {
        self.expiry.timestamp_millis()
    }

    /// Checks the series by itself.
    /// Error cases:
    /// - a strike that is not positive or is above [`Fixed::MAX_INPUT`]
    /// - an expiry that is not a whole millisecond, which surfaces and marks would round
    pub fn validate(&self) -> Result<(), String> {
        if !self.strike.is_positive() || !self.strike.is_valid_input() {
            return Err("option strike must be positive and within the valid input range".into());
        }
        check_whole_millisecond(self.expiry)?;
        Ok(())
    }
}

/// The bounds every option's volatility surface stays inside, named by the parameters (`ProtocolParams`), which move them after launch only by a seven-day notice or a vote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OptionConfig {
    /// The least and most any option is priced at, a year's volatility: a smile is clamped into them.
    pub min_vol: Fixed,
    pub max_vol: Fixed,
    /// The most a surface's skew may be, either sign, in volatility per unit of log-moneyness.
    pub max_skew: Fixed,
    /// The most a surface's curvature may be, from zero, in volatility per squared log-moneyness.
    pub max_curvature: Fixed,
    /// The most a surface's level may move over one `surface_ttl_ms`, from the one it replaces: a replacement
    /// `t` after it moves the level by at most `max_level_step * min(t, surface_ttl_ms) / surface_ttl_ms`, so
    /// no run of replacements outruns it. Skew moves across its whole range (twice `max_skew`) and curvature
    /// across its own in the same time.
    pub max_level_step: Fixed,
    /// How long a surface prices, from the time it is set; after it a series keeps its last mark.
    pub surface_ttl_ms: Millis,
    /// The most option series that may ever be listed: markets are never removed.
    pub max_series: u32,
}

impl OptionConfig {
    /// Checks the bounds are ordered and inside the pricing's domain.
    /// Error cases:
    /// - `min_vol` not positive, not below `max_vol`, or `max_vol` above [`MAX_VOL`]
    /// - `max_skew` or `max_curvature` negative or above 100
    /// - `max_level_step` not positive or above `max_vol - min_vol`
    /// - `surface_ttl_ms` outside one minute to seven days
    /// - `max_series` zero or above [`MAX_SERIES_LIMIT`]
    pub fn validate(&self) -> Result<(), String> {
        if !self.min_vol.is_positive() || self.min_vol >= self.max_vol || self.max_vol > MAX_VOL {
            return Err(format!("options need 0 < min_vol < max_vol <= {MAX_VOL}"));
        }
        let limit = Fixed::from_int(100);
        if self.max_skew.is_negative() || self.max_skew > limit {
            return Err("options.max_skew must be in 0..=100".into());
        }
        if self.max_curvature.is_negative() || self.max_curvature > limit {
            return Err("options.max_curvature must be in 0..=100".into());
        }
        if !self.max_level_step.is_positive() || self.max_level_step > self.max_vol - self.min_vol {
            return Err("options.max_level_step must be positive and within max_vol - min_vol".into());
        }
        if !(60_000..=7 * 86_400_000).contains(&self.surface_ttl_ms) {
            return Err("options.surface_ttl_ms must be in one minute to seven days".into());
        }
        if !(1..=MAX_SERIES_LIMIT).contains(&self.max_series) {
            return Err(format!("options.max_series must be in 1..={MAX_SERIES_LIMIT}"));
        }
        Ok(())
    }
}

/// An expiry's smile: `vol(k) = level + skew * k + curvature * k^2` for `k = ln(strike / spot)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OptionSurface {
    pub level: Fixed,
    pub skew: Fixed,
    pub curvature: Fixed,
    /// The sequenced time it was set.
    pub set_at_ms: Millis,
}

/// Checks `expiry` is a whole millisecond, which surfaces and marks key on and would otherwise round.
/// Error cases:
/// - a fraction of a millisecond
pub(crate) fn check_whole_millisecond(expiry: DateTime<Utc>) -> Result<(), String> {
    if !expiry.timestamp_subsec_nanos().is_multiple_of(1_000_000) {
        return Err("option expiry must be a whole millisecond".into());
    }
    Ok(())
}

/// An operator's setting of the surface of `underlying`'s options expiring at `expiry`: the smile is
/// `level + skew * k + curvature * k^2` for the log-moneyness `k`, volatility as a year's fraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SurfaceChange {
    pub underlying: MarketId,
    pub expiry: DateTime<Utc>,
    pub level: Fixed,
    pub skew: Fixed,
    pub curvature: Fixed,
}

/// The surfaces in force, by underlying and expiry. In protocol version `V123` and later, each underlying's surfaces
/// have a leaf of their own (`merkle::Lodging`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct Surfaces(BTreeMap<MarketId, Lodged<BTreeMap<Millis, OptionSurface>>>);

impl Surfaces {
    /// Whether none is set, as before `V104`; left out of the state's encoding then.
    pub fn is_default(&self) -> bool {
        self.0.is_empty()
    }

    /// The surface for `underlying`'s `expiry_ms`.
    pub fn get(&self, underlying: MarketId, expiry_ms: Millis) -> Option<&OptionSurface> {
        self.0.get(&underlying)?.get(&expiry_ms)
    }

    pub(crate) fn set(&mut self, underlying: MarketId, expiry_ms: Millis, surface: OptionSurface) {
        self.0.entry(underlying).or_default().insert(expiry_ms, surface);
    }

    /// Returns each underlying's surfaces. Each underlying's surfaces have a leaf of their own.
    pub(crate) fn lodged(&self) -> &BTreeMap<MarketId, Lodged<BTreeMap<Millis, OptionSurface>>> {
        &self.0
    }

    /// Returns each underlying's surfaces for change, so that a micro-step's witness can leave some out or note their
    /// reads.
    pub(crate) fn lodged_mut(&mut self) -> &mut BTreeMap<MarketId, Lodged<BTreeMap<Millis, OptionSurface>>> {
        &mut self.0
    }

    /// Drops `underlying`'s surfaces whose expiry is at or before `now`, which nothing reads again.
    pub(crate) fn prune(&mut self, underlying: MarketId, now: Millis) {
        if let Some(expiries) = self.0.get_mut(&underlying) {
            expiries.retain(|expiry, _| *expiry > now);
            if expiries.is_empty() {
                self.0.remove(&underlying);
            }
        }
    }
}

#[cfg(test)]
mod tests;
