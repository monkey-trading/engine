//! Guaranteed stops, from `V97`; their maximum distance, class stress multiples
//! and premium slope from `V102`.
//!
//! A market's listing may name a [`GuaranteedStopSpec`]. In such a market a position's stop loss may be
//! flagged guaranteed (`PositionLevels::guaranteed`): when the position's closing price reaches it, gap
//! included, the position closes exactly at the stop's level, with no spread, and the account pays the
//! market's premium on the position's notional at that level, only then. The house books the difference
//! between the level and the closing price an ordinary stop would have paid.
//!
//! - **Firing order.** On each price, a market's guaranteed stops fire before its resting orders and its other
//!   levels. In protocol version `V103` and later, the guaranteed stops of every market that a price command marks
//!   fire before the resting orders of any of those markets (`marks`). A knock-out's level therefore fires before
//!   any resting order in its underlying is checked.
//! - **Premium.** `GuaranteedStopSpec::premium_tenth_bps` of the position's notional at the level, in USD,
//!   rounded up, charged from the account's balance beside the fill (`fill`). A stop that never fires, is
//!   removed, or is closed with its position any other way charges nothing.
//!   From `V102`, where the spec names a `premium_slope_milli`, the rate is the spec's plus that slope times the
//!   stop's distance beyond the minimum distance at the stress level it is set at, in whole bps rounded up, at most
//!   10% of notional. It is recorded with the stop (`PositionLevels::premium_tenth_bps`) when the stop is set or
//!   moved, and a later change of the spec does not change it. A spec with no slope records none, and its stops
//!   pay the spec's rate as it stands.
//! - **Reservation.** While a stop is guaranteed, the premium on the position as it stands, at the stop's level
//!   and the market's FX mark, joins the account's initial requirement (`reserve`): new risk and withdrawals
//!   see it, and the close-out level does not.
//! - **Distance.** A guaranteed stop lies at least `min_distance_bps` of the closing price from it, widened by
//!   the market's stress level to the larger of that and the level's multiple of it, on top of the market's
//!   ordinary minimum level distance (`request`). The multiple is the spec's `stress_multiples` at levels 1 and 2
//!   from `V102`, the stress table's size-spread multiple where the spec names none. From `V102` a stop also lies at
//!   most `max_distance_bps` from the closing price, where the spec names one: a stop is priced at one premium, so
//!   a stop set far out costs the house more than it pays. The maximum distance widens with the stress level by
//!   the same multiple as the minimum distance, so a stop stays on offer under stress. A stop already set is
//!   checked against neither distance.
//! - **Shut or unpriced.** While its market cannot trade, a guaranteed stop may be moved further away, made an
//!   ordinary stop, or removed, never set or moved nearer (`request`). From `V102`, where the spec names a maximum
//!   distance, a stop moved further away stays within it of the position's last mark, and none moves while the
//!   market is open with no price.
//! - **Caps.** A stop's worst-case shortfall is its notional at the level times the market's gap budget. The sum
//!   over a market is capped at a share of the market's house cap, and the sum over every market at a share of
//!   the house's total cap (`caps`). A fill that would breach either is refused, so every fill that grows a
//!   guaranteed position meets them, and stops already set stay.
//! - **Bounds.** A listed market's spec changes only through a listing notice of at least seven days, or through a
//!   passed normal vote (`bounds`). The premium, the distances, the gap budget, the stress multiples and the premium
//!   slope may each change only between its launch value and twice that value. The cap may change only to at most its
//!   launch value. The first maximum distance, stress multiples or premium slope that a market's listing sets become
//!   its launch values.

mod bounds;
mod caps;
mod fill;
mod request;
mod reserve;

use serde::{Deserialize, Serialize};

pub use bounds::check_spec_range;
pub(crate) use fill::GuaranteedClose;
pub(crate) use request::{NamedStop, check_no_guaranteed_trail, moves_further};

/// The most a premium may be: 10% of notional, in tenths of a bp.
pub const MAX_PREMIUM_TENTH_BPS: i64 = 10_000;
/// The most a distance, a gap budget or a cap may be: 100%, in bps.
pub const MAX_BPS: i64 = 10_000;
/// The most a stress multiple may be: 100 times, in bps.
pub const MAX_STRESS_MULTIPLE_BPS: i64 = 1_000_000;
/// The most a premium slope may be: a rate rising 1,000 tenths of a bp (100 bps) per bp of distance.
pub const MAX_PREMIUM_SLOPE_MILLI: i64 = 1_000_000;
/// One times, in bps: the least a stress multiple may be.
const ONE_BPS: i64 = 10_000;

/// The multiples of a market's minimum distance that apply at its stress levels 1 and 2, in bps of it (10,000 is
/// 1x); level 0 takes the minimum distance, and a level above 2 the level 2 multiple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StressMultiples {
    pub level_1_bps: i64,
    pub level_2_bps: i64,
}

impl StressMultiples {
    /// The multiple at stress `level`, in bps.
    pub(crate) fn at(&self, level: usize) -> i64 {
        match level {
            0 => ONE_BPS,
            1 => self.level_1_bps,
            _ => self.level_2_bps,
        }
    }
}

/// What a market offers guaranteed stops at. Left out of a listing's encoding while unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuaranteedStopSpec {
    /// The premium, in tenths of a bp of the position's notional at the stop's level.
    pub premium_tenth_bps: i64,
    /// How far from the closing price a guaranteed stop must lie at stress level 0, in bps of that price.
    pub min_distance_bps: i64,
    /// How far past its level the house assumes a guaranteed stop may fill beyond, in bps of the level, which
    /// sizes the stop's worst-case shortfall.
    pub gap_budget_bps: i64,
    /// The share of the market's house cap its guaranteed stops' worst-case shortfall may reach, in bps.
    pub cap_bps: i64,
    /// From `V102`, how far from the closing price a guaranteed stop may lie, in bps of that price. Without it a
    /// stop has no maximum distance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_distance_bps: Option<i64>,
    /// From `V102`, the multiples of `min_distance_bps` at stress levels 1 and 2. Without them the stress table's
    /// size-spread multiples apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stress_multiples: Option<StressMultiples>,
    /// From `V102`, how much the premium rate rises with the stop's distance beyond the minimum distance at the
    /// stress level it is set at: milli-tenths of a bp of rate per bp of distance (10,000 is one bp of premium per
    /// bp of distance). Without it the rate is `premium_tenth_bps` at every distance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_slope_milli: Option<i64>,
}

impl GuaranteedStopSpec {
    /// Checks every field is in range.
    /// Error cases:
    /// - a premium outside 1..=`MAX_PREMIUM_TENTH_BPS`, or a distance, gap budget or cap outside 1..=`MAX_BPS`
    /// - a maximum distance below the minimum distance
    /// - a premium slope outside 1..=`MAX_PREMIUM_SLOPE_MILLI`, or one with no maximum distance
    /// - a stress multiple below 1x or above `MAX_STRESS_MULTIPLE_BPS`, or at level 2 below the multiple at level 1
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_PREMIUM_TENTH_BPS).contains(&self.premium_tenth_bps) {
            return Err(format!("guaranteed_stop.premium_tenth_bps must be in 1..={MAX_PREMIUM_TENTH_BPS}"));
        }
        for (name, bps) in [
            ("min_distance_bps", self.min_distance_bps),
            ("gap_budget_bps", self.gap_budget_bps),
            ("cap_bps", self.cap_bps),
        ] {
            if !(1..=MAX_BPS).contains(&bps) {
                return Err(format!("guaranteed_stop.{name} must be in 1..={MAX_BPS}"));
            }
        }
        if let Some(max) = self.max_distance_bps
            && !(self.min_distance_bps..=MAX_BPS).contains(&max)
        {
            return Err(format!(
                "guaranteed_stop.max_distance_bps must be in min_distance_bps {}..={MAX_BPS}",
                self.min_distance_bps
            ));
        }
        if let Some(slope) = self.premium_slope_milli {
            if !(1..=MAX_PREMIUM_SLOPE_MILLI).contains(&slope) {
                return Err(format!("guaranteed_stop.premium_slope_milli must be in 1..={MAX_PREMIUM_SLOPE_MILLI}"));
            }
            if self.max_distance_bps.is_none() {
                return Err("guaranteed_stop.premium_slope_milli needs a max_distance_bps".into());
            }
        }
        if let Some(multiples) = self.stress_multiples {
            for (name, bps) in [("level_1_bps", multiples.level_1_bps), ("level_2_bps", multiples.level_2_bps)] {
                if !(ONE_BPS..=MAX_STRESS_MULTIPLE_BPS).contains(&bps) {
                    return Err(format!(
                        "guaranteed_stop.stress_multiples.{name} must be in {ONE_BPS}..={MAX_STRESS_MULTIPLE_BPS}"
                    ));
                }
            }
            if multiples.level_2_bps < multiples.level_1_bps {
                return Err("guaranteed_stop.stress_multiples.level_2_bps is below level_1_bps".into());
            }
        }
        Ok(())
    }
}
