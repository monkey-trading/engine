//! The strike ladders: a step of round numbers, and the strikes on its grid that cover a stretch of deviations.
//!
//! A daily's step is the round number (`strike_steps_tenths` times a power of ten, in tenths of a unit of the
//! underlying) nearest `rung_spacing_sd_bps` of a deviation of the bet's life at its listing, in log distance, a tie
//! taking the smaller. A weekly's step is the whole number of daily steps nearest the weekly's own round number in
//! log distance, at least one, a tie taking the larger; the daily step is the one the week's days are held at. The
//! strikes are the multiples of the step (plus the grid's offset for a weekly) from `n` rungs below the one at or
//! under the index to `n` above it, where `n` covers `ladder_half_length_sd_bps` of a deviation upward from the top
//! of the index's rung.

use super::maths::life_deviation;
use super::{BPS, BinaryExpiry, BinaryUnderlying};
use crate::Fixed;
use crate::fixed::{WIDE_ONE as Q, mul_div_nearest, to_q};
use crate::types::Millis;

/// The most rungs either side of the index a ladder may hold.
pub const MAX_RUNGS_EACH_SIDE: i64 = 1_000;
/// The smallest and largest powers of ten a round number is searched at: `1e-8` units to `1e8`.
const MIN_POWER: i32 = -8;
const MAX_POWER: i32 = 8;

/// Why a ladder is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LadderRefusal {
    /// An input outside the maths' domain: a spot, deviation or step not positive or too large, no round numbers,
    /// a weekly step with no daily one, or parameters that are malformed.
    Domain,
    /// The ladder would hold more than `MAX_RUNGS_EACH_SIDE` rungs either side.
    TooManyRungs,
}

/// A ladder: its step and its strikes, ascending, unique and positive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ladder {
    pub step: Fixed,
    pub strikes: Vec<Fixed>,
}

/// The deviation of the log index over `[listing_ms, expiry_ms)` at the quoted level (30-day `level_bps` times the
/// life's ratio and hour factor), as a fraction of the index, rounded to nearest. The ladder reads it at listing.
pub fn listing_deviation(
    underlying: &BinaryUnderlying,
    level_bps: i64,
    listing_ms: Millis,
    expiry_ms: Millis,
) -> Result<Fixed, LadderRefusal> {
    life_deviation(underlying, level_bps, listing_ms, expiry_ms).ok_or(LadderRefusal::Domain)
}

/// The spacing a ladder aims for: `rung_spacing_sd_bps` of `deviation` of `spot`, in `Fixed` units, rounded to
/// nearest.
fn target_raw(expiry: &BinaryExpiry, deviation: Fixed, spot: Fixed) -> Result<i128, LadderRefusal> {
    if !spot.is_valid_input() || !deviation.is_positive() || expiry.rung_spacing_sd_bps <= 0 {
        return Err(LadderRefusal::Domain);
    }
    let wide = mul_div_nearest(to_q(deviation), to_q(spot), Q).ok_or(LadderRefusal::Domain)?;
    let wide =
        mul_div_nearest(wide, i128::from(expiry.rung_spacing_sd_bps), i128::from(BPS)).ok_or(LadderRefusal::Domain)?;
    let raw = mul_div_nearest(wide, 1, Q / 1_000_000_000).ok_or(LadderRefusal::Domain)?;
    if raw <= 0 || raw > Fixed::MAX_INPUT.raw() { Err(LadderRefusal::Domain) } else { Ok(raw) }
}

/// Whether `a` is no further than `b` from `x` in log distance: `max/min` ratios compared by cross product, exact.
pub(super) fn no_further(a: i128, b: i128, x: i128) -> bool {
    a.max(x) * b.min(x) <= b.max(x) * a.min(x)
}

/// The round number nearest `target` (raw units) in log distance among `tenths` times each power of ten, the
/// smaller of two equally near.
fn round_number(tenths: &[i64], target: i128) -> Result<i128, LadderRefusal> {
    if tenths.iter().any(|t| *t <= 0) {
        return Err(LadderRefusal::Domain);
    }
    // `tenths * 10^power / 10` units, in raw units of 10^-9: `tenths * 10^(power + 8)`.
    let mut candidates: Vec<i128> = (MIN_POWER..=MAX_POWER)
        .flat_map(|power| tenths.iter().map(move |t| i128::from(*t) * 10i128.pow((power + 8) as u32)))
        .filter(|c| *c <= Fixed::MAX_INPUT.raw())
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    let mut best = *candidates.first().ok_or(LadderRefusal::Domain)?;
    for c in candidates {
        // Ascending, so an equally near later candidate does not replace the smaller one.
        if !no_further(best, c, target) {
            best = c;
        }
    }
    Ok(best)
}

/// A daily's step: the round number of `expiry.strike_steps_tenths` nearest the rung spacing of `deviation` of
/// `spot`, in log distance, a tie taking the smaller. `deviation` is the listing deviation of the bet's life.
pub fn daily_step(expiry: &BinaryExpiry, deviation: Fixed, spot: Fixed) -> Result<Fixed, LadderRefusal> {
    let target = target_raw(expiry, deviation, spot)?;
    let mut sorted = expiry.strike_steps_tenths.clone();
    sorted.sort_unstable();
    round_number(&sorted, target).map(Fixed::from_raw)
}

/// A weekly's step: the whole number of `daily_step`s nearest the weekly's round number, in log distance, at least
/// one, a tie taking the larger. The round number is the one of `daily`'s `strike_steps_tenths` nearest
/// `weekly`'s rung spacing of `deviation` (the weekly's own listing deviation) of `spot`.
pub fn weekly_step(
    daily: &BinaryExpiry,
    weekly: &BinaryExpiry,
    deviation: Fixed,
    spot: Fixed,
    daily_step: Fixed,
) -> Result<Fixed, LadderRefusal> {
    if !daily_step.is_positive() {
        return Err(LadderRefusal::Domain);
    }
    let mut sorted = daily.strike_steps_tenths.clone();
    sorted.sort_unstable();
    let round = round_number(&sorted, target_raw(weekly, deviation, spot)?)?;
    let d = daily_step.raw();
    let below = (round / d).max(1);
    let (a, b) = (below * d, (below + 1) * d);
    Ok(Fixed::from_raw(if no_further(b, a, round) { b } else { a }))
}

/// The rungs either side of the index's rung that cover `ladder_half_length_sd_bps` of `deviation` upward from the
/// top of its rung: `max(1, ceil(spot * (e^(half * deviation) - 1) / step)) + 1`, the ceiling exact.
pub fn rungs_each_side(
    expiry: &BinaryExpiry,
    deviation: Fixed,
    spot: Fixed,
    step: Fixed,
) -> Result<u32, LadderRefusal> {
    if !spot.is_valid_input()
        || !deviation.is_positive()
        || !step.is_positive()
        || expiry.ladder_half_length_sd_bps <= 0
    {
        return Err(LadderRefusal::Domain);
    }
    let reach =
        deviation.mul_div(Fixed::from_bps(expiry.ladder_half_length_sd_bps), Fixed::ONE, crate::fixed::Rounding::Up);
    let growth = reach.exp().ok_or(LadderRefusal::Domain)? - Fixed::ONE;
    let distance = spot.mul_div(growth, Fixed::ONE, crate::fixed::Rounding::Up).raw();
    let rungs = (distance + step.raw() - 1) / step.raw();
    let n = rungs.max(1) + 1;
    if n > i128::from(MAX_RUNGS_EACH_SIDE) { Err(LadderRefusal::TooManyRungs) } else { Ok(n as u32) }
}

/// The strikes `step * j + offset` for the `rungs` integers `j` below the greatest one at or under `spot` through
/// `rungs` above it, ascending, those not positive left out.
pub fn grid_strikes(spot: Fixed, step: Fixed, offset: Fixed, rungs: u32) -> Vec<Fixed> {
    if !step.is_positive() {
        return Vec::new();
    }
    let base = (spot.raw() - offset.raw()).div_euclid(step.raw());
    let n = i128::from(rungs);
    (-n..=n).map(|j| (base + j) * step.raw() + offset.raw()).filter(|k| *k > 0).map(Fixed::from_raw).collect()
}

/// A daily's ladder at `spot`, its `deviation` the listing deviation of the bet's life.
pub fn daily_ladder(expiry: &BinaryExpiry, deviation: Fixed, spot: Fixed) -> Result<Ladder, LadderRefusal> {
    let step = daily_step(expiry, deviation, spot)?;
    let rungs = rungs_each_side(expiry, deviation, spot, step)?;
    Ok(Ladder { step, strikes: grid_strikes(spot, step, Fixed::ZERO, rungs) })
}

/// A weekly's ladder at `spot`: `deviation` is the weekly's listing deviation and `daily_step` the step the week's
/// days are held at; the grid is shifted up by `strike_offset_of_daily_rung_bps` of that daily step (rounded down).
pub fn weekly_ladder(
    daily: &BinaryExpiry,
    weekly: &BinaryExpiry,
    deviation: Fixed,
    spot: Fixed,
    daily_step: Fixed,
) -> Result<Ladder, LadderRefusal> {
    let step = weekly_step(daily, weekly, deviation, spot, daily_step)?;
    let rungs = rungs_each_side(weekly, deviation, spot, step)?;
    let offset = daily_step.mul_div(
        Fixed::from_bps(weekly.strike_offset_of_daily_rung_bps),
        Fixed::ONE,
        crate::fixed::Rounding::Down,
    );
    Ok(Ladder { step, strikes: grid_strikes(spot, step, offset, rungs) })
}
