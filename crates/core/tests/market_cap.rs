//! The market cap from `V113`, through `Engine::apply`: a listing that would take the markets that are not binary
//! strikes past `MAX_LISTED_MARKETS` is refused whatever lists it, markets listed before it stay, and the engine's
//! own binary ladders list on at the cap.

mod common;

use common::close_spread::ceilings;
use common::guaranteed::{SPEC, TOTAL_CAP_BPS};
use common::knock_out::knock_out_of;
use common::spreads::tenths;
use common::{BTC, CHAIN_ID, Harness, VAULT, f, market, params};
use engine_core::auth::ClientAuth;
use engine_core::binary::{BinaryParams, VolChange};
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::knock_out::KnockOutDirection;
use engine_core::market::{MAX_LISTED_MARKETS, MarketSpec};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::options::{OptionConfig, OptionKind, OptionSpec};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::{AssetClass, MarketId};

/// The first filler market's id, with the next ones counting up from it.
const FILL: MarketId = 1_000;
// The ids the tests list at the cap, each with a ceiling adopted at genesis.
/// The id of a market listed after the others.
const NEW: MarketId = 4_000;
const BULL: MarketId = 2_000;
const BEAR: MarketId = 2_001;
const CALL: MarketId = 3_000;
const PUT: MarketId = 3_001;

fn bounds() -> OptionConfig {
    OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 3,
    }
}

/// A BTC-USD copy under `id` with the launch markets' fields, naming its sources where a first listing does.
fn filler(h: &Harness, id: MarketId) -> MarketSpec {
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&BTC];
    let spec = MarketSpec {
        spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
        markout_floor_bps: Some(f("1")),
        min_level_distance_bps: Some(ceiling),
        ..market(id, &format!("FILL-{id}"), AssetClass::Crypto, Schedule::AlwaysOpen, 1_000)
    };
    common::genesis::sourced(spec, h.engine.protocol_version())
}

/// A harness at `LATEST` with `listed` markets that are not binary strikes, BTC-USD offering guaranteed stops as a
/// knock-out's underlying must and the parameters naming option and binary bounds. The markets list at `first`, from
/// which the harness activates `LATEST`.
fn harness(listed: usize, first: ProtocolVersion) -> Harness {
    let mut h = Harness::v8(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    let mut registry = ceilings();
    let ceiling = registry.iter().find(|c| c.market == BTC).expect("BTC has a ceiling").max_close_spread_bps;
    let ids = (0..300).map(|n| FILL + n).chain([BULL, BEAR, CALL, PUT, NEW, NEW + 1]);
    registry.extend(ids.map(|market| CloseSpreadCeiling { market, max_close_spread_bps: ceiling }));
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: registry }));
    let mut parameters = params();
    parameters.guaranteed_stop_total_cap_bps = TOTAL_CAP_BPS;
    h.operator_admin(AdminCommand::SetParams(parameters));
    let mut btc = market(BTC, "BTC-USD", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
    btc.guaranteed_stop = Some(SPEC);
    h.operator_admin(AdminCommand::UpsertMarket(btc));
    h.admin(AdminCommand::ActivateProtocol { version: first });
    let binaries: BinaryParams = common::binaries::params();
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        options: Some(bounds()),
        binaries: Some(Box::new(binaries.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams {
        options: Some(bounds()),
        binaries: Some(binaries).into(),
        ..h.engine.params().unwrap().clone()
    };
    h.operator_admin(AdminCommand::SetParams(named));
    for n in 0..300 {
        if h.engine.markets().len() >= listed {
            break;
        }
        let spec = filler(&h, FILL + n);
        h.operator_admin(AdminCommand::UpsertMarket(spec));
    }
    assert_eq!(h.engine.markets().len(), listed);
    if first != ProtocolVersion::LATEST {
        h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    }
    h.price(BTC, "100000");
    h
}

fn upsert(h: &mut Harness, spec: MarketSpec) -> Vec<Event> {
    h.operate(AdminCommand::UpsertMarket(spec))
}

fn applied(events: &[Event]) {
    assert!(events.contains(&Event::AdminApplied), "wanted the listing applied: {events:?}");
}

fn refused_at_the_cap(events: &[Event]) {
    let reason = format!("at most {MAX_LISTED_MARKETS} markets other than binary strikes");
    assert!(
        events.iter().any(|e| matches!(e, Event::AdminRejected { reason: r } if r.contains(&reason))),
        "wanted the cap's refusal: {events:?}"
    );
}

fn series(h: &Harness, id: MarketId, kind: OptionKind) -> MarketSpec {
    let expiry = chrono::DateTime::from_timestamp_millis(h.ts + 30 * 86_400_000).unwrap();
    let option = Some(OptionSpec { underlying: BTC, kind, strike: f("100000"), expiry });
    MarketSpec { option, sources: Vec::new(), ..filler(h, id) }
}

#[test]
fn a_listing_takes_the_last_place_and_the_next_is_refused() {
    let mut h = harness(MAX_LISTED_MARKETS - 1, ProtocolVersion::LATEST);
    let last = filler(&h, NEW);
    applied(&upsert(&mut h, last.clone()));
    assert_eq!(h.engine.markets().len(), MAX_LISTED_MARKETS);
    let next = filler(&h, NEW + 1);
    refused_at_the_cap(&upsert(&mut h, next));
    assert_eq!(h.engine.markets().len(), MAX_LISTED_MARKETS);
    // A relisting adds no market, one at a time or several at once.
    applied(&upsert(&mut h, last.clone()));
    let btc = h.engine.markets()[&BTC].spec.clone();
    let events = h.operate(AdminCommand::RelistMarkets { specs: vec![last, btc] });
    applied(&events);
}

#[test]
fn a_knock_out_pair_fits_only_where_both_have_places() {
    let mut h = harness(MAX_LISTED_MARKETS - 1, ProtocolVersion::LATEST);
    let btc = h.engine.markets()[&BTC].spec.clone();
    let bull = knock_out_of(&btc, BULL, "BTC-USD-BULL", KnockOutDirection::Bull);
    let bear = knock_out_of(&btc, BEAR, "BTC-USD-BEAR", KnockOutDirection::Bear);
    applied(&upsert(&mut h, bull));
    refused_at_the_cap(&upsert(&mut h, bear));
    assert!(!h.engine.markets().contains_key(&BEAR));
    // Relisting the underlying adds no market, with its knock-out markets or without.
    applied(&upsert(&mut h, btc));
}

#[test]
fn an_option_series_counts_towards_the_cap() {
    let mut h = harness(MAX_LISTED_MARKETS - 1, ProtocolVersion::LATEST);
    let call = series(&h, CALL, OptionKind::Call);
    applied(&upsert(&mut h, call));
    let put = series(&h, PUT, OptionKind::Put);
    refused_at_the_cap(&upsert(&mut h, put));
    assert!(!h.engine.markets().contains_key(&PUT));
}

#[test]
fn binary_strikes_list_on_at_the_cap() {
    let mut h = harness(MAX_LISTED_MARKETS, ProtocolVersion::LATEST);
    let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4500 }));
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let strikes = h.engine.markets().values().filter(|m| m.spec.binary.is_some()).count();
    assert!(strikes > 10, "{strikes} strikes listed");
    assert_eq!(h.engine.markets().len(), MAX_LISTED_MARKETS + strikes);
}

#[test]
fn binary_strikes_take_no_place_from_the_markets() {
    let mut h = harness(MAX_LISTED_MARKETS - 1, ProtocolVersion::LATEST);
    let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4500 }));
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let strikes = h.engine.markets().values().filter(|m| m.spec.binary.is_some()).count();
    assert!(strikes > 10, "{strikes} strikes listed");
    // The strikes lifted the book's size past the cap, yet one place is free, then none.
    assert!(h.engine.markets().len() > MAX_LISTED_MARKETS);
    let last = filler(&h, NEW);
    applied(&upsert(&mut h, last));
    let next = filler(&h, NEW + 1);
    refused_at_the_cap(&upsert(&mut h, next));
}

#[test]
fn markets_listed_before_the_version_stay_and_no_more_list() {
    let mut h = harness(MAX_LISTED_MARKETS + 40, ProtocolVersion::V112);
    assert_eq!(h.engine.markets().len(), MAX_LISTED_MARKETS + 40, "the activation removed nothing");
    let next = filler(&h, NEW);
    refused_at_the_cap(&upsert(&mut h, next));
    let listed = h.engine.markets()[&(FILL + 100)].spec.clone();
    applied(&upsert(&mut h, listed));
}
