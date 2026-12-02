//! Guaranteed stops, from `V97`.
//!
//! A market's listing may name a [`GuaranteedStopSpec`]. In such a market a position's stop loss may be
//! flagged guaranteed (`PositionLevels::guaranteed`): when the position's closing price reaches it, gap
//! included, the position closes exactly at the stop's level, with no spread, and the account pays the
//! market's premium on the position's notional at that level, only then. The house books the difference
//! between the level and the closing price an ordinary stop would have paid.
//!
//! - **Premium.** `GuaranteedStopSpec::premium_tenth_bps` of the position's notional at the level, in USD,
//!   rounded up, charged from the account's balance beside the fill (`fill`). A stop that never fires, is
//!   removed, or is closed with its position any other way charges nothing.
//! - **Reservation.** While a stop is guaranteed, the premium on the position as it stands, at the stop's level
//!   and the market's FX mark, joins the account's initial requirement (`reserve`): new risk and withdrawals
//!   see it, and the close-out level does not.
//! - **Distance.** A guaranteed stop lies at least `min_distance_bps` of the closing price from it, widened by
//!   the market's stress level to the larger of that and the level's size-spread multiple of it, on top of the
//!   market's ordinary minimum level distance (`request`).
//! - **Shut or unpriced.** While its market cannot trade, a guaranteed stop may be moved further away, made an
//!   ordinary stop, or removed, never set or moved nearer (`request`).
//! - **Caps.** A stop's worst-case shortfall is its notional at the level times the market's gap budget. The sum
//!   over a market is capped at a share of the market's house cap, and the sum over every market at a share of
//!   the house's total cap (`caps`). A fill that would breach either is refused, so every fill that grows a
//!   guaranteed position meets them, and stops already set stay.
//! - **Bounds.** A listed market's spec moves only as a listing notice of at least seven days names it, or by a
//!   passed normal vote: premium, distance and gap budget from their launch values to twice them, the cap at
//!   most its launch value (`bounds`).

mod bounds;
mod caps;
mod fill;
mod request;
mod reserve;

use serde::{Deserialize, Serialize};

pub use bounds::check_spec_range;
pub(crate) use request::{NamedStop, check_no_guaranteed_trail, moves_further};

/// The most a premium may be: 10% of notional, in tenths of a bp.
pub const MAX_PREMIUM_TENTH_BPS: i64 = 10_000;
/// The most a distance, a gap budget or a cap may be: 100%, in bps.
pub const MAX_BPS: i64 = 10_000;

/// What a market offers guaranteed stops at. Left out of a listing's encoding while unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl GuaranteedStopSpec {
    /// Checks every field is in range.
    /// Error cases:
    /// - a premium outside 1..=`MAX_PREMIUM_TENTH_BPS`, or a distance, gap budget or cap outside 1..=`MAX_BPS`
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
        Ok(())
    }
}
