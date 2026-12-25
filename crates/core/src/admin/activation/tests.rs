use super::*;

/// A walk that reads the launch bands `V52`'s activation writes, reached by a continuation that skipped that walk, is
/// refused while the market it takes next has none, and admitted once that market has them, whatever the rest have.
#[test]
fn a_walk_reading_launch_bands_is_admitted_only_while_its_next_market_has_them() {
    let mut engine = Engine { protocol_version: ProtocolVersion::V51, ..Engine::default() };
    for id in [1, 2] {
        engine.markets.insert(id, crate::engine::MarketState::new(spec(id)));
    }
    let at = |step, after: Option<MarketId>, from| Migration {
        from,
        to: ProtocolVersion::V97,
        step,
        member: after.map(Member::Market),
        carried: Carried::default(),
    };
    let admits = |engine: &Engine, after| {
        [MigrationStep::PriceRuleBounds, MigrationStep::GuaranteedStops]
            .map(|step| engine.admits_migration(&at(step, after, ProtocolVersion::V51)))
    };
    assert!(engine.admits_migration(&at(MigrationStep::LaunchBands, None, ProtocolVersion::V51)));
    assert_eq!((admits(&engine, None), admits(&engine, Some(1))), ([false; 2], [false; 2]));
    let bands = |engine: &Engine, id: MarketId| engine.launch_of(&engine.markets[&id].spec);
    let first = bands(&engine, 1);
    engine.operator_bounds.launch_bands.insert(1, first);
    assert_eq!((admits(&engine, None), admits(&engine, Some(1))), ([true; 2], [false; 2]));
    let second = bands(&engine, 2);
    engine.operator_bounds.launch_bands.insert(2, second);
    assert_eq!((admits(&engine, Some(1)), admits(&engine, Some(2))), ([true; 2], [true; 2]));
    let other = at(MigrationStep::GuaranteedStops, None, ProtocolVersion::V50);
    assert!(!engine.admits_migration(&other), "another version than the one in force");
}

#[test]
fn each_step_sits_at_its_discriminant_and_the_tail_is_last() {
    MigrationStep::ORDER.iter().enumerate().for_each(|(at, step)| assert_eq!(*step as usize, at));
    assert_eq!(MigrationStep::SessionsRefresh.next(), Some(MigrationStep::Tail));
    assert_eq!(MigrationStep::Tail.next(), None);
}

// ── Helpers ──

/// A crypto listing at `id`.
fn spec(id: MarketId) -> crate::market::MarketSpec {
    serde_json::from_value(serde_json::json!({
        "id": id, "symbol": format!("M{id}"), "asset_class": "crypto", "schedule": { "kind": "always_open" },
        "margin_tiers": [{ "bps": 1_000 }], "spread_tiers": [{ "bps": 0 }],
        "price_rules": { "max_age_ms": 1_000, "max_divergence_bps": 50, "min_sources": 2 },
        "max_slippage_bps": 20, "house_cap_bps": 5_000,
        "financing": { "benchmark": "SOFR", "markup_bps": 0, "day_basis": 365 },
    }))
    .expect("a valid listing")
}
