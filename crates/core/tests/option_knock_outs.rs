//! Option series beside knock-out markets, from `V104`: the two kinds are exclusive, neither takes a derived market
//! for its underlying, and a market that carries both kinds of dependent keeps pricing and marking each from the
//! one index.

mod common;

use chrono::{TimeZone, Utc};
use common::knock_out::{BEAR, BULL, funded_at, knock_out_of};
use common::{BTC, Harness, f};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::knock_out::KnockOutDirection;
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::options::{OptionConfig, OptionKind, OptionSpec, SurfaceChange};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;

const SERIES: MarketId = 200;
const DAY_MS: i64 = 86_400_000;

fn bounds() -> OptionConfig {
    OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 10,
    }
}

/// The knock-out harness with the option bounds named and `V104` activated: BTC-USD with its bull and bear.
fn launched() -> Harness {
    let (mut h, _) = funded_at(ProtocolVersion::V103);
    let params = engine_core::params::ProtocolParams { options: Some(bounds()), ..h.engine.params().unwrap().clone() };
    h.operator_admin(AdminCommand::SetParams(params));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V104 });
    h
}

/// A call on `underlying`, struck at 110,000, expiring in a week, as a plain BTC-USD listing otherwise.
fn call_on(h: &Harness, underlying: MarketId) -> MarketSpec {
    let base = h.engine.markets()[&BTC].spec.clone();
    MarketSpec {
        id: SERIES,
        symbol: "BTC-CALL".into(),
        guaranteed_stop: None,
        option: Some(OptionSpec {
            underlying,
            kind: OptionKind::Call,
            strike: f("110000"),
            expiry: Utc.timestamp_millis_opt(h.ts + 7 * DAY_MS).unwrap(),
        }),
        ..base
    }
}

fn refused(events: &[Event], reason: &str) {
    assert!(
        events.iter().any(|e| matches!(e, Event::AdminRejected { reason: r } if r.contains(reason))),
        "wanted a refusal naming {reason:?}: {events:?}"
    );
}

#[test]
fn an_option_series_is_never_on_a_knock_out_market() {
    let mut h = launched();
    let events = h.operate(AdminCommand::UpsertMarket(call_on(&h, BULL)));
    refused(&events, "neither an option series nor a knock-out market");
    assert!(h.operate(AdminCommand::UpsertMarket(call_on(&h, BTC))).contains(&Event::AdminApplied));
}

#[test]
fn a_knock_out_market_is_never_on_an_option_series() {
    let mut h = launched();
    assert!(h.operate(AdminCommand::UpsertMarket(call_on(&h, BTC))).contains(&Event::AdminApplied));
    let series = h.engine.markets()[&SERIES].spec.clone();
    let bull = MarketSpec { option: None, ..knock_out_of(&series, 201, "CALL-BULL", KnockOutDirection::Bull) };
    // Its close-spread ceiling is adopted a notice ahead, as any listing's is.
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&BTC];
    h.operator_admin(AdminCommand::AdoptCloseSpreadCeiling {
        market: 201,
        max_close_spread_bps: ceiling,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(bull.clone()),
    });
    h.advance(NOTICE_MS + 1);
    refused(&h.operate(AdminCommand::UpsertMarket(bull)), "neither a knock-out market nor an option series");
}

#[test]
fn a_market_is_not_both_an_option_series_and_a_knock_out_and_a_series_offers_no_guaranteed_stop() {
    let mut h = launched();
    let both = MarketSpec {
        knock_out: Some(engine_core::knock_out::KnockOutSpec { direction: KnockOutDirection::Bull, underlying: BTC }),
        ..call_on(&h, BTC)
    };
    refused(&h.operate(AdminCommand::UpsertMarket(both)), "neither a knock-out market nor one that offers guaranteed");
    let stops = MarketSpec { guaranteed_stop: h.engine.markets()[&BTC].spec.guaranteed_stop, ..call_on(&h, BTC) };
    refused(&h.operate(AdminCommand::UpsertMarket(stops)), "neither a knock-out market nor one that offers guaranteed");
}

#[test]
fn a_call_and_the_knock_outs_of_one_underlying_are_each_marked_from_its_index() {
    let mut h = launched();
    assert!(h.operate(AdminCommand::UpsertMarket(call_on(&h, BTC))).contains(&Event::AdminApplied));
    let expiry = Utc.timestamp_millis_opt(h.ts + 7 * DAY_MS).unwrap();
    let surface = SurfaceChange { underlying: BTC, expiry, level: f("0.6"), skew: f("0"), curvature: f("0") };
    assert!(h.operate(AdminCommand::SetOptionSurface(surface)).contains(&Event::AdminApplied));
    h.advance(1_000);
    h.price(BTC, "101000");
    let marks = |h: &Harness| [BTC, BULL, BEAR, SERIES].map(|id| h.engine.markets()[&id].mark);
    let [btc, bull, bear, call] = marks(&h);
    assert_eq!((bull, bear), (btc, btc), "a knock-out market is marked at its underlying's index");
    let call = call.expect("a priced call is marked");
    assert!(call > f("0") && call < f("101000"), "{call}");
    assert!(!h.engine.markets()[&SERIES].open, "a series is never open");
    assert!(h.engine.markets()[&BULL].open && h.engine.markets()[&BEAR].open);
    h.advance(1_000);
    h.price(BTC, "103000");
    let [_, _, _, later] = marks(&h);
    assert!(later > Some(call), "a call is worth more at a higher index: {later:?} against {call}");
}
