//! The option bounds from `V104` while votes govern: a passed vote names or changes them with its own seven days'
//! notice, and the operator's `SetParams` and notice are refused for the vote alone.

use super::*;
use engine_core::options::OptionConfig;

fn bounds(max_vol: &str) -> OptionConfig {
    OptionConfig {
        min_vol: f("0.2"),
        max_vol: f(max_vol),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 100,
    }
}

#[test]
fn a_vote_names_and_then_changes_the_option_bounds_and_the_operator_cannot() {
    let mut h = governed_under(ProtocolVersion::V104, TTL);
    assert_eq!(h.engine.params().unwrap().options, None);
    fn name(h: &Harness, max_vol: &str) -> AdminCommand {
        with_params(h, |params| params.options = Some(bounds(max_vol)))
    }
    // The operator's own `SetParams` and notice are refused while votes govern.
    let named = name(&h, "3");
    rejected(&h.operate(named), "only a passed vote");
    let notice = AdminCommand::AnnounceParams(ParamsNotice {
        options: Some(bounds("3")),
        effective_at: h.ts + NOTICE_MS,
        ..ParamsNotice::default()
    });
    rejected(&h.operate(notice), "only a passed vote");

    // A vote names them, applying seven days after it is logged, with no notice of the operator's.
    let first = name(&h, "3");
    assert!(matches!(pass(&mut h, 1, false, first.clone()).last(), Some(Event::ProposalScheduled { .. })));
    assert_eq!(h.engine.params().unwrap().options, None, "not before its notice");
    h.advance(NOTICE_MS);
    assert_eq!(apply(&mut h, 1, first).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().unwrap().options, Some(bounds("3")));

    // A second vote changes them the same way.
    let second = name(&h, "4");
    pass(&mut h, 2, false, second.clone());
    h.advance(NOTICE_MS);
    assert_eq!(apply(&mut h, 2, second).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().unwrap().options, Some(bounds("4")));
    // The fast path restricts nothing about them: a restriction carries only stricter stress and floor shares.
    let fast = name(&h, "5");
    let events = pass(&mut h, 3, true, fast);
    assert!(!events.iter().any(|e| matches!(e, Event::RestrictionApplied { .. })), "{events:?}");
    assert_eq!(h.engine.params().unwrap().options, Some(bounds("4")));
}
