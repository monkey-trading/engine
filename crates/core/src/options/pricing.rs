//! The price of a European option on an index with no drift: Black-Scholes with a zero rate, so the
//! forward is the index. With total variance `w = vol^2 * years`,
//! `d1 = (ln(spot / strike) + w / 2) / sqrt(w)`, `d2 = d1 - sqrt(w)`, a call is
//! `spot * N(d1) - strike * N(d2)` and a put `strike * N(-d2) - spot * N(-d1)`, which is each one's
//! worth and never below its intrinsic value.
//!
//! Every step runs at `fixed::WIDE_ONE`'s 18 decimals, `sqrt(w)` is taken once from the exact product of
//! the volatility squared and the time (`variance_root_q`), and the price rounds once to nine. The error
//! against an exact evaluation is at most half a unit in the last place of `Fixed` plus 10^-14 of the
//! larger of spot and strike with a minute or more to expiry, and 10^-12 of it in the last minute, so it
//! is one unit (10^-9) for a unit spot, and the vectors in `tests/vectors/option_maths.json` hold it there.

use crate::Fixed;
use crate::fixed::{WIDE_ONE, from_q, ln_q, mul_div_nearest, norm_cdf_q, qmul, to_q, variance_root_q};
use crate::options::OptionKind;
use crate::types::Millis;

/// Milliseconds in the 365-day year volatility is quoted over.
pub const MS_PER_YEAR: i128 = 365 * 86_400_000;

/// The price of an option, rounded to nearest, or `None` outside the domain: `spot` or `strike` not
/// positive or above [`Fixed::MAX_INPUT`], `vol` negative or above 5, or `remaining_ms` negative or
/// beyond three years. At expiry or with no volatility it is the intrinsic value.
pub fn price(kind: OptionKind, spot: Fixed, strike: Fixed, vol: Fixed, remaining_ms: Millis) -> Option<Fixed> {
    let valid = |x: Fixed| x.is_positive() && x <= Fixed::MAX_INPUT;
    if !valid(spot) || !valid(strike) || vol.is_negative() || vol > Fixed::from_int(5) {
        return None;
    }
    if !(0..=3 * MS_PER_YEAR as i64).contains(&remaining_ms) {
        return None;
    }
    let (s, k) = (to_q(spot), to_q(strike));
    let intrinsic = match kind {
        OptionKind::Call => (spot - strike).max(Fixed::ZERO),
        OptionKind::Put => (strike - spot).max(Fixed::ZERO),
    };
    let Some(root_w) = variance_root_q(to_q(vol), remaining_ms, MS_PER_YEAR).filter(|root| *root > 0) else {
        return Some(intrinsic);
    };
    let moneyness = ln_q(mul_div_nearest(s, WIDE_ONE, k)?)?;
    // d1 = ln(spot / strike) / sqrt(w) + sqrt(w) / 2, with no variance rounded on the way.
    let d1 = mul_div_nearest(moneyness, WIDE_ONE, root_w)? + root_w / 2;
    let d2 = d1 - root_w;
    let value = match kind {
        OptionKind::Call => qmul(s, norm_cdf_q(d1)) - qmul(k, norm_cdf_q(d2)),
        OptionKind::Put => qmul(k, norm_cdf_q(-d2)) - qmul(s, norm_cdf_q(-d1)),
    };
    // Rounding can leave a hair under intrinsic value, and no option is worth more than its payoff's
    // bound: the underlying for a call, the strike for a put.
    let bound = match kind {
        OptionKind::Call => spot,
        OptionKind::Put => strike,
    };
    Some(from_q(value).max(intrinsic).min(bound))
}
