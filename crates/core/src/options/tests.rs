//! Option pricing against the committed known answers, its properties over the parameter range, the
//! smile and the bounds' checks.

use crate::Fixed;
use crate::fixed::maths_tests::{int, vectors};
use crate::options::{MS_PER_YEAR, OptionConfig, OptionKind, OptionSurface, price, vol_at};

fn fixed(x: &serde_json::Value) -> Fixed {
    Fixed::from_raw(int(x))
}

fn config() -> OptionConfig {
    OptionConfig {
        min_vol: Fixed::from_raw(200_000_000),
        max_vol: Fixed::from_int(3),
        max_skew: Fixed::from_int(2),
        max_curvature: Fixed::from_int(10),
        max_level_step: Fixed::from_raw(100_000_000),
        surface_ttl_ms: 600_000,
        max_series: 100,
    }
}

#[test]
fn prices_match_the_known_answers_to_a_unit_for_a_unit_spot_and_to_1e_14_of_the_spot() {
    let vectors = vectors("price");
    assert!(vectors.len() > 350);
    let mut worst_per_unit = 0i128;
    for v in &vectors {
        let (spot, strike, vol) = (fixed(&v["spot"]), fixed(&v["strike"]), fixed(&v["vol"]));
        let ms = v["remaining_ms"].as_i64().unwrap();
        for (kind, name) in [(OptionKind::Call, "call"), (OptionKind::Put, "put")] {
            let got = price(kind, spot, strike, vol, ms).unwrap().raw();
            let expected = int(&v[name]["raw"]);
            // Half a unit of rounding, and the wide scale's error: a 1e-14 share of the larger side, 1e-12 in
            // the last minute, where the total volatility is least.
            let share = if ms <= 60_000 { 1_000_000_000_000 } else { 100_000_000_000_000 };
            let allowed = 1 + spot.raw().max(strike.raw()) / share;
            assert!((got - expected).abs() <= allowed, "{name} {spot} {strike} {vol} {ms}: {got} against {expected}");
            if spot == Fixed::ONE {
                worst_per_unit = worst_per_unit.max((got - expected).abs());
            }
        }
    }
    assert!(worst_per_unit <= 1, "a unit spot's price is within one unit: {worst_per_unit}");
}

#[test]
fn put_call_parity_holds_within_two_units() {
    let mut state = 7u64;
    for _ in 0..3_000 {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let spot = Fixed::from_raw(1_000_000_000 + i128::from(state >> 40) * 1_000);
        let strike = Fixed::from_raw(500_000_000 + i128::from((state >> 20) & 0xfffff) * 2_000);
        let vol = Fixed::from_raw(50_000_000 + i128::from((state >> 8) & 0xfffff) * 2_000);
        let ms = i64::try_from(state >> 33).unwrap() % (2 * MS_PER_YEAR as i64) + 1;
        let call = price(OptionKind::Call, spot, strike, vol, ms).unwrap();
        let put = price(OptionKind::Put, spot, strike, vol, ms).unwrap();
        assert!((call - put - (spot - strike)).abs().raw() <= 2, "parity {spot} {strike} {vol} {ms}");
    }
}

#[test]
fn a_price_stays_between_intrinsic_value_and_its_bound_and_rises_with_volatility_and_time() {
    let (spot, vols) = (Fixed::from_int(100), [0.05, 0.2, 0.6, 1.5, 4.0].map(|v| Fixed::from_raw((v * 1e9) as i128)));
    for strike in [10, 60, 95, 100, 105, 160, 900].map(Fixed::from_int) {
        for kind in [OptionKind::Call, OptionKind::Put] {
            let intrinsic = match kind {
                OptionKind::Call => (spot - strike).max(Fixed::ZERO),
                OptionKind::Put => (strike - spot).max(Fixed::ZERO),
            };
            let bound = if kind == OptionKind::Call { spot } else { strike };
            let mut by_vol = Fixed::ZERO;
            for vol in vols {
                let mut by_time = Fixed::ZERO;
                for ms in [1, 60_000, 86_400_000, 30 * 86_400_000, MS_PER_YEAR as i64] {
                    let p = price(kind, spot, strike, vol, ms).unwrap();
                    assert!(p >= intrinsic && p <= bound, "{kind:?} {strike} {vol} {ms}: {p}");
                    assert!(p >= by_time, "{kind:?} {strike} {vol}: price falls with time at {ms}");
                    by_time = p;
                }
                let year = price(kind, spot, strike, vol, MS_PER_YEAR as i64).unwrap();
                assert!(year >= by_vol, "{kind:?} {strike}: price falls with volatility at {vol}");
                by_vol = year;
            }
        }
    }
}

#[test]
fn at_expiry_or_with_no_volatility_an_option_is_worth_its_intrinsic_value() {
    let (spot, strike) = (Fixed::from_int(110), Fixed::from_int(100));
    assert_eq!(price(OptionKind::Call, spot, strike, Fixed::ONE, 0), Some(Fixed::from_int(10)));
    assert_eq!(price(OptionKind::Put, spot, strike, Fixed::ONE, 0), Some(Fixed::ZERO));
    assert_eq!(price(OptionKind::Put, strike, spot, Fixed::ZERO, 86_400_000), Some(Fixed::from_int(10)));
}

#[test]
fn an_option_outside_the_domain_has_no_price() {
    let one = Fixed::ONE;
    assert_eq!(price(OptionKind::Call, Fixed::ZERO, one, one, 1), None);
    assert_eq!(price(OptionKind::Call, one, Fixed::ZERO, one, 1), None);
    assert_eq!(price(OptionKind::Call, one, one, Fixed::from_int(-1), 1), None);
    assert_eq!(price(OptionKind::Call, one, one, Fixed::from_int(6), 1), None);
    assert_eq!(price(OptionKind::Call, one, one, one, -1), None);
    assert_eq!(price(OptionKind::Call, one, one, one, 4 * MS_PER_YEAR as i64), None);
    assert_eq!(price(OptionKind::Call, Fixed::MAX_INPUT + one, one, one, 1), None);
}

#[test]
fn the_smile_is_the_level_at_the_money_and_is_clamped_into_the_bounds() {
    let bounds = config();
    let spot = Fixed::from_int(100);
    let surface = |level: i64, skew: i64, curvature: i64| OptionSurface {
        level: Fixed::from_raw(i128::from(level)),
        skew: Fixed::from_raw(i128::from(skew)),
        curvature: Fixed::from_raw(i128::from(curvature)),
        set_at_ms: 0,
    };
    let flat = surface(600_000_000, 0, 0);
    assert_eq!(vol_at(&bounds, &flat, spot, spot), Some(Fixed::from_raw(600_000_000)));
    // A put-skewed smile: lower strikes carry more volatility, linearly in log-moneyness.
    let skewed = surface(600_000_000, -500_000_000, 0);
    let low = vol_at(&bounds, &skewed, spot, Fixed::from_int(80)).unwrap();
    let high = vol_at(&bounds, &skewed, spot, Fixed::from_int(125)).unwrap();
    assert!(low > Fixed::from_raw(600_000_000) && high < Fixed::from_raw(600_000_000), "{low} {high}");
    // 0.6 + 0.5 * ln(1.25), ln(1.25) = 0.22314355131...: 0.711571776
    assert!((low.raw() - 711_571_776).abs() <= 2, "{low}");
    let wild = surface(600_000_000, 0, 10_000_000_000);
    assert_eq!(vol_at(&bounds, &wild, spot, Fixed::from_int(1_000)), Some(bounds.max_vol));
    let negative = surface(600_000_000, -2_000_000_000, 0);
    assert_eq!(vol_at(&bounds, &negative, spot, Fixed::from_int(1_000)), Some(bounds.min_vol));
}

#[test]
fn bounds_that_are_unordered_or_outside_the_domain_are_refused() {
    assert_eq!(config().validate(), Ok(()));
    let refused = |change: fn(&mut OptionConfig)| {
        let mut bounds = config();
        change(&mut bounds);
        bounds.validate().expect_err("refused")
    };
    refused(|b| b.min_vol = Fixed::ZERO);
    refused(|b| b.min_vol = Fixed::from_int(4));
    refused(|b| b.min_vol = b.max_vol);
    refused(|b| b.max_vol = Fixed::from_int(6));
    refused(|b| b.max_skew = Fixed::from_int(-1));
    refused(|b| b.max_curvature = Fixed::from_int(101));
    refused(|b| b.max_level_step = Fixed::ZERO);
    refused(|b| b.max_level_step = Fixed::from_int(3));
    refused(|b| b.surface_ttl_ms = 59_999);
    refused(|b| b.surface_ttl_ms = 7 * 86_400_000 + 1);
    refused(|b| b.max_series = 0);
    refused(|b| b.max_series = 10_001);
}

/// The cost of repricing a launch-scale chain on one price: 140 series on one underlying, as the
/// production plan lists (about 7 expiries of 10 strikes of each kind). Run by hand:
/// `cargo test -p engine-core --lib options::tests::repricing_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark"]
fn repricing_cost() {
    let spot = Fixed::from_int(100_000);
    let bounds = config();
    let surface = OptionSurface {
        level: Fixed::from_raw(600_000_000),
        skew: Fixed::from_raw(-200_000_000),
        curvature: Fixed::from_int(1),
        set_at_ms: 0,
    };
    let series: Vec<(OptionKind, Fixed, i64)> = (0..140)
        .map(|n| {
            let kind = if n % 2 == 0 { OptionKind::Call } else { OptionKind::Put };
            (kind, Fixed::from_int(80_000 + 2_000 * (n / 14) as i64), (1 + n as i64 % 7) * 7 * 86_400_000)
        })
        .collect();
    let started = std::time::Instant::now();
    let rounds = 200;
    let mut sum = Fixed::ZERO;
    for round in 0..rounds {
        let spot = spot + Fixed::from_int(round);
        for (kind, strike, ms) in &series {
            let vol = vol_at(&bounds, &surface, spot, *strike).unwrap();
            sum += price(*kind, spot, *strike, vol, *ms).unwrap();
        }
    }
    let per_price = started.elapsed() / rounds as u32;
    println!(
        "{} series: {per_price:?} a price, {:?} a series (checksum {sum})",
        series.len(),
        per_price / series.len() as u32
    );
}
