use std::collections::BTreeSet;

use chrono::{TimeZone, Utc};

use super::*;
use crate::binary::VolChange;
use crate::close_spread::CloseSpreadCeiling;
use crate::command::OrderKind;
use crate::command::{AdminCommand, Command};
use crate::common::close_spread::{ceilings, trade};
use crate::common::knock_out::{BEAR, BULL, FUT, FUT_BULL, ROLL_AFTER_MS, funded};
use crate::common::levels::{guaranteed, levels, open_with, order_with};
use crate::common::session_keys::funded_at;
use crate::common::spreads::tenths;
use crate::common::witness::prove_log;
use crate::common::{BTC, CHAIN_ID, ETH, Harness, VAULT, f, market, params, quote};
use crate::eip712::B256;
use crate::engine::MarketState;
use crate::event::{Event, Events};
use crate::governance::{Limit, MarketBaseline, Restriction};
use crate::machine::Phase;
use crate::operator_bounds::{NOTICE_MS, ParamsNotice};
use crate::options::{OptionConfig, OptionKind, OptionSpec, SurfaceChange};
use crate::params::ProtocolParams;
use crate::price::SourceQuote;
use crate::protocol::ProtocolVersion;
use crate::session::Schedule;
use crate::types::{AssetClass, Side};

#[test]
fn units_that_read_every_market_decode_only_the_specs_of_the_priced_markets() {
    // The book lists BTC with its bull and bear knock-outs, and a futures market with a bull knock-out. The futures
    // market and its knock-out roll together. The book also lists markets with no knock-outs.
    let (mut h, client) = funded();
    h.price(BTC, "100000");
    h.advance(ROLL_AFTER_MS);
    let family: BTreeSet<MarketId> = [BTC, BULL, BEAR].into();
    let futures: BTreeSet<MarketId> = [FUT, FUT_BULL].into();
    let from = h.log.len() as u64;
    let mut rolled = false;
    let run = |h: &mut Harness| {
        // Both of the futures market's contracts quote after the next contract's roll time, so the market rolls.
        for (contract, mid) in [("ESZ6", "6000"), ("ESH7", "6040")] {
            let quotes = (0..2).map(|n| SourceQuote { contract: Some(contract.into()), ..quote(&venue(n), mid, h.ts) });
            let events = h.cmd(Command::Prices { market: FUT, quotes: quotes.collect() });
            rolled |= events.iter().any(|event| matches!(event, Event::MarketRolled { market: FUT, .. }));
        }
        h.cmd(Command::Tick);
        h.price(BTC, "100500");
        // A bull knock-out bought at a level sets that level as a guaranteed stop. The buy then checks the guaranteed
        // stops' caps over every market.
        let bought = open_with(h, &client, BULL, Side::Buy, "1", "100500", guaranteed("90000"));
        assert!(bought.iter().any(|event| matches!(event, Event::Fill(_))), "{bought:?}");
    };
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        // A price reads the sources of its market and of its market's knock-outs, which only the whole spec gives.
        Phase::Prices if seq < from + 2 => futures.clone(),
        Phase::Prices if seq == from + 3 => family.clone(),
        _ => BTreeSet::new(),
    });
    assert!(rolled, "the futures market rolls");
}

#[test]
fn a_trade_with_levels_and_a_fall_decode_only_the_specs_of_the_priced_markets() {
    // A client rests an ETH limit, opens a BTC long with a stop loss and buys a bull knock-out with a guaranteed stop.
    // A `Tick` follows, then a fall in BTC that fires both stops, then an ETH price.
    let (mut h, client) = funded();
    h.price(ETH, "3000");
    let from = h.log.len() as u64;
    let run = |h: &mut Harness| {
        let limit = OrderKind::Limit { price: f("2000") };
        let rested = order_with(h, &client, ETH, Side::Buy, "1", limit, false, levels(None, None));
        assert!(rested.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{rested:?}");
        let opened = open_with(h, &client, BTC, Side::Buy, "0.5", "100000", levels(None, Some("95000")));
        assert!(opened.iter().any(|event| matches!(event, Event::Fill(_))), "{opened:?}");
        let bought = open_with(h, &client, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
        assert!(bought.iter().any(|event| matches!(event, Event::Fill(_))), "{bought:?}");
        h.cmd(Command::Tick);
        let fell = h.price(BTC, "80000");
        assert!(fell.iter().any(|event| matches!(event, Event::PositionLevelTriggered { .. })), "{fell:?}");
        assert!(fell.iter().any(|event| matches!(event, Event::GuaranteedStopFilled(_))), "{fell:?}");
        h.price(ETH, "1900");
    };
    let family: BTreeSet<MarketId> = [BTC, BULL, BEAR].into();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        // A price reads the sources of its market and of its market's knock-outs, which only the whole spec gives.
        Phase::Prices if seq == from + 4 => family.clone(),
        Phase::Prices if seq == from + 5 => [ETH].into(),
        _ => BTreeSet::new(),
    });
}

#[test]
fn units_that_read_every_market_decode_no_binary_s_spec() {
    // The book lists BTC's daily and weekly binary ladders, and every price of BTC moves their marks. A client buys one
    // strike.
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let binaries = crate::common::binaries::params();
    let at = h.ts + NOTICE_MS;
    let notice = ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: at, ..Default::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().expect("parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4_500 }));
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let strikes: Vec<MarketId> = (h.engine.markets.iter())
        .filter(|(_, market)| market.spec.binary_underlying().is_some())
        .map(|(id, _)| *id)
        .collect();
    assert!(strikes.len() > 10, "{} strikes are listed", strikes.len());
    // The client buys a strike of the first expiry, so the settlement leaves the later expiries' strikes listed.
    let expiry_of = |id: &MarketId| h.engine.markets[id].spec.binary().expect("a strike").expiry_ms;
    let expiry = strikes.iter().map(expiry_of).min().expect("strikes");
    let first: Vec<MarketId> = strikes.iter().copied().filter(|id| expiry_of(id) == expiry).collect();
    assert!(first.len() < strikes.len(), "a later expiry is listed");
    let strike = first[first.len() / 2];
    let due = std::cell::RefCell::new(BTreeSet::new());
    let from = h.log.len() as u64;
    let run = |h: &mut Harness| {
        h.cmd(Command::Tick);
        h.price(BTC, "100500");
        let ask = h.engine.binary_quote(strike).expect("quoted").ask;
        let filled = trade(h, &client, strike, Side::Buy, "1", &ask.to_string());
        assert!(filled.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "{filled:?}");
        // After the strike's expiry, a `Tick` settles every strike that is due. These include the strikes that the
        // price listed.
        let of_expiry = |market: &MarketState| market.spec.binary().is_some_and(|binary| binary.expiry_ms <= expiry);
        let listed = h.engine.markets.iter().filter(|(_, market)| of_expiry(market)).map(|(id, _)| *id);
        *due.borrow_mut() = listed.chain([BTC]).collect();
        h.advance_to(expiry + 1);
        let settled = h.cmd(Command::Tick);
        assert!(settled.iter().any(|event| matches!(event, Event::BinarySettled(_))), "{settled:?}");
    };
    let underlying: BTreeSet<MarketId> = [BTC].into();
    let bought: BTreeSet<MarketId> = [BTC, strike].into();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        // The bet reads the specs of the strike it buys and of its underlying.
        _ if seq == from + 2 => bought.clone(),
        // The settlement reads the specs of the strikes it settles and of their underlying.
        _ if seq == from + 3 => due.borrow().clone(),
        // The price updates the index of BTC's resting orders, and the ladders' listing reads BTC's terms.
        Phase::Prices if seq == from + 1 => underlying.clone(),
        Phase::StressMarkets | Phase::Binaries => underlying.clone(),
        _ => BTreeSet::new(),
    });
}

#[test]
fn units_that_read_every_market_decode_no_option_series_spec() {
    // The book lists a BTC call, with option limits and a volatility surface for its expiry. Every price of BTC marks
    // the call.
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
    // The notice also names a raised volume tier, which the parameters set inside `run` apply.
    let mut tiers = h.engine.params().expect("parameters").volume_tiers.clone();
    tiers[1].threshold = tiers[1].threshold + tiers[1].threshold;
    let at = h.ts + NOTICE_MS;
    let volume_tiers = Some(tiers.clone());
    let notice = ParamsNotice { options: Some(options), volume_tiers, effective_at: at, ..ParamsNotice::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named = ProtocolParams { options: Some(options), ..h.engine.params().expect("parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    let expiry = Utc.timestamp_millis_opt(h.ts + 30 * 86_400_000).unwrap();
    let call = OptionSpec { underlying: BTC, kind: OptionKind::Call, strike: f("100000"), expiry };
    let series = MarketSpec {
        option: Some(call.clone()),
        spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
        ..market(100, "BTC-C", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000)
    };
    assert_eq!(h.operate(AdminCommand::UpsertMarket(series.clone())).last(), Some(&Event::AdminApplied));
    let surface = SurfaceChange { underlying: BTC, expiry, level: f("0.5"), skew: f("0"), curvature: f("0") };
    assert_eq!(h.operate(AdminCommand::SetOptionSurface(surface)).last(), Some(&Event::AdminApplied));
    let from = h.log.len() as u64;
    let marked = h.engine.markets[&100].mark;
    let second = MarketSpec { id: 101, symbol: "BTC-C2".into(), ..series.clone() };
    let second = MarketSpec { option: Some(OptionSpec { strike: f("110000"), ..call }), ..second };
    let run = |h: &mut Harness| {
        h.cmd(Command::Tick);
        h.price(BTC, "100500");
        // Listing a second series checks every market. So does setting the parameters again, and the raised volume
        // tier checks every market's spread bands.
        assert_eq!(h.operate(AdminCommand::UpsertMarket(second)).last(), Some(&Event::AdminApplied));
        let params = ProtocolParams { volume_tiers: tiers, ..h.engine.params().expect("parameters").clone() };
        assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
    };
    let underlying: BTreeSet<MarketId> = [BTC].into();
    let listed: BTreeSet<MarketId> = [BTC, 101].into();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        Phase::Prices if seq == from + 1 => underlying.clone(),
        // The listing reads its underlying's terms and lists the series.
        _ if seq == from + 2 => listed.clone(),
        Phase::StressMarkets => underlying.clone(),
        _ => BTreeSet::new(),
    });
    assert_ne!(h.engine.markets[&100].mark, marked, "the price marks the series");
}

#[test]
fn set_parameters_decode_only_the_first_market_whose_divergence_limit_is_zero() {
    // Parameters with no divergence trigger accept markets whose `max_divergence_bps` is zero. Two such markets are
    // listed before the activation, because a listing after it needs a close-spread adoption first.
    let mut h = Harness::v8(crate::auth::ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    let zero_limit = [60, 61];
    let btc = ceilings().into_iter().find(|ceiling| ceiling.market == BTC).expect("BTC has a ceiling");
    let ceiling = |market| CloseSpreadCeiling { market, ..btc };
    let registry = ceilings().into_iter().chain(zero_limit.map(ceiling)).collect();
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: registry }));
    let mut parameters = params();
    let triggers = parameters.stress_levels.iter_mut().filter_map(|level| level.trigger.as_mut());
    triggers.for_each(|trigger| trigger.divergence_bps = None);
    h.operator_admin(AdminCommand::SetParams(parameters));
    for id in zero_limit {
        let mut spec = market(id, &format!("ZERO-{id}"), AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
        spec.price_rules.max_divergence_bps = 0;
        h.operator_admin(AdminCommand::UpsertMarket(spec));
    }
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    // A positive divergence share is rejected, and the reason names the first such market.
    let mut shared = h.engine.params().expect("parameters").clone();
    let trigger = shared.stress_levels.iter_mut().find_map(|level| level.trigger.as_mut()).expect("a trigger");
    trigger.divergence_share_bps = Some(1);
    let reason = "a divergence share above zero can never fire in ZERO-60, whose bound is zero".to_owned();
    assert_eq!(h.operate(AdminCommand::SetParams(shared)).last(), Some(&Event::AdminRejected { reason }));
    let from = h.log.len() as u64;
    let run = |h: &mut Harness| {
        let params = h.engine.params().expect("parameters").clone();
        assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
    };
    let first: BTreeSet<MarketId> = [zero_limit[0]].into();
    every_unit_decodes_within(&mut h, run, |seq, phase| match phase {
        Phase::Dispatch if seq == from => first.clone(),
        _ => BTreeSet::new(),
    });
}

#[test]
fn every_whole_decode_is_counted() {
    // Each way of decoding a whole spec is counted, so an empty count shows that no spec was decoded.
    let h = crate::common::Harness::new();
    let spec = (*h.engine.markets[&BTC].spec).clone();
    let json = serde_json::to_string(&spec).expect("a spec encodes");
    let encoded = || LazySpec::encoded(json.as_bytes().to_vec().into(), 0..json.len(), spec.quote_currency);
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
    // JSON that the pass over the members cannot walk, though it decodes, as JSON with a space in it would, leaves
    // `is_binary` to decode the whole spec.
    let spaced = json.replacen('{', "{ ", 1);
    let lazy = LazySpec::encoded(spaced.as_bytes().to_vec().into(), 0..spaced.len(), spec.quote_currency);
    DECODED.with(|decoded| decoded.borrow_mut().clear());
    assert_eq!(lazy.is_binary(), Some(false));
    assert_eq!(DECODED.with(|decoded| decoded.take()), [BTC]);
}

#[test]
fn a_lapse_changes_only_the_markets_it_writes_and_decodes_none() {
    // BTC and ETH each hold a restriction on their margin bands. ETH's restriction lapses now, and BTC's a second
    // later.
    let mut h = Harness::new();
    let now = h.engine.now;
    let eth = serde_json::to_vec(&*h.engine.markets[&ETH].spec).expect("a spec encodes");
    let restricted = vec![Tier { up_to: None, bps: 5_000 }];
    for (proposal, id, expires_at) in [(1, BTC, now + 1_000), (2, ETH, now)] {
        let spec = &h.engine.markets[&id].spec;
        let baseline = MarketBaseline {
            margin_tiers: spec.margin_tiers.clone(),
            house_cap_bps: spec.house_cap_bps,
            house_cap_floor: spec.house_cap_floor,
        };
        h.engine.governance.market_baselines.insert(id, baseline);
        h.engine.markets.get_mut(&id).expect("listed").spec.margin_tiers = restricted.clone();
        let margin_tiers = Some(restricted.clone());
        let limit = Limit::Market { market: id, margin_tiers, house_cap_bps: None, house_cap_floor: None };
        h.engine.governance.restrictions.insert(proposal, Restriction { limit, command_hash: B256::ZERO, expires_at });
    }
    // Each spec is held as its JSON, as a witness gives it.
    for (_, market) in h.engine.markets.iter_mut() {
        let json = serde_json::to_vec(&*market.spec).expect("a spec encodes");
        let len = json.len();
        market.spec = LazySpec::encoded(json.into(), 0..len, market.spec.quote_currency());
    }
    h.engine.markets.take_touched();
    DECODED.with(|decoded| decoded.borrow_mut().clear());
    h.engine.lapse_restrictions(&mut Events::default());
    // Only ETH's bands go back to its baseline. That changes ETH alone, and no market's stress level moves. The bands
    // are written into ETH's JSON, which is then ETH's JSON before the restriction, so no spec is decoded.
    assert_eq!(DECODED.with(|decoded| decoded.take()), Vec::<MarketId>::new());
    assert_eq!(h.engine.markets.take_touched(), [ETH].into());
    assert_eq!(h.engine.markets[&BTC].spec.margin_tiers(), &restricted[..]);
    assert_eq!(h.engine.markets[&ETH].spec.json(), Some(&eth[..]));
}

/// Runs `run`'s commands on `h`, then runs every unit again from its witness. Panics if a unit decodes whole any spec
/// other than those that `allowed` returns for the unit's seq and phase. Also panics if a unit of the stress refresh's
/// market phase decodes more than one spec.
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
        assert!(decoded.is_subset(&allowed(seq, phase)), "{seq} (from {from}) {phase:?} decodes {decoded:?}");
    });
    assert!(stress_units >= commands * markets, "each command refreshes every market's stress");
}

/// Returns the name of venue `n`.
fn venue(n: usize) -> String {
    format!("venue{n}")
}
