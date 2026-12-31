//! The binary parameters' notice and change rules, and what a market may be besides a binary.

use super::trading::f;
use super::*;
use engine_core::binary::BinaryExpiry;
use engine_core::market::MarketSpec;
use engine_core::params::ProtocolParams;

fn rejected(events: &[Event], reason: &str) {
    assert!(
        events.iter().any(|e| matches!(e, Event::AdminRejected { reason: r } if r.contains(reason))),
        "wanted a refusal naming {reason:?}: {events:?}"
    );
}

fn with_expiries(change: impl Fn(&mut BinaryExpiry)) -> BinaryParams {
    let mut params = params();
    params.underlyings.iter_mut().flat_map(|u| u.expiries.iter_mut()).for_each(change);
    params
}

fn set(h: &mut Harness, binaries: BinaryParams) -> Vec<Event> {
    let named = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().unwrap().clone() };
    h.operate(AdminCommand::SetParams(named))
}

#[test]
fn parameters_change_only_by_a_notice_but_a_cap_may_be_lowered_at_any_time() {
    let (mut h, _) = launched(params());
    let tighter = BinaryParams { price_tick_bps: 20, ..params() };
    rejected(&set(&mut h, tighter), "needs a notice");
    rejected(&set(&mut h, with_expiries(|e| e.base_spread_bps += 1)), "needs a notice");
    // Lower caps and ceilings, and nothing else, apply at once.
    let lowered = with_expiries(|e| {
        e.max_strike_payout_usdc = e.max_strike_payout_usdc.div_int(2);
        e.max_expiry_payout_tenth_bps -= 1;
    });
    assert!(set(&mut h, lowered).contains(&Event::AdminApplied));
    // A cap raised again, even to where it was, is a raise and needs a notice.
    rejected(&set(&mut h, params()), "needs a notice");
}

#[test]
fn a_raised_cap_stays_within_twice_its_launch_value_by_notice_or_by_vote() {
    let (mut h, _) = launched(params());
    let doubled = with_expiries(|e| e.max_strike_payout_usdc = e.max_strike_payout_usdc.mul_int(2));
    let over = with_expiries(|e| e.max_strike_payout_usdc = e.max_strike_payout_usdc.mul_int(2) + f("1"));
    let notice = |binaries, at| {
        AdminCommand::AnnounceParams(ParamsNotice {
            binaries: Some(Box::new(binaries)),
            effective_at: at,
            ..ParamsNotice::default()
        })
    };
    let at = h.ts + NOTICE_MS;
    rejected(&h.operate(notice(over, at)), "twice its launch value");
    assert!(h.operate(notice(doubled.clone(), at)).contains(&Event::AdminApplied));
    rejected(&set(&mut h, doubled.clone()), "takes effect from");
    h.advance_to(at);
    assert!(set(&mut h, doubled).contains(&Event::AdminApplied));
}

#[test]
fn parameters_that_break_their_bounds_are_refused_with_a_notice_too() {
    let (mut h, _) = launched(params());
    let mut bad = params();
    bad.underlyings[0].hour_factor_bps.pop();
    let announced = h.operate(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(bad)),
        effective_at: h.ts + NOTICE_MS,
        ..ParamsNotice::default()
    }));
    rejected(&announced, "hour_factor_bps");
}

#[test]
fn a_binary_is_neither_an_option_nor_a_knock_out_nor_one_that_offers_guaranteed_stops() {
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let spec = h.engine.markets()[&ladder(&h, ExpiryKind::Daily)[0]].spec.clone();
    assert!(spec.validate().is_ok() && spec.derived_mark() && !spec.is_plain());
    let option = engine_core::options::OptionSpec {
        underlying: BTC,
        kind: engine_core::options::OptionKind::Call,
        strike: f("100000"),
        expiry: chrono::TimeZone::timestamp_millis_opt(&chrono::Utc, h.ts + 86_400_000).unwrap(),
    };
    let both = MarketSpec { option: Some(option), ..spec.clone() };
    assert!(both.validate().unwrap_err().contains("not both an option series and a binary"));
    let knock_out = MarketSpec {
        knock_out: Some(engine_core::knock_out::KnockOutSpec {
            direction: engine_core::knock_out::KnockOutDirection::Bull,
            underlying: BTC,
        }),
        ..spec.clone()
    };
    assert!(knock_out.validate().unwrap_err().contains("neither a knock-out market"));
    let stops = MarketSpec { guaranteed_stop: Some(common::guaranteed::SPEC), ..spec };
    assert!(stops.validate().unwrap_err().contains("neither a knock-out market"));
}

#[test]
fn an_option_series_or_a_knock_out_cannot_be_listed_on_a_binary() {
    let (mut h, _) = launched(params());
    // The option bounds are named too, after their own notice.
    let options = engine_core::options::OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 3,
    };
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        options: Some(options),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams { options: Some(options), ..h.engine.params().unwrap().clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let on = ladder(&h, ExpiryKind::Daily)[0];
    let call = MarketSpec {
        id: 500,
        symbol: "ON-A-BINARY".into(),
        option: Some(engine_core::options::OptionSpec {
            underlying: on,
            kind: engine_core::options::OptionKind::Call,
            strike: f("100000"),
            expiry: chrono::TimeZone::timestamp_millis_opt(&chrono::Utc, h.ts + 86_400_000).unwrap(),
        }),
        guaranteed_stop: None,
        binary: None,
        ..h.engine.markets()[&BTC].spec.clone()
    };
    let events = h.operate(AdminCommand::UpsertMarket(call));
    rejected(&events, "an option is not on a binary");
}
