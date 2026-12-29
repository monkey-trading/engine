use std::collections::BTreeSet;

use chrono::{TimeZone, Utc};

use super::*;
use crate::binary::VolChange;
use crate::command::{AdminCommand, Command};
use crate::common::close_spread::trade;
use crate::common::knock_out::{BEAR, BULL, FUT, FUT_BULL, ROLL_AFTER_MS, funded};
use crate::common::session_keys::funded_at;
use crate::common::spreads::tenths;
use crate::common::witness::prove_log;
use crate::common::{BTC, Harness, f, market, quote};
use crate::event::Event;
use crate::machine::Phase;
use crate::operator_bounds::{NOTICE_MS, ParamsNotice};
use crate::options::{OptionConfig, OptionKind, SurfaceChange};
use crate::params::ProtocolParams;
use crate::price::SourceQuote;
use crate::protocol::ProtocolVersion;
use crate::session::Schedule;
use crate::types::{AssetClass, Side};

#[test]
fn units_that_read_every_market_decode_only_the_specs_of_those_they_act_on() {
    // BTC with its bull and bear, a futures market that rolls and its bull, and markets of no family.
    let (mut h, _) = funded();
    h.price(BTC, "100000");
    h.advance(ROLL_AFTER_MS);
    let family: BTreeSet<MarketId> = [BTC, BULL, BEAR].into();
    let futures: BTreeSet<MarketId> = [FUT, FUT_BULL].into();
    let from = h.log.len() as u64;
    let mut rolled = false;
    let run = |h: &mut Harness| {
        // Both of the futures market's contracts quote past the next one's roll time, so it rolls.
        for (contract, mid) in [("ESZ6", "6000"), ("ESH7", "6040")] {
            let quotes = (0..2).map(|n| SourceQuote { contract: Some(contract.into()), ..quote(&venue(n), mid, h.ts) });
            let events = h.cmd(Command::Prices { market: FUT, quotes: quotes.collect() });
            rolled |= events.iter().any(|event| matches!(event, Event::MarketRolled { market: FUT, .. }));
        }
        h.cmd(Command::Tick);
        h.price(BTC, "100500");
    };
    let either: BTreeSet<MarketId> = family.union(&futures).copied().collect();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        // A futures price keys the resting orders of the market and its knock-out, and rolls them.
        _ if seq < from + 2 => futures.clone(),
        Phase::Prices if seq == from + 3 => family.clone(),
        Phase::StressMarkets => either.clone(),
        _ => BTreeSet::new(),
    });
    assert!(rolled, "the futures market rolls");
}

#[test]
fn units_that_read_every_market_decode_no_binary_s_spec() {
    // BTC's daily and weekly ladders, whose marks every price of BTC moves, and a client's bet on one of them.
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let binaries = crate::common::binaries::params();
    let at = h.ts + NOTICE_MS;
    let notice = ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: at, ..Default::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries), ..h.engine.params().expect("parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4_500 }));
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let strikes: Vec<MarketId> = (h.engine.markets.iter())
        .filter(|(_, market)| market.spec.binary_underlying().is_some())
        .map(|(id, _)| *id)
        .collect();
    assert!(strikes.len() > 10, "{} strikes are listed", strikes.len());
    let strike = strikes[strikes.len() / 2];
    let from = h.log.len() as u64;
    let run = |h: &mut Harness| {
        h.cmd(Command::Tick);
        h.price(BTC, "100500");
        let ask = h.engine.binary_quote(strike).expect("quoted").ask;
        let filled = trade(h, &client, strike, Side::Buy, "1", &ask.to_string());
        assert!(filled.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "{filled:?}");
    };
    let underlying: BTreeSet<MarketId> = [BTC].into();
    let bought: BTreeSet<MarketId> = [BTC, strike].into();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        // The bet reads the strike it buys and its underlying.
        _ if seq == from + 2 => bought.clone(),
        // The price keys BTC's resting orders, and the ladders' listing reads BTC's terms.
        Phase::Prices if seq == from + 1 => underlying.clone(),
        Phase::StressMarkets | Phase::Binaries => underlying.clone(),
        _ => BTreeSet::new(),
    });
}

#[test]
fn units_that_read_every_market_decode_no_option_series_spec() {
    // A BTC call whose mark every price of BTC moves, under option bounds and a surface for its expiry.
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    let options = OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 3,
    };
    let at = h.ts + NOTICE_MS;
    let notice = ParamsNotice { options: Some(options), effective_at: at, ..ParamsNotice::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named = ProtocolParams { options: Some(options), ..h.engine.params().expect("parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    let expiry = Utc.timestamp_millis_opt(h.ts + 30 * 86_400_000).unwrap();
    let call = crate::options::OptionSpec { underlying: BTC, kind: OptionKind::Call, strike: f("100000"), expiry };
    let series = MarketSpec {
        option: Some(call),
        spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
        ..market(100, "BTC-C", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000)
    };
    assert_eq!(h.operate(AdminCommand::UpsertMarket(series)).last(), Some(&Event::AdminApplied));
    let surface = SurfaceChange { underlying: BTC, expiry, level: f("0.5"), skew: f("0"), curvature: f("0") };
    assert_eq!(h.operate(AdminCommand::SetOptionSurface(surface)).last(), Some(&Event::AdminApplied));
    let from = h.log.len() as u64;
    let marked = h.engine.markets[&100].mark;
    let run = |h: &mut Harness| {
        h.cmd(Command::Tick);
        h.price(BTC, "100500");
    };
    let underlying: BTreeSet<MarketId> = [BTC].into();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        Phase::Prices if seq == from + 1 => underlying.clone(),
        Phase::StressMarkets => underlying.clone(),
        _ => BTreeSet::new(),
    });
    assert_ne!(h.engine.markets[&100].mark, marked, "the price marks the series");
}

#[test]
fn every_whole_decode_is_counted() {
    // Each way a spec decodes whole counts it, so an empty count shows none did.
    let h = crate::common::Harness::new();
    let spec = (*h.engine.markets[&BTC].spec).clone();
    let json = serde_json::to_string(&spec).expect("a spec encodes");
    let encoded = || LazySpec::encoded(json.as_bytes().into(), 0..json.len(), spec.quote_currency);
    let counted = |read: &dyn Fn(&mut LazySpec)| {
        DECODED.with(|decoded| decoded.borrow_mut().clear());
        read(&mut encoded());
        DECODED.with(|decoded| decoded.take())
    };
    assert!(counted(&|lazy| _ = lazy.schedule()).is_empty(), "a member read decodes nothing whole");
    assert_eq!(counted(&|lazy| _ = lazy.symbol.len()), [BTC]);
    assert_eq!(counted(&|lazy| lazy.max_slippage_bps += 1), [BTC]);
    assert_eq!(counted(&|lazy| _ = format!("{lazy:?}")), [BTC]);
    assert_eq!(counted(&|lazy| _ = serde_json::to_string(&*lazy)), [BTC]);
    // A source mapping a contract named `binary` puts that name at the binary's place, and `is_binary` decodes whole.
    let from = chrono::DateTime::from_timestamp(1_700_000_000, 0).expect("a time");
    let contracts: Vec<FuturesContract> =
        ["A1", "binary"].map(|code| FuturesContract { contract: code.into(), from }).into();
    let symbols = ["A1", "binary"].map(|code| (code.to_owned(), format!("X{code}"))).into();
    let source = crate::market::ListedSource { name: "venue0".into(), product: "BTC".into(), contracts: symbols };
    let mapped = MarketSpec { contracts, sources: vec![source], ..spec };
    let json = serde_json::to_string(&mapped).expect("a spec encodes");
    let lazy = LazySpec::encoded(json.as_bytes().into(), 0..json.len(), mapped.quote_currency);
    DECODED.with(|decoded| decoded.borrow_mut().clear());
    assert_eq!(lazy.is_binary(), Some(false));
    assert_eq!(DECODED.with(|decoded| decoded.take()), [BTC]);
}

/// Runs `run`'s commands on `h`, every unit from its witness, and checks that each unit decodes whole no spec but those
/// `allowed` gives for its seq and phase. A unit of the stress refresh's market walk decodes at most one.
fn every_unit_decodes_within(
    h: &mut Harness,
    run: impl FnOnce(&mut Harness),
    allowed: impl Fn(u64, Phase) -> BTreeSet<MarketId>,
) {
    let (from, markets) = (h.log.len() as u64, h.engine.markets.len());
    run(h);
    let commands = h.log.len() - from as usize;
    assert!(markets > 3, "{markets} markets");
    let mut stress_units = 0;
    DECODED.with(|decoded| decoded.borrow_mut().clear());
    prove_log(&h.log, |unit| {
        let decoded: BTreeSet<MarketId> = DECODED.with(|decoded| decoded.take()).into_iter().collect();
        let (seq, phase) = (unit.input.sequenced().seq, unit.outcome.report.phase);
        if seq < from {
            return;
        }
        if phase == Phase::StressMarkets {
            stress_units += 1;
            assert!(decoded.len() <= 1, "{seq}: {decoded:?}");
        }
        assert!(decoded.is_subset(&allowed(seq, phase)), "{seq} {phase:?} decodes {decoded:?}");
    });
    assert!(stress_units >= commands * markets, "each command refreshes every market's stress");
}

/// The name of venue `n`.
fn venue(n: usize) -> String {
    format!("venue{n}")
}
