//! The quote's and the ladders' properties and edge cases; the known answers are `tests/binary_maths.rs`.

use super::*;
use crate::Fixed;
use crate::types::Millis;

const DAY: Millis = 86_400_000;
const HOUR: Millis = 3_600_000;
/// A Friday at 08:00 UTC, 2026-12-11.
const FRIDAY: Millis = 1_797_062_400_000;
const TICK_BPS: i64 = 10;

fn f(s: &str) -> Fixed {
    s.parse().expect("a fixed-point literal")
}

fn tail(life_ms: Millis, up: &[(i64, i64)], down: &[(i64, i64)]) -> TailFloor {
    TailFloor { life_ms, up_bps: up.to_vec(), down_bps: down.to_vec() }
}

fn expiry(kind: ExpiryKind) -> BinaryExpiry {
    let daily = kind == ExpiryKind::Daily;
    BinaryExpiry {
        kind,
        settlement_window_ms: 1_800_000,
        cutoff_ms: 2_700_000,
        rung_spacing_sd_bps: 5000,
        strike_steps_tenths: if daily { vec![10, 20, 25, 50] } else { Vec::new() },
        strike_step_whole_multiple_of_daily: !daily,
        ladder_half_length_sd_bps: 25_000,
        base_spread_bps: 350,
        max_spread_bps: 2000,
        max_strike_payout_tenth_bps: 1536,
        max_expiry_payout_tenth_bps: 1152,
        strike_offset_of_daily_rung_bps: if daily { 0 } else { 5000 },
        max_strike_payout_usdc: f("130000"),
    }
}

/// BTC-USD's values in the calibration study's proposal.
pub(crate) fn btc() -> BinaryUnderlying {
    BinaryUnderlying {
        market: 1,
        lag_move_tenth_bps: 17,
        atm_vol_floor_bps: 1000,
        atm_vol_ceiling_bps: 17_500,
        max_step_per_minute_bps: 75,
        max_step_per_hour_bps: 650,
        staleness_ms: 600_000,
        vol_ratio_by_life_bps: vec![(HOUR, 5843), (DAY, 6626), (7 * DAY, 7254)],
        hour_factor_bps: vec![
            11449, 10268, 9181, 8225, 7623, 7873, 8003, 8421, 8822, 8453, 7929, 8493, 9933, 12276, 14599, 13090, 11063,
            11528, 10461, 10352, 10167, 9336, 9504, 9253,
        ],
        tail_floors: vec![
            tail(
                HOUR,
                &[
                    (10000, 1750),
                    (12500, 1320),
                    (15000, 990),
                    (17500, 760),
                    (20000, 590),
                    (25000, 370),
                    (30000, 250),
                    (35000, 170),
                    (40000, 120),
                ],
                &[
                    (10000, 1690),
                    (12500, 1280),
                    (15000, 980),
                    (17500, 770),
                    (20000, 600),
                    (25000, 400),
                    (30000, 260),
                    (35000, 180),
                    (40000, 130),
                ],
            ),
            tail(
                DAY,
                &[
                    (10000, 1780),
                    (12500, 1340),
                    (15000, 1030),
                    (17500, 780),
                    (20000, 590),
                    (25000, 370),
                    (30000, 210),
                    (35000, 130),
                    (40000, 80),
                ],
                &[
                    (10000, 1760),
                    (12500, 1340),
                    (15000, 1020),
                    (17500, 780),
                    (20000, 600),
                    (25000, 330),
                    (30000, 200),
                    (35000, 130),
                    (40000, 90),
                ],
            ),
            tail(
                7 * DAY,
                &[
                    (10000, 1770),
                    (12500, 1340),
                    (15000, 1000),
                    (17500, 740),
                    (20000, 600),
                    (25000, 370),
                    (30000, 220),
                    (35000, 140),
                    (40000, 100),
                ],
                &[
                    (10000, 1660),
                    (12500, 1230),
                    (15000, 900),
                    (17500, 660),
                    (20000, 520),
                    (25000, 330),
                    (30000, 230),
                    (35000, 150),
                    (40000, 100),
                ],
            ),
        ],
        expiries: vec![expiry(ExpiryKind::Daily), expiry(ExpiryKind::Weekly)],
    }
}

fn daily() -> BinaryExpiry {
    btc().expiry(ExpiryKind::Daily).cloned().expect("a daily")
}

fn weekly() -> BinaryExpiry {
    btc().expiry(ExpiryKind::Weekly).cloned().expect("a weekly")
}

/// A day's quote for `strike` of an index at 100,000 with the 30-day level at 50 vol points.
fn day_quote(strike: Fixed, life_ms: Millis) -> Result<BinaryQuote, QuoteRefusal> {
    quote(&btc(), &daily(), TICK_BPS, Fixed::from_int(100_000), strike, 5000, FRIDAY - life_ms, FRIDAY)
}

#[test]
fn an_at_the_money_bet_is_worth_half_with_the_base_spread_about_it() {
    let q = day_quote(Fixed::from_int(100_000), DAY).unwrap();
    assert_eq!(q.mid, f("0.5"));
    assert_eq!(q.spread, f("0.035"));
    assert_eq!((q.bid, q.ask), (f("0.482"), f("0.518")), "half the spread each way, rounded out to the tick");
}

#[test]
fn mid_never_rises_with_the_strike_and_the_quote_brackets_it() {
    for life in [5 * 60_000, HOUR, 6 * HOUR, DAY, 3 * DAY] {
        let mut last = Fixed::ONE;
        for step in -400..=400 {
            let strike = Fixed::from_int(100_000) + Fixed::from_int(25 * step);
            let Ok(q) = day_quote(strike, life) else { continue };
            assert!(q.mid <= last, "life {life} strike {strike}: {} after {last}", q.mid);
            assert!(q.bid <= q.mid && q.mid <= q.ask, "{q:?}");
            assert!(q.bid >= Fixed::from_bps(TICK_BPS) && q.ask <= Fixed::ONE - Fixed::from_bps(TICK_BPS));
            last = q.mid;
        }
    }
}

#[test]
fn spread_is_at_least_the_base_and_ask_less_bid_covers_it_where_unclamped() {
    for life in [30 * 60_000, HOUR, 5 * HOUR, DAY, 5 * DAY] {
        for step in -120..=120 {
            let strike = Fixed::from_int(100_000) + Fixed::from_int(100 * step);
            let Ok(q) = day_quote(strike, life) else { continue };
            assert!(q.spread >= f("0.035"), "{q:?}");
            let tick = Fixed::from_bps(TICK_BPS);
            if q.mid.raw() > q.spread.raw() && q.mid.raw() < Fixed::ONE.raw() - q.spread.raw() {
                assert!(q.ask - q.bid >= q.spread, "{q:?}");
                assert!(q.ask - q.bid < q.spread + tick + tick, "rounded out by under a tick each side: {q:?}");
            }
        }
    }
}

#[test]
fn bid_and_ask_are_ticks_rounded_in_the_stated_directions() {
    let tick = Fixed::from_bps(TICK_BPS).raw();
    for life in [HOUR, DAY, 4 * DAY] {
        for step in -60..=60 {
            let Ok(q) = day_quote(Fixed::from_int(100_000 + 50 * step), life) else { continue };
            assert_eq!(q.ask.raw() % tick, 0);
            assert_eq!(q.bid.raw() % tick, 0);
            let half = q.spread.raw() / 2;
            if q.mid.raw() > q.spread.raw() && q.mid.raw() < Fixed::ONE.raw() - q.spread.raw() {
                assert!(
                    q.ask.raw() >= q.mid.raw() + half && q.ask.raw() < q.mid.raw() + q.spread.raw() / 2 + 1 + tick,
                    "{q:?}"
                );
                assert!(
                    q.bid.raw() <= q.mid.raw() - half && q.bid.raw() > q.mid.raw() - q.spread.raw() / 2 - 1 - tick,
                    "{q:?}"
                );
            }
        }
    }
}

#[test]
fn the_ends_are_clamped_to_one_tick_in_from_zero_and_one() {
    let tick = Fixed::from_bps(TICK_BPS);
    // Far above the index the mid is the floor at the table's last distance, under half the spread: the bid clamps.
    let far = day_quote(Fixed::from_int(130_000), DAY).unwrap();
    assert!(far.mid.raw() * 2 < far.spread.raw(), "{far:?}");
    assert_eq!(far.bid, tick);
    assert!(far.ask > tick);
    // Far below it the mid is one less the floor and the ask clamps.
    let deep = day_quote(Fixed::from_int(75_000), DAY).unwrap();
    assert_eq!(deep.ask, Fixed::ONE - tick);
    assert!(deep.bid < deep.ask);
}

#[test]
fn a_strike_far_beyond_the_tables_takes_the_last_floor() {
    let q = day_quote(Fixed::from_int(10_000_000), DAY).unwrap();
    // The daily table's last up floor is 80 bps, above the 0 the normal gives.
    assert_eq!(q.mid, f("0.008"));
    let q = day_quote(Fixed::from_int(10), DAY).unwrap();
    assert_eq!(q.mid, f("0.991"), "one less the last down floor of 90 bps");
}

#[test]
fn inputs_outside_the_domain_are_refused() {
    let (b, e, s) = (btc(), daily(), Fixed::from_int(100_000));
    let ok = |spot, strike, level, now, expiry_ms| quote(&b, &e, TICK_BPS, spot, strike, level, now, expiry_ms);
    assert_eq!(ok(Fixed::ZERO, s, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(ok(s, Fixed::ZERO, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(ok(-s, s, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(ok(Fixed::MAX_INPUT + Fixed::ONE, s, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert!(ok(s, Fixed::from_raw(1), 5000, FRIDAY - DAY, FRIDAY).is_ok(), "a ratio of 10^14 is in range");
    assert_eq!(
        ok(Fixed::MAX_INPUT, Fixed::from_raw(1), 5000, FRIDAY - DAY, FRIDAY),
        Err(QuoteRefusal::Domain),
        "10^18 is not"
    );
    assert_eq!(ok(s, s, 0, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(ok(s, s, -5, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(ok(s, s, 100_000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain), "a level over 5 does not price");
    assert_eq!(ok(s, s, 5000, FRIDAY, FRIDAY), Err(QuoteRefusal::Domain), "expired");
    assert_eq!(ok(s, s, 5000, FRIDAY + 1, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(ok(s, s, 5000, FRIDAY - 500 * DAY, FRIDAY), Err(QuoteRefusal::Domain));
    assert_eq!(quote(&b, &e, 0, s, s, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain), "no tick");
    let mut broken = btc();
    broken.hour_factor_bps.pop();
    assert_eq!(quote(&broken, &e, TICK_BPS, s, s, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
    broken = btc();
    broken.vol_ratio_by_life_bps.clear();
    assert_eq!(quote(&broken, &e, TICK_BPS, s, s, 5000, FRIDAY - DAY, FRIDAY), Err(QuoteRefusal::Domain));
}

#[test]
fn a_spread_over_the_maximum_is_refused_and_the_lag_widens_it_in_the_last_minutes() {
    let at_the_money = |life| day_quote(Fixed::from_int(100_000), life);
    assert_eq!(at_the_money(60_000), Err(QuoteRefusal::SpreadTooWide));
    assert!(at_the_money(DAY).unwrap().spread == f("0.035"));
    let near = at_the_money(20 * 60_000).unwrap();
    assert!(near.spread > f("0.035") && near.spread < f("0.2"), "the lag term, not the base: {near:?}");
    let mut loose = daily();
    loose.max_spread_bps = 20_000;
    let q = quote(
        &btc(),
        &loose,
        TICK_BPS,
        Fixed::from_int(100_000),
        Fixed::from_int(100_000),
        5000,
        FRIDAY - 60_000,
        FRIDAY,
    )
    .unwrap();
    assert!(q.spread > f("0.2"));
}

#[test]
fn a_longer_life_has_a_wider_deviation_and_a_pricing_nearer_half() {
    let k = Fixed::from_int(101_000);
    let (short, long) = (day_quote(k, 3 * HOUR).unwrap(), day_quote(k, 3 * DAY).unwrap());
    assert!(short.mid < long.mid && long.mid < f("0.5"));
}

#[test]
fn the_ratio_runs_straight_in_the_log_of_the_life_and_holds_at_the_ends() {
    let knots = btc().vol_ratio_by_life_bps;
    let at = |life| maths::ratio_q(&knots, life).unwrap();
    assert_eq!(at(HOUR / 2), 5843 * 100_000_000_000_000);
    assert_eq!(at(HOUR), 5843 * 100_000_000_000_000);
    assert_eq!(at(DAY), 6626 * 100_000_000_000_000);
    assert_eq!(at(30 * DAY), 7254 * 100_000_000_000_000);
    // The geometric midpoint of an hour and a day is the arithmetic midpoint of their ratios.
    let mid = at(((HOUR as f64) * (DAY as f64)).sqrt() as Millis);
    let want = (5843 + 6626) * 50_000_000_000_000;
    assert!((mid - want).abs() < 200_000_000_000, "{mid} against {want}");
}

#[test]
fn a_whole_days_hours_have_a_factor_of_one() {
    let factors = btc().hour_factor_bps;
    let one = maths::remaining_factor_q(&factors, FRIDAY - DAY, FRIDAY).unwrap();
    assert_eq!(one, 1_000_000_000_000_000_000);
    // The last hour before 08:00 UTC is hour 7, whose factor is 8421 bps over the day's root mean square.
    let last = maths::remaining_factor_q(&factors, FRIDAY - HOUR / 2, FRIDAY).unwrap();
    let rms = (factors.iter().map(|f| (*f as f64).powi(2)).sum::<f64>() / 24.0).sqrt();
    assert!((last as f64 / 1e18 - 8421.0 / rms).abs() < 1e-15);
}

fn assert_ladder_shape(l: &Ladder, spot: Fixed, offset: Fixed) {
    assert!(l.strikes.windows(2).all(|w| w[0] < w[1]), "ascending and unique");
    assert!(
        l.strikes.iter().all(|k| k.is_positive() && (k.raw() - offset.raw()).rem_euclid(l.step.raw()) == 0),
        "on the grid"
    );
    let below = l.strikes.iter().filter(|k| **k <= spot).count();
    let above = l.strikes.len() - below;
    if l.strikes[0] > l.step {
        assert!(below.abs_diff(above) <= 1, "{below} below and {above} above: symmetric within a rung");
    }
}

#[test]
fn a_daily_step_is_the_nearest_round_number_to_half_a_deviation() {
    let e = daily();
    let step = |dev: &str, spot: i64| daily_step(&e, f(dev), Fixed::from_int(spot)).unwrap();
    // Half of 0.0412 of 100,000 is 2,060: nearest 2,000 (in the log, 2,000 and 2,500).
    assert_eq!(step("0.0412", 100_000), Fixed::from_int(2000));
    assert_eq!(step("0.05", 100_000), Fixed::from_int(2500));
    assert_eq!(step("0.0605", 100_000), Fixed::from_int(2500), "3,025 is nearer 2,500 than 5,000");
    assert_eq!(step("0.08", 100_000), Fixed::from_int(5000));
    assert_eq!(step("0.02", 3_000), Fixed::from_int(25));
    assert_eq!(step("0.04", 12), f("0.25"), "0.24 is nearer 0.25 than 0.2 in the log");
    // Round numbers move by powers of ten.
    assert_eq!(step("0.04", 1_000_000), Fixed::from_int(20_000));
}

#[test]
fn a_daily_tie_takes_the_smaller_round_number() {
    let e = daily();
    // 2.5 and 5 are equally far (in the log) from sqrt(12.5) = 3.5355339059: half a deviation of 1000 at 0.00707106...
    let spot = Fixed::from_int(1000);
    let (below, above) = (f("0.007071067"), f("0.007071068"));
    assert_eq!(daily_step(&e, below, spot).unwrap(), f("2.5"));
    assert_eq!(daily_step(&e, above, spot).unwrap(), Fixed::from_int(5));
}

#[test]
fn a_weekly_step_is_the_whole_number_of_daily_steps_nearest_its_round_number() {
    let (d, w) = (daily(), weekly());
    let spot = Fixed::from_int(100_000);
    let step = |dev: &str, daily_step: i64| weekly_step(&d, &w, f(dev), spot, Fixed::from_int(daily_step)).unwrap();
    // A weekly deviation of 0.1 asks for 5,000. Against daily steps of 2,000: 4,000 and 6,000 are 24e6 under and 25e6 within
    // 5,000 squared, so 6,000 is nearer in the log.
    assert_eq!(step("0.1", 2000), Fixed::from_int(6000));
    assert_eq!(step("0.1", 2500), Fixed::from_int(5000));
    assert_eq!(step("0.1", 1000), Fixed::from_int(5000));
    // Below one daily step the weekly takes one.
    assert_eq!(step("0.02", 5000), Fixed::from_int(5000));
    // Past the round numbers' progression it is still a multiple: 10,000's nearest multiple of 3,000 is 9,000.
    assert_eq!(step("0.2", 3000), Fixed::from_int(9000));
}

#[test]
fn equal_log_distance_is_no_further_either_way() {
    // 4 and 9 are as far from 6 (in the log) as each other, and 6 is nearer than either of 3 and 9.
    assert!(ladder::no_further(9, 4, 6) && ladder::no_further(4, 9, 6));
    assert!(ladder::no_further(6, 9, 5) && !ladder::no_further(9, 6, 5));
    assert!(!ladder::no_further(4, 9, 7) && ladder::no_further(9, 4, 7));
}

#[test]
fn ladders_are_on_their_grids_sorted_unique_and_symmetric_about_the_spot() {
    let (d, w) = (daily(), weekly());
    for spot in ["105000.5", "98765.432", "60000", "12.34", "3100", "0.8"] {
        let spot = f(spot);
        for dev in ["0.02", "0.0412", "0.07"] {
            let daily_dev = f(dev);
            let ladder = daily_ladder(&d, daily_dev, spot).unwrap();
            assert_ladder_shape(&ladder, spot, Fixed::ZERO);
            let week = weekly_ladder(&d, &w, daily_dev + daily_dev, spot, ladder.step).unwrap();
            let offset = ladder.step.mul_div(Fixed::from_bps(5000), Fixed::ONE, crate::fixed::Rounding::Down);
            assert_ladder_shape(&week, spot, offset);
            assert_eq!(week.step.raw() % ladder.step.raw(), 0, "a whole number of daily steps");
            assert!(week.strikes.iter().all(|k| !ladder.strikes.contains(k)), "a weekly strike is on no daily rung");
        }
    }
}

#[test]
fn a_ladder_covers_the_half_length_in_deviations_either_way() {
    let (d, spot) = (daily(), Fixed::from_int(100_000));
    let dev = f("0.0412");
    let ladder = daily_ladder(&d, dev, spot).unwrap();
    let reach = (dev.raw() as f64 / 1e9) * 2.5;
    let top = *ladder.strikes.last().unwrap();
    let bottom = ladder.strikes[0];
    assert!((top.raw() as f64 / spot.raw() as f64).ln() >= reach, "the top rung is past 2.5 deviations");
    assert!((bottom.raw() as f64 / spot.raw() as f64).ln() <= -reach);
}

#[test]
fn ladders_refuse_what_they_cannot_size() {
    let d = daily();
    let spot = Fixed::from_int(100_000);
    assert_eq!(daily_step(&d, Fixed::ZERO, spot), Err(LadderRefusal::Domain));
    assert_eq!(daily_step(&d, f("0.04"), Fixed::ZERO), Err(LadderRefusal::Domain));
    let mut none = daily();
    none.strike_steps_tenths.clear();
    assert_eq!(daily_step(&none, f("0.04"), spot), Err(LadderRefusal::Domain));
    assert_eq!(weekly_step(&d, &weekly(), f("0.1"), spot, Fixed::ZERO), Err(LadderRefusal::Domain));
    let mut narrow = daily();
    narrow.strike_steps_tenths = vec![10];
    assert_eq!(rungs_each_side(&narrow, f("0.5"), spot, f("0.001")), Err(LadderRefusal::TooManyRungs));
    assert_eq!(listing_deviation(&btc(), 0, FRIDAY - DAY, FRIDAY), Err(LadderRefusal::Domain));
}

#[test]
fn the_listing_deviation_is_the_level_over_the_life() {
    // A day at 50 vol points: 0.5 * 0.6626 * the hours' factor (about 1) * sqrt(1 / 365).
    let dev = listing_deviation(&btc(), 5000, FRIDAY - DAY, FRIDAY).unwrap();
    let want = 0.5 * 0.6626 * (1.0f64 / 365.0).sqrt();
    assert!((dev.raw() as f64 / 1e9 - want).abs() < 2e-9, "{dev}");
}
