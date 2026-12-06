//! The price of a binary's yes contract and the spread it is quoted with.
//!
//! The model is the calibration study's (`research/options-calibration/results/binary_proposal.toml`):
//! 1. The quoted level is the 30-day level times the ratio of the life left (`vol_ratio_by_life_bps`, straight in the
//!    log of the life between its knots, held at the ends) times the root mean square of `hour_factor_bps` over the
//!    UTC hours the bet has left, over that of a whole day.
//! 2. `s` is that level's deviation over the life left less two thirds of the settlement window (the window clamped
//!    to the life), with no drift: `s = level * sqrt((T - 2w/3) / year)`.
//! 3. The yes mid is `N(ln(S/K) / s)`, then floored by `tail_floors` at the distance `|ln(K/S)| / s`: above the
//!    index at least the up floor, below it at most one less the down floor, the tables of the lives either side
//!    weighted by the log of the life left, held at the ends.
//! 4. The spread is the larger of `base_spread_bps` and twice the lag term, the largest change of the floored mid
//!    for `lag_move_tenth_bps` of index move either way; one wider than `max_spread_bps` is refused.
//! 5. The ask is the mid plus half the spread rounded up to the tick, the bid the mid less half rounded down, each
//!    kept inside `[tick, 1 - tick]`. The clamp can narrow the quote below the spread near 0 and 1.
//!
//! Every step runs at `fixed::WIDE_ONE`'s 18 decimals in integers. Rounding: each root and each product rounds to
//! nearest at the wide scale (an error of a few wide units), the mid rounds to nearest `Fixed`, the spread up to
//! the next `Fixed` unit, and the bid and ask from those two. Against an exact evaluation the mid and the spread are
//! each within one `Fixed` unit (`tests/binary_maths.rs` holds them there; the vectors show none), and the ask and bid
//! are the exact value rounded in the stated direction, one tick off only where the exact value is within a few
//! units of a tick boundary.

use alloy_primitives::U256;

use super::{BPS, BinaryExpiry, BinaryUnderlying, TailFloor};
use crate::Fixed;
use crate::fixed::{WIDE_ONE as Q, from_q, ln_q, mul_div_nearest, norm_cdf_q, to_q, variance_root_q};
use crate::options::MS_PER_YEAR;
use crate::types::Millis;

/// Wide units in a basis point and in a tenth of one.
const BPS_Q: i128 = Q / 10_000;
const TENTH_BPS_Q: i128 = BPS_Q / 10;
/// `Fixed` units in a basis point of one, and wide units in a `Fixed` unit.
const RAW_PER_BPS: i128 = 100_000;
const WIDE_PER_RAW: i128 = Q / 1_000_000_000;
const HOUR_MS: i64 = 3_600_000;
/// The longest life a quote reads: the loop over its hours is bounded.
const MAX_LIFE_MS: i64 = 400 * 24 * HOUR_MS;
/// `ln` is held to 10^-16 for arguments from 10^-12 up; a spot over a strike beyond that is out of the domain.
const MIN_RATIO_Q: i128 = Q / 1_000_000_000_000;
const MAX_RATIO_Q: i128 = 1_000_000_000_000_000 * Q;
/// A distance beyond this many deviations prices as 0 or 1 whatever the exact size.
const SATURATION_Q: i128 = 10 * Q;

/// Why a quote is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteRefusal {
    /// An input outside what the maths handles: a spot or strike not in `(0, MAX_INPUT]` or further apart than
    /// 10^12 to one, a bet expired or lasting over 400 days, a level that is not positive or quotes above 500 vol
    /// points, or parameters that are malformed (a tick outside `(0, 5000)` bps, no ratio knots, not 24 hour factors).
    Domain,
    /// The spread would exceed the expiry's `max_spread_bps`.
    SpreadTooWide,
}

/// A yes contract's quote, USDC per contract in `(0, 1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryQuote {
    /// The yes price, floored by the tail tables, before the spread.
    pub mid: Fixed,
    /// The width a client pays across, before the tick: the larger of the base and twice the lag term.
    pub spread: Fixed,
    /// What a client sells yes back at.
    pub bid: Fixed,
    /// What a client buys yes at.
    pub ask: Fixed,
}

/// `a * b` at `Q`, rounded to nearest, or `None` outside `i128`.
fn mulq(a: i128, b: i128) -> Option<i128> {
    mul_div_nearest(a, b, Q)
}

/// `a / b` at `Q`, rounded to nearest, saturating at `SATURATION_Q` in magnitude. `b` is positive.
fn divq(a: i128, b: i128) -> i128 {
    mul_div_nearest(a, Q, b)
        .map_or(if a < 0 { -SATURATION_Q } else { SATURATION_Q }, |v| v.clamp(-SATURATION_Q, SATURATION_Q))
}

/// `sqrt(num / den)` at `Q`, rounded to nearest, for `num / den` up to 10^20 and a positive `den`.
fn sqrt_ratio_q(num: U256, den: U256) -> Option<i128> {
    let scaled = (num * U256::from(Q as u128) * U256::from(Q as u128) / den) << 2usize;
    if scaled.is_zero() {
        return Some(0);
    }
    // Newton from an over-estimate falls to floor(sqrt(4 * scaled)), which half-rounds up to the nearest root.
    let mut root = U256::from(1u8) << (scaled.bit_len().div_ceil(2) + 1);
    loop {
        let next = (root + scaled / root) >> 1usize;
        if next >= root {
            break;
        }
        root = next;
    }
    i128::try_from(u128::try_from((root + U256::from(1u8)) >> 1usize).ok()?).ok()
}

/// The ratio of the quoted level to the 30-day one for `life_ms` of life, at `Q`: straight in the log of the life
/// between knots `(life_ms, bps)`, held at the first and the last.
pub(super) fn ratio_q(knots: &[(Millis, i64)], life_ms: Millis) -> Option<i128> {
    let (first, last) = (knots.first()?, knots.last()?);
    let at = |bps: i64| i128::from(bps) * BPS_Q;
    if life_ms <= first.0 {
        return Some(at(first.1));
    }
    if life_ms >= last.0 {
        return Some(at(last.1));
    }
    let pair = knots.windows(2).find(|k| k[0].0 <= life_ms && life_ms < k[1].0)?;
    let (lo, hi) = (pair[0], pair[1]);
    let ln = |ms: Millis| ln_q(i128::from(ms) * Q);
    let (span, along) = (ln(hi.0)? - ln(lo.0)?, ln(life_ms)? - ln(lo.0)?);
    let weight = if span > 0 { mul_div_nearest(along, Q, span)? } else { 0 };
    Some(at(lo.1) + mul_div_nearest(at(hi.1) - at(lo.1), weight, Q)?)
}

/// The mean square of the hour factors over `[from, to)` over that of a whole day, as the square root of a ratio at
/// `Q`: the UTC hours the bet has left, each weighted by the time it overlaps.
pub(super) fn remaining_factor_q(factors: &[i64], from: Millis, to: Millis) -> Option<i128> {
    if factors.len() != 24 || factors.iter().any(|f| *f < 0) {
        return None;
    }
    let square = |f: i64| i128::from(f) * i128::from(f);
    let day: i128 = factors.iter().map(|f| square(*f)).sum();
    let (mut sum, mut at) = (0i128, from);
    while at < to {
        let hour = at.div_euclid(HOUR_MS);
        let next = ((hour + 1) * HOUR_MS).min(to);
        sum += square(factors[hour.rem_euclid(24) as usize]) * i128::from(next - at);
        at = next;
    }
    let den = i128::from(to - from) * day;
    if den <= 0 {
        return None;
    }
    sqrt_ratio_q(U256::from((sum * 24) as u128), U256::from(den as u128))
}

/// The deviation at `Q` of the log index over `[from, to)` less two thirds of `window_ms` (the window clamped to the
/// life), at the quoted level for that life, or `None` outside the domain. A zero window gives the life's own.
fn deviation_q(u: &BinaryUnderlying, level_bps: i64, from: Millis, to: Millis, window_ms: Millis) -> Option<i128> {
    let life = to.checked_sub(from)?;
    if !(1..=MAX_LIFE_MS).contains(&life) || level_bps <= 0 || window_ms < 0 {
        return None;
    }
    let sigma = mulq(i128::from(level_bps) * BPS_Q, ratio_q(&u.vol_ratio_by_life_bps, life)?)?;
    let w = window_ms.min(life);
    let root = variance_root_q(sigma, 3 * life - 2 * w, 3 * MS_PER_YEAR)?;
    let deviation = mulq(root, remaining_factor_q(&u.hour_factor_bps, from, to)?)?;
    (deviation > 0).then_some(deviation)
}

/// The deviation of the log index over a bet's whole life at the quoted level, as a fraction of the index: what
/// the strike ladder's rungs are sized by. Rounded to nearest `Fixed`.
pub(crate) fn life_deviation(u: &BinaryUnderlying, level_bps: i64, from: Millis, to: Millis) -> Option<Fixed> {
    deviation_q(u, level_bps, from, to, 0).map(from_q)
}

/// The value at `at` of the piecewise linear table `(distance in bps of a deviation, bps)`, at `Q`, held at its
/// first value inside the first distance and its last beyond the last.
fn interpolate(table: &[(i64, i64)], at: i128) -> Option<i128> {
    let point = |(k, v): (i64, i64)| (i128::from(k) * BPS_Q, i128::from(v) * BPS_Q);
    let (first, last) = (point(*table.first()?), point(*table.last()?));
    if at <= first.0 {
        return Some(first.1);
    }
    if at >= last.0 {
        return Some(last.1);
    }
    let pair = table.windows(2).find(|p| point(p[0]).0 <= at && at < point(p[1]).0)?;
    let (a, b) = (point(pair[0]), point(pair[1]));
    Some(a.1 + mul_div_nearest(b.1 - a.1, at - a.0, b.0 - a.0)?)
}

/// The tail tables a bet's life reads: one table, or two blended by `weight` at `Q`.
#[derive(Clone, Copy)]
enum FloorBlend<'a> {
    None,
    One(&'a TailFloor),
    Two(&'a TailFloor, &'a TailFloor, i128),
}

impl<'a> FloorBlend<'a> {
    /// The tables of the lives either side of `life_ms` weighted by the log of the life, held at the first and the
    /// last. No tables, no floors.
    fn new(tables: &'a [TailFloor], life_ms: Millis) -> Option<Self> {
        let (Some(first), Some(last)) = (tables.first(), tables.last()) else { return Some(Self::None) };
        if life_ms <= first.life_ms {
            return Some(Self::One(first));
        }
        if life_ms >= last.life_ms {
            return Some(Self::One(last));
        }
        let pair = tables.windows(2).find(|t| t[0].life_ms <= life_ms && life_ms < t[1].life_ms)?;
        let ln = |ms: Millis| ln_q(i128::from(ms) * Q);
        let (span, along) = (ln(pair[1].life_ms)? - ln(pair[0].life_ms)?, ln(life_ms)? - ln(pair[0].life_ms)?);
        let weight = if span > 0 { mul_div_nearest(along, Q, span)? } else { 0 };
        Some(Self::Two(&pair[0], &pair[1], weight))
    }

    /// The up and down floors at `Q` at `distance` deviations.
    fn floors(&self, distance: i128) -> Option<(i128, i128)> {
        let both = |t: &TailFloor| Some((interpolate(&t.up_bps, distance)?, interpolate(&t.down_bps, distance)?));
        match *self {
            Self::None => Some((0, 0)),
            Self::One(t) => both(t),
            Self::Two(a, b, weight) => {
                let (lo, hi) = (both(a)?, both(b)?);
                let blend = |a: i128, b: i128| Some(a + mul_div_nearest(b - a, weight, Q)?);
                Some((blend(lo.0, hi.0)?, blend(lo.1, hi.1)?))
            }
        }
    }
}

/// What a quote of one expiry shares across its strikes: the deviation `s`, the blend of the tail tables, and the
/// log of a lag move, none of which read the strike or the index.
pub struct ExpiryPricing<'a> {
    expiry: &'a BinaryExpiry,
    price_tick_bps: i64,
    s: i128,
    floors: FloorBlend<'a>,
    lag_move: i128,
}

impl<'a> ExpiryPricing<'a> {
    /// The shared inputs of a bet expiring at `expiry_ms`, at `now_ms`, at the 30-day level `level_bps`.
    pub fn new(
        underlying: &'a BinaryUnderlying,
        expiry: &'a BinaryExpiry,
        price_tick_bps: i64,
        level_bps: i64,
        now_ms: Millis,
        expiry_ms: Millis,
    ) -> Result<Self, QuoteRefusal> {
        let domain = QuoteRefusal::Domain;
        let life = expiry_ms.checked_sub(now_ms).ok_or(domain)?;
        let s = deviation_q(underlying, level_bps, now_ms, expiry_ms, expiry.settlement_window_ms).ok_or(domain)?;
        let floors = FloorBlend::new(&underlying.tail_floors, life).ok_or(domain)?;
        // The index may be a lag move up or down from what the quote last priced; the log of that move is added to `x`.
        let lag_move = ln_q(Q + i128::from(underlying.lag_move_tenth_bps.max(0)) * TENTH_BPS_Q).ok_or(domain)?;
        Ok(Self { expiry, price_tick_bps, s, floors, lag_move })
    }

    /// `x = ln(spot / strike)` at `Q`.
    fn log_ratio(spot: Fixed, strike: Fixed) -> Result<i128, QuoteRefusal> {
        let domain = QuoteRefusal::Domain;
        if !spot.is_valid_input() || !strike.is_valid_input() {
            return Err(domain);
        }
        let ratio = mul_div_nearest(to_q(spot), Q, to_q(strike)).filter(|r| (MIN_RATIO_Q..=MAX_RATIO_Q).contains(r));
        ln_q(ratio.ok_or(domain)?).ok_or(domain)
    }

    /// The floored yes price at `Q` for `x`: `N(x / s)`, at least the up floor for a strike at or above the index and
    /// at most one less the down floor below it.
    fn yes_q(&self, x: i128) -> Result<i128, QuoteRefusal> {
        let z = divq(x, self.s);
        let mid = norm_cdf_q(z);
        let (up, down) = self.floors.floors(z.abs()).ok_or(QuoteRefusal::Domain)?;
        // `z` is minus the strike's signed distance: a strike at or above the index has `z <= 0`.
        let price = if z <= 0 { mid.max(up) } else { mid.min(Q - down) };
        Ok(price.clamp(0, Q))
    }

    /// The floored yes mid of `strike` with the index at `spot`, with no spread and no tick: what a mark reads.
    pub fn mid(&self, spot: Fixed, strike: Fixed) -> Result<Fixed, QuoteRefusal> {
        Ok(from_q(self.yes_q(Self::log_ratio(spot, strike)?)?))
    }

    /// The quote of the yes contract of `strike` with the index at `spot`.
    pub fn quote(&self, spot: Fixed, strike: Fixed) -> Result<BinaryQuote, QuoteRefusal> {
        let (expiry, price_tick_bps) = (self.expiry, self.price_tick_bps);
        if !(1..BPS / 2).contains(&price_tick_bps) {
            return Err(QuoteRefusal::Domain);
        }
        let x = Self::log_ratio(spot, strike)?;
        let mid = self.yes_q(x)?;
        let lag = (self.yes_q(x + self.lag_move)? - mid).abs().max((self.yes_q(x - self.lag_move)? - mid).abs());

        let spread_raw = i128::from(expiry.base_spread_bps)
            .saturating_mul(RAW_PER_BPS)
            .max((2 * lag + WIDE_PER_RAW - 1) / WIDE_PER_RAW);
        if spread_raw > i128::from(expiry.max_spread_bps).saturating_mul(RAW_PER_BPS) {
            return Err(QuoteRefusal::SpreadTooWide);
        }
        let (mid_raw, tick) = (from_q(mid).raw(), i128::from(price_tick_bps) * RAW_PER_BPS);
        let (twice_mid, double_tick) = (2 * mid_raw, 2 * tick);
        let ask = (twice_mid + spread_raw + double_tick - 1).div_euclid(double_tick) * tick;
        let bid = (twice_mid - spread_raw).div_euclid(double_tick) * tick;
        let (low, high) = (tick, Fixed::ONE.raw() - tick);
        Ok(BinaryQuote {
            mid: Fixed::from_raw(mid_raw),
            spread: Fixed::from_raw(spread_raw),
            bid: Fixed::from_raw(bid.clamp(low, high)),
            ask: Fixed::from_raw(ask.clamp(low, high)),
        })
    }
}

/// The quote of the yes contract of `strike` for a bet expiring at `expiry_ms`, at `now_ms`, with the index at
/// `spot` and the 30-day level at `level_bps`; `price_tick_bps` is the tick prices are quoted in.
#[allow(clippy::too_many_arguments)]
pub fn quote(
    underlying: &BinaryUnderlying,
    expiry: &BinaryExpiry,
    price_tick_bps: i64,
    spot: Fixed,
    strike: Fixed,
    level_bps: i64,
    now_ms: Millis,
    expiry_ms: Millis,
) -> Result<BinaryQuote, QuoteRefusal> {
    ExpiryPricing::new(underlying, expiry, price_tick_bps, level_bps, now_ms, expiry_ms)?.quote(spot, strike)
}
