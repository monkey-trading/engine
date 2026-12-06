//! The ladders the engine lists, their grids and the operator's volatility level.

use super::trading::refusal;
use super::*;
use engine_core::binary::{BINARY_ID_BASE, BinaryParams};
use engine_core::market::MarketSpec;

fn strikes(h: &Harness, kind: ExpiryKind) -> Vec<Fixed> {
    ladder(h, kind).iter().map(|id| h.engine.markets()[id].spec.binary.as_ref().unwrap().strike).collect()
}

fn rejected(events: &[Event], reason: &str) {
    assert!(
        events.iter().any(|e| matches!(e, Event::AdminRejected { reason: r } if r.contains(reason))),
        "wanted a refusal naming {reason:?}: {events:?}"
    );
}

#[test]
fn a_ladder_is_listed_once_and_lasts_its_life() {
    let (mut h, _) = launched(params());
    let events = set_level(&mut h, LEVEL);
    let listed = events.iter().filter(|e| matches!(e, Event::BinaryListed(_))).count();
    assert_eq!(listed, ladder(&h, ExpiryKind::Daily).len() + ladder(&h, ExpiryKind::Weekly).len());
    let before = strikes(&h, ExpiryKind::Daily);
    // A price an hour later lists nothing, and a ladder's strikes never move with the index.
    h.advance(3_600_000);
    set_level(&mut h, LEVEL + 70);
    let events = h.price(BTC, "103000");
    assert!(!events.iter().any(|e| matches!(e, Event::BinaryListed(_))), "{events:?}");
    assert_eq!(strikes(&h, ExpiryKind::Daily), before);
    // Ids count up from the base the engine reserves.
    let ids = ladder(&h, ExpiryKind::Daily);
    assert!(ids.iter().all(|id| *id >= BINARY_ID_BASE));
}

#[test]
fn a_weekly_grid_is_a_whole_multiple_of_the_daily_step_and_offset_from_the_daily_grid() {
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let (daily, weekly) = (strikes(&h, ExpiryKind::Daily), strikes(&h, ExpiryKind::Weekly));
    let step = daily[1] - daily[0];
    let weekly_step = weekly[1] - weekly[0];
    assert!(daily.windows(2).all(|pair| pair[1] - pair[0] == step), "a daily ladder is evenly spaced");
    assert!(weekly.windows(2).all(|pair| pair[1] - pair[0] == weekly_step));
    assert_eq!(weekly_step.raw() % step.raw(), 0, "{weekly_step} is not a multiple of {step}");
    assert!(weekly.iter().all(|strike| !daily.contains(strike)), "a daily push reaches no weekly strike");
}

#[test]
fn nothing_lists_without_a_level_or_while_it_is_stale_and_a_stale_level_stops_trading() {
    let (mut h, client) = launched(params());
    assert!(ladder(&h, ExpiryKind::Daily).is_empty());
    set_level(&mut h, LEVEL);
    let market = super::trading::near_the_money(&h);
    assert!(h.engine.binary_quote(market).is_ok());
    // The proposal's BTC level prices ten minutes.
    h.advance(600_001);
    h.price(BTC, "100000");
    assert!(h.engine.binary_quote(market).unwrap_err().contains("stale"));
    let events = common::close_spread::trade(&mut h, &client, market, engine_core::types::Side::Buy, "1", "0.5");
    assert!(refusal(&events).contains("stale"), "{events:?}");
}

#[test]
fn the_operator_cannot_list_a_binary_or_take_an_id_the_engine_lists_at() {
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let existing = h.engine.markets()[&ladder(&h, ExpiryKind::Daily)[0]].spec.clone();
    rejected(&h.operate(AdminCommand::UpsertMarket(existing)), "stays as it is");
    let plain = MarketSpec { id: BINARY_ID_BASE + 5000, binary: None, ..h.engine.markets()[&BTC].spec.clone() };
    rejected(&h.operate(AdminCommand::UpsertMarket(plain)), "range the engine lists binaries at");
}

#[test]
fn a_level_outside_its_bounds_or_stepping_too_fast_is_refused() {
    let (mut h, _) = launched(params());
    rejected(&set_level(&mut h, 999), "outside the underlying's bounds");
    rejected(&set_level(&mut h, 17_501), "outside the underlying's bounds");
    assert!(set_level(&mut h, LEVEL).contains(&Event::AdminApplied));
    // Sets come at least five seconds apart.
    rejected(&set_level(&mut h, LEVEL), "once in five seconds");
    // At most 75 bps from any level in force over the last minute, a rolling minute and not a clock one.
    h.advance(6_000);
    rejected(&set_level(&mut h, LEVEL + 76), "faster");
    assert!(set_level(&mut h, LEVEL + 75).contains(&Event::AdminApplied));
    h.advance(6_000);
    rejected(&set_level(&mut h, LEVEL + 76), "faster");
    assert_eq!(h.engine.binary_vol_range(BTC), Some((LEVEL, LEVEL + 75)));
    // A minute after the first set it may climb again, a step a minute, and an hour allows 650 bps in all.
    let mut level = LEVEL + 75;
    for _ in 0..8 {
        h.advance(61_000);
        level += 75;
        let events = set_level(&mut h, level);
        if !events.contains(&Event::AdminApplied) {
            rejected(&events, "faster");
            assert!(level - LEVEL > 650, "the hour's step, not the minute's, stopped {level}");
            return;
        }
    }
    panic!("a level more than 650 bps up within the hour was accepted");
}

#[test]
fn binaries_cannot_be_listed_on_an_underlying_the_parameters_do_not_name() {
    let one = BinaryParams { underlyings: vec![params().underlyings[1].clone()], ..params() };
    let (mut h, _) = launched(one);
    rejected(&set_level(&mut h, LEVEL), "named or listed on this underlying");
    assert!(ladder(&h, ExpiryKind::Daily).is_empty());
}
