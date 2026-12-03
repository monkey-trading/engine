//! The launch guaranteed-stop values (#1508, from #636's study): every market names its spec in full, none is
//! left as a placeholder, each asset class has one pair of stress multiples, and every value is in the ranges
//! the engine holds it to.

use std::collections::BTreeMap;
use std::fs;

use engine_core::guaranteed_stop::StressMultiples;
use engine_core::types::AssetClass;

use crate::{PRODUCTION_GENESIS, production_genesis};

/// The total cap on guaranteed stops, in bps of the house's total cap: the study's measured total in the
/// engine's measure (#1508).
const TOTAL_CAP_BPS: i64 = 324;

#[test]
fn no_guaranteed_stop_value_is_left_as_a_placeholder() {
    let text = fs::read_to_string(PRODUCTION_GENESIS).unwrap();
    for line in text.lines().filter(|line| line.contains("guaranteed_stop")) {
        assert!(!line.contains("OWNER") && !line.contains("REPLACE"), "{line}");
    }
}

#[test]
fn every_market_names_its_guaranteed_stop_spec_in_range_with_its_distances_and_multiples() {
    let genesis = production_genesis("guaranteed-specs");
    assert_eq!(genesis.params.guaranteed_stop_total_cap_bps, TOTAL_CAP_BPS);
    let headroom = genesis.params.guaranteed_stop_headroom_bps();
    assert!(TOTAL_CAP_BPS <= headroom);
    for market in &genesis.markets {
        let symbol = &market.symbol;
        let spec = market.guaranteed_stop.unwrap_or_else(|| panic!("{symbol} names no guaranteed-stop spec"));
        spec.validate().unwrap_or_else(|e| panic!("{symbol}: {e}"));
        let max = spec.max_distance_bps.unwrap_or_else(|| panic!("{symbol} names no maximum distance"));
        assert!(spec.stress_multiples.is_some(), "{symbol} names no stress multiples");
        let slope = spec.premium_slope_milli.unwrap_or_else(|| panic!("{symbol} names no premium slope"));
        // The rate at the maximum distance stays within the premium ceiling.
        let at_max = spec.premium_tenth_bps + (slope * (max - spec.min_distance_bps) + 999) / 1_000;
        assert!(at_max <= engine_core::guaranteed_stop::MAX_PREMIUM_TENTH_BPS, "{symbol}");
        // A stop is offered at a distance the ordinary minimum level distance allows, the cap fits the
        // headroom below stress level 1, and the maximum distance is no nearer than the minimum.
        assert!(spec.min_distance_bps >= market.min_level_distance_bps.unwrap(), "{symbol}");
        assert!(max >= spec.min_distance_bps, "{symbol}");
        assert!(spec.cap_bps <= headroom, "{symbol}");
    }
}

#[test]
fn every_asset_class_widens_the_minimum_distance_by_one_pair_of_multiples() {
    let genesis = production_genesis("guaranteed-multiples");
    let mut by_class: BTreeMap<String, Vec<StressMultiples>> = BTreeMap::new();
    for market in &genesis.markets {
        let multiples = market.guaranteed_stop.and_then(|spec| spec.stress_multiples).unwrap();
        by_class.entry(format!("{:?}", market.asset_class)).or_default().push(multiples);
    }
    let pair = |level_1_bps, level_2_bps| StressMultiples { level_1_bps, level_2_bps };
    // The study's multiples of the minimum distance at stress levels 1 and 2: crypto 7 and 15 times, FX and
    // shares 2 and 2.5, indices 15 and 15, commodities 10 and 10.
    let expected = [
        (AssetClass::Crypto, pair(70_000, 150_000)),
        (AssetClass::Fx, pair(20_000, 25_000)),
        (AssetClass::Index, pair(150_000, 150_000)),
        (AssetClass::Commodity, pair(100_000, 100_000)),
        (AssetClass::Equity, pair(20_000, 25_000)),
    ];
    assert_eq!(by_class.len(), expected.len(), "{by_class:?}");
    for (class, multiples) in expected {
        let held = &by_class[&format!("{class:?}")];
        assert!(held.iter().all(|m| *m == multiples), "{class:?}: {held:?}");
    }
}
