//! Binary options' quote and strike ladders against the committed known answers
//! (`tests/vectors/binary_maths.json`, written by `scripts/binary-vectors.py`: the calibration study's model in
//! mpmath at 60 digits, on BTC-USD's and ETH-USD's proposed parameters).
//!
//! The tolerances, in `Fixed` units (10^-9) unless stated:
//! - the mid is within `MID_UNITS` of the exact value (half a unit of rounding and the wide scale's error; the vectors
//!   hold it at 0);
//! - the spread, rounded up to a unit, is within `SPREAD_UNITS` of the exact one rounded the same way;
//! - the ask and bid are the exact mid plus or less half the exact spread, rounded to the tick in the stated direction:
//!   equal to the reference's, except where the exact value is within `EDGE_UNITS` of a tick boundary, where the one
//!   tick the other way is allowed;
//! - the strike step is exactly the reference's, as are the strikes (cases whose step or rung count sits within rounding
//!   noise of a tie are not in the file); a listing deviation is within `DEVIATION_UNITS`.

use engine_core::Fixed;
use engine_core::binary::{
    BinaryUnderlying, ExpiryKind, QuoteRefusal, daily_ladder, daily_step, listing_deviation, quote, weekly_ladder,
};
use serde_json::Value;

const MID_UNITS: i128 = 1;
const SPREAD_UNITS: i128 = 1;
const EDGE_UNITS: i128 = 4;
const DEVIATION_UNITS: i128 = 2;
const WIDE_PER_UNIT: i128 = 1_000_000_000;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/binary_maths.json")).expect("the vectors parse")
}

fn int(v: &Value) -> i128 {
    v.as_str().expect("an integer string").parse().expect("an integer")
}

fn underlying(doc: &Value, name: &str) -> BinaryUnderlying {
    serde_json::from_value(doc["underlyings"][name].clone()).expect("the proposal's parameters")
}

/// A wide answer as `Fixed` units, rounded to nearest.
fn units(v: &Value) -> i128 {
    (int(v) + WIDE_PER_UNIT / 2).div_euclid(WIDE_PER_UNIT)
}

#[test]
fn quotes_match_the_reference_within_the_stated_rounding() {
    let doc = vectors();
    let tick_bps = doc["price_tick_bps"].as_i64().unwrap();
    let tick = i128::from(tick_bps) * 100_000;
    let (mut worst_mid, mut worst_spread, mut checked, mut refused, mut edges) = (0, 0, 0, 0, 0);
    for case in doc["quotes"].as_array().unwrap() {
        let u = underlying(&doc, case["underlying"].as_str().unwrap());
        let kind = match case["kind"].as_str().unwrap() {
            "daily" => ExpiryKind::Daily,
            _ => ExpiryKind::Weekly,
        };
        let e = u.expiry(kind).unwrap();
        let got = quote(
            &u,
            e,
            tick_bps,
            Fixed::from_raw(int(&case["spot"])),
            Fixed::from_raw(int(&case["strike"])),
            case["level_bps"].as_i64().unwrap(),
            case["now_ms"].as_i64().unwrap(),
            case["expiry_ms"].as_i64().unwrap(),
        );
        if let Some(refusal) = case.get("refusal") {
            let want = if refusal == "domain" { QuoteRefusal::Domain } else { QuoteRefusal::SpreadTooWide };
            assert_eq!(got, Err(want), "{case}");
            refused += 1;
            continue;
        }
        let q = got.unwrap_or_else(|r| panic!("{r:?} for {case}"));
        let (mid, spread) = (units(&case["mid"]), (int(&case["spread"]) + WIDE_PER_UNIT - 1).div_euclid(WIDE_PER_UNIT));
        worst_mid = worst_mid.max((q.mid.raw() - mid).abs());
        worst_spread = worst_spread.max((q.spread.raw() - spread).abs());
        assert!((q.mid.raw() - mid).abs() <= MID_UNITS, "mid {} against {mid}: {case}", q.mid.raw());
        assert!((q.spread.raw() - spread).abs() <= SPREAD_UNITS, "spread {} against {spread}: {case}", q.spread.raw());
        for (got, want, exact, up) in [
            (q.ask.raw(), units(&case["ask"]), units(&case["ask_exact"]), true),
            (q.bid.raw(), units(&case["bid"]), units(&case["bid_exact"]), false),
        ] {
            let to_edge = exact.rem_euclid(tick).min(tick - exact.rem_euclid(tick));
            let clamped = want == tick || want == 1_000_000_000 - tick;
            if to_edge > EDGE_UNITS || clamped {
                assert_eq!(got, want, "{} {case}", if up { "ask" } else { "bid" });
            } else {
                edges += 1;
                assert!((got - want).abs() <= tick, "{} {got} against {want}: {case}", if up { "ask" } else { "bid" });
            }
        }
        checked += 1;
    }
    assert!(checked > 900 && refused > 40, "{checked} quotes and {refused} refusals");
    println!(
        "{checked} quotes, {refused} refusals, {edges} tick edges; worst mid {worst_mid} units, worst spread {worst_spread}"
    );
}

#[test]
fn the_vectors_reach_every_part_of_the_quote() {
    let doc = vectors();
    let quotes = doc["quotes"].as_array().unwrap();
    let priced = || quotes.iter().filter(|c| c.get("mid").is_some());
    let mid = |c: &Value| units(&c["mid"]);
    assert!(priced().any(|c| mid(c) < 20_000_000), "deep out of the money, on the floors");
    assert!(priced().any(|c| mid(c) > 980_000_000), "deep in the money");
    assert!(priced().any(|c| (mid(c) - 500_000_000).abs() < 5_000_000), "at the money");
    assert!(priced().any(|c| units(&c["spread"]) > 40_000_000), "a lag term wider than the base");
    assert!(
        priced().any(|c| units(&c["ask"]) == 999_000_000) && priced().any(|c| units(&c["bid"]) == 1_000_000),
        "both clamps"
    );
    let lives: Vec<i64> =
        quotes.iter().map(|c| c["expiry_ms"].as_i64().unwrap() - c["now_ms"].as_i64().unwrap()).collect();
    assert!(lives.iter().any(|l| *l <= 60_000) && lives.iter().any(|l| *l >= 7 * 86_400_000));
    assert!(
        quotes.iter().any(|c| c["underlying"] == "ETH") && quotes.iter().any(|c| c["refusal"] == "spread_too_wide")
    );
}

#[test]
fn ladders_match_the_reference() {
    let doc = vectors();
    let ladders = doc["ladders"].as_array().unwrap();
    assert!(ladders.len() > 60);
    for case in ladders {
        let u = underlying(&doc, case["underlying"].as_str().unwrap());
        let (daily, weekly) = (u.expiry(ExpiryKind::Daily).unwrap(), u.expiry(ExpiryKind::Weekly).unwrap());
        let spot = Fixed::from_raw(int(&case["spot"]));
        let (level, listing, friday) = (
            case["level_bps"].as_i64().unwrap(),
            case["listing_ms"].as_i64().unwrap(),
            case["weekly_expiry_ms"].as_i64().unwrap(),
        );
        let d_dev = listing_deviation(&u, level, listing, listing + 86_400_000).unwrap();
        let w_dev = listing_deviation(&u, level, listing, friday).unwrap();
        for (got, want) in [(d_dev, "daily_deviation"), (w_dev, "weekly_deviation")] {
            assert!((got.raw() - units(&case[want])).abs() <= DEVIATION_UNITS, "{want} {got}: {case}");
        }
        let d = daily_ladder(daily, d_dev, spot).unwrap();
        assert_eq!(d.step.raw(), int(&case["daily_step"]), "{case}");
        assert_eq!(d.step, daily_step(daily, d_dev, spot).unwrap());
        let strikes =
            |l: &engine_core::binary::Ladder| l.strikes.iter().map(|k| k.raw().to_string()).collect::<Vec<_>>();
        let want = |key: &str| {
            case[key].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(strikes(&d), want("daily_strikes"), "{case}");
        let w = weekly_ladder(daily, weekly, w_dev, spot, d.step).unwrap();
        assert_eq!(w.step.raw(), int(&case["weekly_step"]), "{case}");
        assert_eq!(strikes(&w), want("weekly_strikes"), "{case}");
    }
}
