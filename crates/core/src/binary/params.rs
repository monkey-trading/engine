//! The parameters binary options read: per underlying, the volatility level's bounds, the price model and the terms
//! of each expiry kind. They are the genesis values the calibration study proposes
//! (`research/options-calibration/results/binary_proposal.toml`), and they move as other risk parameters do.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::types::{MarketId, Millis};

/// Basis points in one: a price is quoted in bps of the 1 USDC a contract pays.
pub const BPS: i64 = 10_000;
/// The most underlyings, and the most expiry kinds each, the parameters may name.
pub const MAX_UNDERLYINGS: usize = 16;

/// Which expiry a series has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExpiryKind {
    /// Every day at 08:00 UTC.
    Daily,
    /// Every Friday at 08:00 UTC.
    Weekly,
}

/// A table of `(distance in standard deviations, bps)` rows, distances in bps of one deviation, ascending.
pub type DistanceTable = Vec<(i64, i64)>;

/// The least a yes price is worth above the index and the most it is worth below it, at each distance in
/// deviations, for bets of one life.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TailFloor {
    pub life_ms: Millis,
    /// The least yes price (bps of one) above the index, `up_bps`, and one less its greatest below it, `down_bps`.
    pub up_bps: DistanceTable,
    pub down_bps: DistanceTable,
}

/// The terms of one expiry kind of one underlying.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BinaryExpiry {
    pub kind: ExpiryKind,
    /// The window before expiry the settlement averages the index over.
    pub settlement_window_ms: Millis,
    /// The time before expiry from which nothing trades.
    pub cutoff_ms: Millis,
    /// The rung spacing, in bps of a standard deviation of the bet's life at its listing.
    pub rung_spacing_sd_bps: i64,
    /// A daily's strike step is the round number (tenths of a unit of the underlying) nearest the spacing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strike_steps_tenths: Vec<i64>,
    /// A weekly's step is the whole number of daily steps nearest the round number, a tie taking the larger.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strike_step_whole_multiple_of_daily: bool,
    /// The ladder holds the rungs covering this many bps of a deviation either side of the index.
    pub ladder_half_length_sd_bps: i64,
    /// The spread (bps of one), at least, and at most, a bet is quoted with.
    pub base_spread_bps: i64,
    pub max_spread_bps: i64,
    /// The most the house could lose on one strike, and on all of an expiry's strikes, in tenths of a bp of its NAV.
    pub max_strike_payout_tenth_bps: i64,
    pub max_expiry_payout_tenth_bps: i64,
    /// The weekly grid's shift from the daily one, in bps of a daily rung.
    pub strike_offset_of_daily_rung_bps: i64,
    /// The most a strike's larger side may pay in all, whatever the NAV.
    pub max_strike_payout_usdc: Fixed,
}

/// One underlying's price model and bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BinaryUnderlying {
    /// The market whose index the bets settle on.
    pub market: MarketId,
    /// The index move (tenths of a bp) a quote's lag term covers.
    pub lag_move_tenth_bps: i64,
    /// The least and most the 30-day volatility level may be, in bps of one (4500 is 45 vol points).
    pub atm_vol_floor_bps: i64,
    pub atm_vol_ceiling_bps: i64,
    /// The most the level may move within a minute and within an hour, from the level at its start.
    pub max_step_per_minute_bps: i64,
    pub max_step_per_hour_bps: i64,
    /// How long a level prices, from the time it is set; after it nothing on the underlying trades.
    pub staleness_ms: Millis,
    /// The ratio (bps) of the level a bet of each life is quoted at, `(life_ms, ratio)`, straight between lives
    /// in the log of the life and held at its ends.
    pub vol_ratio_by_life_bps: Vec<(Millis, i64)>,
    /// The 24 UTC hours' factors on the level (bps), whose root mean square over the hours a bet has left, over
    /// that of a whole day, scales its level.
    pub hour_factor_bps: Vec<i64>,
    pub tail_floors: Vec<TailFloor>,
    pub expiries: Vec<BinaryExpiry>,
}

/// The parameters of binary options: a price tick and each underlying's terms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BinaryParams {
    /// The tick prices are quoted in (bps of one).
    pub price_tick_bps: i64,
    pub underlyings: Vec<BinaryUnderlying>,
}

impl BinaryParams {
    /// `underlying`'s terms.
    pub fn underlying(&self, market: MarketId) -> Option<&BinaryUnderlying> {
        self.underlyings.iter().find(|u| u.market == market)
    }
}

impl BinaryUnderlying {
    /// The terms of `kind`.
    pub fn expiry(&self, kind: ExpiryKind) -> Option<&BinaryExpiry> {
        self.expiries.iter().find(|e| e.kind == kind)
    }
}
