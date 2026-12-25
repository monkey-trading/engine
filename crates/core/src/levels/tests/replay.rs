//! The level sessions as micro-steps: the first sessions, and a round a fill's move of the stress level begins again,
//! replay whole and unit by unit.

use super::*;

/// The first sessions replay whole and unit by unit, each unit from its continuation's encoding on an engine whose
/// transient fields were dropped and rebuilt, to the same events, roots and entry digests.
#[test]
fn the_sessions_replay_unit_by_unit() {
    for seed in 0..4 {
        let (_, log) = session(seed, false);
        crate::common::micro::replay_both_ways(&log);
    }
}

/// Two longs of 10 BTC with stop losses at 99000 beside a short of 418, the house's net exposure just under the
/// 80% of its cap that raises the stress level: the first stop's close takes it over, so the round begins again
/// before the second fires, and the price replays whole and unit by unit to the same events, roots and digests.
#[test]
fn a_round_a_fill_raises_the_stress_level_in_begins_again_unit_by_unit() {
    let (mut h, clients) = setup();
    let (longs, short) = (&clients[..2], &clients[2]);
    for long in longs {
        trade(&mut h, long, BTC, Side::Buy, "10", "100000");
        set(&mut h, long, BTC, levels(None, Some("99000")));
    }
    trade(&mut h, short, BTC, Side::Sell, "418", "100000");
    assert_eq!(h.engine.markets()[&BTC].stress.level, 0);
    let events = h.price(BTC, "98500");
    assert!(restarts_a_round(&events), "{events:?}");
    crate::common::micro::replay_both_ways(&h.log);
}

/// Whether `events` fire a level, move its market's stress level, then fire another there: a round begun again.
fn restarts_a_round(events: &[Event]) -> bool {
    events.iter().enumerate().any(|(at, event)| {
        let Event::StressChanged { market, .. } = event else { return false };
        let fired = |event: &Event| matches!(event, Event::PositionLevelTriggered { market: m, .. } if m == market);
        events[..at].iter().any(fired) && events[at + 1..].iter().any(fired)
    })
}
