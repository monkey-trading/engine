//! `exp`, `ln` and the normal distribution on [`Fixed`], from `V104`'s option pricing.
//!
//! Every function works in a wider scale, `Q` = 10^18 units to one, in `i128`, and rounds once to
//! `Fixed`'s nine decimals at the end, so the result is the correctly scaled value to within a
//! fraction of its last unit plus the error bound each function states. No float, table or
//! platform function is involved; the algorithms are fixed, and changing one changes every
//! option's mark, so it is a new protocol version.
//!
//! Error bounds, checked against the committed vectors (`tests/vectors/option_maths.json`, written
//! by `scripts/option-vectors.py` with `mpmath`) over `Fixed`'s own range, `exp` from -22 to 20.7 and
//! `ln` from 10^-9 to 10^9, and by property tests inside each domain below:
//! - [`exp_q`]: error at most 4 wide units plus 10^-15 of the result on `|x| <= 40`; the result is held to
//!   10^-18, so a result under 10^-6 has fewer than 12 correct digits.
//! - [`ln_q`]: absolute error at most 10^-16 on `x` from 10^-12 to 10^15.
//! - [`norm_cdf_q`]: absolute error at most 10^-14 everywhere, exact 0 and 1 beyond `|x| >= 8.5`
//!   where the tail is under 10^-17.

use alloy_primitives::U256;

use crate::fixed::{Fixed, Rounding, mul_div_raw};

/// The wide scale: one is 10^18 units.
pub(crate) const Q: i128 = 1_000_000_000_000_000_000;
/// `Fixed`'s units in one wide unit's thousand-millionth: the factor between the scales.
const TO_Q: i128 = Q / 1_000_000_000;
/// ln 2 at `Q`, rounded to nearest: 0.693147180559945309417...
const LN2_Q: i128 = 693_147_180_559_945_309;
/// 1 / sqrt(2 pi) at `Q`, rounded to nearest: 0.398942280401432677939...
const INV_SQRT_TAU_Q: i128 = 398_942_280_401_432_678;
/// sqrt 2 at `Q`, rounded to nearest: 1.414213562373095048801...
const SQRT2_Q: i128 = 1_414_213_562_373_095_049;
/// The most `exp_q` takes in either direction, in whole units: e^40 is about 2.4e17.
const EXP_LIMIT: i128 = 40;
/// Past this many standard deviations the tail is under 10^-17 and the distribution is 0 or 1.
const CDF_LIMIT_Q: i128 = 8_500_000_000_000_000_000;
/// Below this the distribution's series converges fast with no loss to the large cancelling sum
/// that the density's quantisation would multiply; above it, the continued fraction of the tail.
const CDF_SERIES_LIMIT_Q: i128 = 4 * Q;

/// `a * b / d`, rounded to nearest with halves toward positive infinity, or `None` outside `i128`:
/// `floor((floor(2ab/d) + 1) / 2)`.
pub(crate) fn mul_div_nearest(a: i128, b: i128, d: i128) -> Option<i128> {
    let twice = mul_div_raw(a, b.checked_mul(2)?, d, Rounding::Down)?;
    Some(twice.checked_add(1)? >> 1)
}

/// `a * b` at `Q`, rounded to nearest. Panics when the result is outside `i128`, which the callers'
/// domains rule out.
pub(crate) fn qmul(a: i128, b: i128) -> i128 {
    mul_div_nearest(a, b, Q).expect("a wide product in range")
}

/// A `Fixed` at `Q`.
pub(crate) fn to_q(x: Fixed) -> i128 {
    x.raw() * TO_Q
}

/// A value at `Q` as a `Fixed`, rounded to nearest, halves away from zero.
pub(crate) fn from_q(x: i128) -> Fixed {
    let half = TO_Q / 2;
    let rounded = if x >= 0 { (x + half) / TO_Q } else { -((-x + half) / TO_Q) };
    Fixed::from_raw(rounded)
}

/// e^x at `Q`, for `|x| <= 40`; `None` outside. Reduces `x = k ln 2 + r` with `|r| <= ln 2 / 2`,
/// sums the Taylor series of e^r (28 terms, truncation under 10^-24) and shifts by `k`.
pub(crate) fn exp_q(x: i128) -> Option<i128> {
    if x.abs() > EXP_LIMIT * Q {
        return None;
    }
    let k = mul_div_nearest(x, 1, LN2_Q)?;
    let r = x - k * LN2_Q;
    let mut term = Q;
    let mut sum = Q;
    for n in 1..=28 {
        term = qmul(term, r) / n;
        sum += term;
        if term == 0 {
            break;
        }
    }
    Some(if k >= 0 { sum << k } else { shift_right_nearest(sum, -k) })
}

/// `x >> n`, rounded to nearest, halves up, for a positive `x`.
fn shift_right_nearest(x: i128, n: i128) -> i128 {
    if n >= 127 { 0 } else { (x + (1i128 << (n - 1))) >> n }
}

/// The natural logarithm at `Q` of a positive `x` at `Q`, or `None` for zero and below. Reduces
/// `x = m 2^k` with `m` in `[sqrt(1/2), sqrt 2)`, then `ln m = 2 atanh z` for `z = (m-1)/(m+1)`, which is
/// at most 0.172, so the odd series' terms fall by 0.03 each and 14 terms are under 10^-21.
pub(crate) fn ln_q(x: i128) -> Option<i128> {
    if x <= 0 {
        return None;
    }
    let mut k = i128::from(127 - x.leading_zeros()) - i128::from(127 - Q.leading_zeros());
    let mut m = if k >= 0 { x >> k } else { x << -k };
    // `m` is in [Q/2, 2Q) after the shift by the bit lengths; fold it into [Q/sqrt2, Q*sqrt2).
    while m >= SQRT2_Q {
        m >>= 1;
        k += 1;
    }
    while m < Q * Q / SQRT2_Q {
        m <<= 1;
        k -= 1;
    }
    let z = mul_div_nearest(m - Q, Q, m + Q)?;
    let z2 = qmul(z, z);
    let mut power = z;
    let mut sum = 0i128;
    for n in 0..16 {
        sum += power / (2 * n + 1);
        power = qmul(power, z2);
        if power == 0 {
            break;
        }
    }
    Some(k * LN2_Q + 2 * sum)
}

/// The total volatility `sigma * sqrt(ms / ms_per_year)` at `Q`, for `sigma` at `Q` in `0..=5`, rounded to
/// nearest: `sqrt(sigma^2 * ms / ms_per_year)` taken once, in 256 bits with 32 extra bits, so no variance is
/// rounded to `Q` first and the root keeps its relative accuracy for the last milliseconds and the
/// smallest volatilities. `None` outside the domain: `sigma` negative or above 5, `ms` negative.
pub(crate) fn variance_root_q(sigma: i128, ms: i64, ms_per_year: i128) -> Option<i128> {
    if !(0..=5 * Q).contains(&sigma) || ms < 0 {
        return None;
    }
    let sigma = U256::from(u128::try_from(sigma).ok()?);
    let scaled = ((sigma * sigma * U256::from(ms.unsigned_abs())) << 64usize) / U256::from(ms_per_year.unsigned_abs());
    if scaled.is_zero() {
        return Some(0);
    }
    // Newton from an over-estimate falls to floor(sqrt(scaled)).
    let mut root = U256::from(1u8) << (scaled.bit_len().div_ceil(2) + 1);
    loop {
        let next = (root + scaled / root) >> 1usize;
        if next >= root {
            break;
        }
        root = next;
    }
    i128::try_from(u128::try_from((root + (U256::from(1u8) << 31usize)) >> 32usize).ok()?).ok()
}

/// The standard normal density at `Q` of `x` at `Q`: `exp(-x^2/2) / sqrt(2 pi)`, for `|x| <= 8.5`.
fn density_q(x: i128) -> i128 {
    let half_square = qmul(x, x) / 2;
    qmul(exp_q(-half_square).expect("under the exp limit for |x| <= 8.5"), INV_SQRT_TAU_Q)
}

/// The upper tail of the standard normal at `Q`, `P(Z > m)` for `m >= 0` at `Q`.
///
/// Below 4, `1/2 - phi(m) * sum m^(2n+1) / (2n+1)!!`, whose terms are all positive, so nothing
/// cancels; the sum is at most 4 thousand there, so the density's rounding (about 10^-18) is
/// multiplied by at most that. From 4, `phi(m) / (m + 1/(m + 2/(m + 3/(m + ...))))` evaluated from its
/// 100th partial denominator, whose truncation is far under 10^-18. From 8.5 the tail is under 10^-17:
/// exactly zero.
fn upper_tail_q(m: i128) -> i128 {
    if m >= CDF_LIMIT_Q {
        0
    } else if m >= CDF_SERIES_LIMIT_Q {
        let mut denominator = m;
        for n in (1..=100).rev() {
            denominator = m + mul_div_nearest(i128::from(n) * Q, Q, denominator).expect("denominator at least 4");
        }
        mul_div_nearest(density_q(m), Q, denominator).expect("denominator at least 4")
    } else {
        let square = qmul(m, m);
        let mut term = m;
        let mut sum = m;
        for n in 1..=200i128 {
            term = qmul(term, square) / (2 * n + 1);
            sum += term;
            if term == 0 {
                break;
            }
        }
        Q / 2 - qmul(density_q(m), sum)
    }
}

/// The standard normal distribution at `Q` of `x` at `Q`: `1 - tail(x)` above zero, `tail(-x)` below,
/// so a small probability keeps its absolute accuracy.
pub(crate) fn norm_cdf_q(x: i128) -> i128 {
    if x >= 0 { Q - upper_tail_q(x) } else { upper_tail_q(-x) }
}

impl Fixed {
    /// e^self, rounded to nearest, or `None` when the result is above [`Fixed::MAX_INPUT`]. Below
    /// -22 the result rounds to zero. See the module's error bound.
    pub fn exp(self) -> Option<Fixed> {
        if self.raw() < -22 * 1_000_000_000 {
            return Some(Fixed::ZERO);
        }
        if self.raw() > 21 * 1_000_000_000 {
            return None;
        }
        let result = from_q(exp_q(to_q(self))?);
        (result <= Fixed::MAX_INPUT).then_some(result)
    }

    /// The natural logarithm, rounded to nearest, or `None` for zero and negative values and above
    /// [`Fixed::MAX_INPUT`], which no input exceeds.
    pub fn ln(self) -> Option<Fixed> {
        if !self.is_positive() || self > Fixed::MAX_INPUT {
            return None;
        }
        ln_q(to_q(self)).map(from_q)
    }

    /// The standard normal cumulative distribution at `self`, rounded to nearest, for `self` of any
    /// size in [`Fixed::MAX_INPUT`]'s range: 0 and 1 beyond 8.5 standard deviations.
    pub fn norm_cdf(self) -> Fixed {
        if self.raw().abs() >= 9 * 1_000_000_000 {
            return if self.is_negative() { Fixed::ZERO } else { Fixed::ONE };
        }
        from_q(norm_cdf_q(to_q(self)))
    }
}
