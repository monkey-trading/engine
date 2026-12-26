use super::*;

/// A migration whose walks still to run read the launch bands `V52`'s activation writes, `V76`'s price rule bounds and
/// `V97`'s guaranteed stops, is admitted only while every market they take has them or `V52`'s walk still to run
/// writes them first, so a continuation that skipped that walk, or part of it, is refused before a unit reads a market
/// with none.
#[test]
fn a_migration_is_admitted_only_while_every_market_its_walks_read_the_launch_bands_of_has_them() {
    use MigrationStep as S;
    let mut engine = Engine { protocol_version: ProtocolVersion::V51, ..Engine::default() };
    for id in [1, 2] {
        engine.markets.insert(id, crate::engine::MarketState::new(spec(id)));
    }
    let admitted = |engine: &Engine, step, after: Option<MarketId>, to| {
        let member = after.map(Member::Market);
        let migration = Migration { from: engine.protocol_version, to, step, member, carried: Carried::default() };
        engine.admits_migration(&migration)
    };
    let (v76, v97) = (ProtocolVersion::V76, ProtocolVersion::V97);
    // With no launch bands, `V52`'s walk writes every market's it has still to take.
    assert!(admitted(&engine, S::LaunchBands, None, v97));
    assert!(!admitted(&engine, S::LaunchBands, Some(1), v97), "market 1 taken, its bands not written");
    assert!(!admitted(&engine, S::WeekendCloses, Some(2), v76), "V52's walk skipped");
    assert!(!admitted(&engine, S::PriceRuleBounds, Some(1), v76), "market 2 still to take");
    let bands = |engine: &Engine, id: MarketId| engine.launch_of(&engine.markets[&id].spec);
    let first = bands(&engine, 1);
    engine.operator_bounds.launch_bands.insert(1, first);
    assert!(admitted(&engine, S::LaunchBands, Some(1), v97), "market 2's written next");
    assert!(!admitted(&engine, S::WeekendCloses, Some(2), v97), "market 2 has none");
    assert!(!admitted(&engine, S::GuaranteedStops, Some(1), v97), "market 2 still to take");
    assert!(admitted(&engine, S::GuaranteedStops, Some(2), v97), "no market left to take");
    assert!(admitted(&engine, S::WeekendCloses, Some(2), ProtocolVersion::V75), "no walk reads them");
    let second = bands(&engine, 2);
    engine.operator_bounds.launch_bands.insert(2, second);
    assert!(admitted(&engine, S::WeekendCloses, Some(2), v97));
    assert!(admitted(&engine, S::PriceRuleBounds, None, v97));
    // An activation from after `V52` writes none, so every market a later walk reads needs its own.
    engine.protocol_version = ProtocolVersion::V55;
    engine.operator_bounds.launch_bands.remove(&2);
    assert!(!admitted(&engine, S::WeekendCloses, Some(1), v76), "market 2 has none");
    let other = Migration {
        from: ProtocolVersion::V50,
        to: v97,
        step: S::GuaranteedStops,
        member: None,
        carried: Carried::default(),
    };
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
