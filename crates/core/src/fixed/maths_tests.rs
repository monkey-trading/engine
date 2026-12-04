//! `exp`, `ln` and the normal distribution against the committed known answers
//! (`tests/vectors/option_maths.json`, written by `scripts/option-vectors.py` with mpmath), and their
//! properties over each domain.

use alloy_primitives::U256;
use serde_json::Value;

use super::maths::{Q, exp_q, ln_q, norm_cdf_q, variance_root_q};
use super::{Fixed, to_q};

/// The vectors' section `name`.
pub(crate) fn vectors(name: &str) -> Vec<Value> {
    let doc: Value = serde_json::from_str(include_str!("../../tests/vectors/option_maths.json")).unwrap();
    doc[name].as_array().unwrap_or_else(|| panic!("no vector section {name}")).clone()
}

/// A string field of a vector as an integer.
pub(crate) fn int(value: &Value) -> i128 {
    value.as_str().unwrap().parse().unwrap()
}

/// The wide answer of a vector.
fn wide(vector: &Value) -> i128 {
    int(&vector["wide"])
}

/// The input of a vector as a `Fixed`.
fn input(vector: &Value) -> Fixed {
    Fixed::from_raw(int(&vector["x"]))
}

/// A deterministic stream of numbers in `0..bound`, from 126 random bits so a bound up to 10^20 is covered
/// whole, so a property test needs no randomness.
pub(crate) fn stream(seed: u64) -> impl FnMut(i128) -> i128 {
    let mut state = seed;
    let mut next = move || {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        state >> 1
    };
    move |bound| ((i128::from(next()) << 63) | i128::from(next())) % bound
}

#[test]
fn exp_matches_the_known_answers_to_a_relative_1e_15() {
    let vectors = vectors("exp");
    assert!(vectors.len() > 100);
    for vector in &vectors {
        let got = exp_q(to_q(input(vector))).unwrap();
        let tolerance = 4 + wide(vector) / 1_000_000_000_000_000;
        assert!((got - wide(vector)).abs() <= tolerance, "exp({}): {got} against {}", vector["x"], vector["wide"]);
        let fixed = input(vector).exp().map(Fixed::raw);
        let expected = int(&vector["raw"]);
        match fixed {
            Some(raw) => assert!(
                (raw - expected).abs() <= 1 + expected / 1_000_000_000_000_000,
                "Fixed::exp({}) is {raw}, not {expected}",
                vector["x"]
            ),
            None => assert!(expected > Fixed::MAX_INPUT.raw(), "Fixed::exp({}) refused {expected}", vector["x"]),
        }
    }
}

#[test]
fn ln_matches_the_known_answers_to_1e_16() {
    for vector in &vectors("ln") {
        let got = ln_q(to_q(input(vector))).unwrap();
        assert!((got - wide(vector)).abs() <= 100, "ln({}): {got} against {}", vector["x"], vector["wide"]);
        let raw = input(vector).ln().unwrap().raw();
        assert!((raw - int(&vector["raw"])).abs() <= 1, "Fixed::ln({}) is {raw}", vector["x"]);
    }
}

#[test]
fn norm_cdf_matches_the_known_answers_to_1e_14() {
    let vectors = vectors("norm_cdf");
    assert!(vectors.len() > 250);
    for vector in &vectors {
        let got = norm_cdf_q(to_q(input(vector)));
        assert!((got - wide(vector)).abs() <= 10_000, "N({}): {got} against {}", vector["x"], vector["wide"]);
        let raw = input(vector).norm_cdf().raw();
        assert!((raw - int(&vector["raw"])).abs() <= 1, "Fixed::norm_cdf({}) is {raw}", vector["x"]);
    }
}

#[test]
fn exp_and_ln_refuse_what_they_cannot_give() {
    assert_eq!(Fixed::ZERO.ln(), None);
    assert_eq!(Fixed::from_int(-1).ln(), None);
    assert_eq!(Fixed::from_int(21).exp(), None);
    assert_eq!(Fixed::from_int(-23).exp(), Some(Fixed::ZERO));
    assert_eq!(exp_q(41 * Q), None);
    assert_eq!(ln_q(0), None);
}

#[test]
fn exp_of_zero_is_one_and_ln_of_one_is_zero() {
    assert_eq!(Fixed::ZERO.exp(), Some(Fixed::ONE));
    assert_eq!(Fixed::ONE.ln(), Some(Fixed::ZERO));
    assert_eq!(Fixed::ZERO.norm_cdf(), Fixed::from_raw(500_000_000));
}

#[test]
fn ln_inverts_exp_over_the_domain() {
    let mut next = stream(1);
    for _ in 0..2_000 {
        // Below e^-8 the exponential's own 10^-18 resolution leaves ln fewer than 14 digits.
        let x = next(28 * Q) - 8 * Q;
        let round = ln_q(exp_q(x).unwrap()).unwrap();
        assert!((round - x).abs() <= 10_000, "ln(exp({x})) is {round}");
    }
}

#[test]
fn exp_adds_exponents() {
    let mut next = stream(2);
    for _ in 0..2_000 {
        let (a, b) = (next(10 * Q) - 5 * Q, next(10 * Q) - 5 * Q);
        let product = super::qmul(exp_q(a).unwrap(), exp_q(b).unwrap());
        let direct = exp_q(a + b).unwrap();
        assert!((product - direct).abs() <= 1_000 + direct / 1_000_000_000_000_000, "exp({a}+{b})");
    }
}

#[test]
fn norm_cdf_is_symmetric_monotone_and_bounded() {
    let mut next = stream(3);
    let mut previous = 0;
    for step in -9_000..=9_000i128 {
        let x = step * Q / 1_000;
        let cdf = norm_cdf_q(x);
        assert!((0..=Q).contains(&cdf), "N({x}) = {cdf}");
        assert!(cdf >= previous, "N falls at {x}");
        assert!((cdf + norm_cdf_q(-x) - Q).abs() <= 10_000, "N({x}) + N(-{x}) is not one");
        previous = cdf;
    }
    for _ in 0..1_000 {
        let x = next(18 * Q) - 9 * Q;
        let wider = norm_cdf_q(x + Q / 1_000);
        assert!(wider >= norm_cdf_q(x), "N falls past {x}");
    }
}

#[test]
fn the_variance_root_is_the_volatility_over_the_square_root_of_the_year_fraction() {
    const YEAR: i128 = 365 * 86_400_000;
    // A volatility of 1 over exactly one year is 1, and over a quarter of one is 1/2.
    assert_eq!(variance_root_q(Q, YEAR as i64, YEAR), Some(Q));
    assert_eq!(variance_root_q(Q, (YEAR / 4) as i64, YEAR), Some(Q / 2));
    assert_eq!(variance_root_q(0, 1, YEAR), Some(0));
    assert_eq!(variance_root_q(Q, 0, YEAR), Some(0));
    assert_eq!(variance_root_q(-1, 1, YEAR), None);
    assert_eq!(variance_root_q(5 * Q + 1, 1, YEAR), None);
    // The smallest volatility for one millisecond keeps its digits: 1e-9 * sqrt(1 / 3.1536e10).
    let tiny = variance_root_q(1_000_000_000, 1, YEAR).unwrap();
    assert!((tiny - 5_631).abs() <= 1, "{tiny}");
    // Squared and scaled back it is the volatility squared times the year fraction, to the root's rounding.
    let mut next = stream(4);
    for _ in 0..2_000 {
        let (sigma, ms) = (next(5 * Q), 1 + next(3 * YEAR) as i64);
        let root = variance_root_q(sigma, ms, YEAR).unwrap();
        let exact = i128::try_from(
            U256::from(sigma as u128) * U256::from(sigma as u128) * U256::from(ms as u128) / U256::from(YEAR as u128),
        )
        .unwrap();
        // root^2 against sigma^2 * ms / year, both at Q^2: a root's half unit moves its square by root.
        let squared = U256::from(root as u128) * U256::from(root as u128);
        let diff = if squared > U256::from(exact as u128) {
            squared - U256::from(exact as u128)
        } else {
            U256::from(exact as u128) - squared
        };
        assert!(diff <= U256::from(2 * root as u128 + 2), "sigma {sigma} ms {ms}: {root}");
    }
}
