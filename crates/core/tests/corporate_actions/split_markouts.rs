//! Splits that fail on a pending markout: the check of every markout before any account scales.

use engine_core::command::AdminCommand;
use engine_core::event::Event;

use crate::common::*;
use crate::support::*;

/// A markout pending through a split's open whose index scales to zero fails the split before it scales any account,
/// whole and unit by unit: the market and every account and markout stay as they were, and the market is blocked.
#[test]
fn a_split_failing_on_a_pending_markout_commits_nothing() {
    let mut h = held("2", "0");
    // A close a minute on and an open two minutes on keep the long's markout pending through the open.
    let mut spec = h.engine.markets()[&AAPL].spec.clone();
    spec.schedule = serde_json::from_value(serde_json::json!({
        "kind": "weekly", "tz": "UTC",
        "windows": [{"open":"Tue 14:00", "close":"Tue 14:01"}],
        "special_sessions": [{"from":"2026-10-20T14:02:00", "to":"2026-10-20T15:00:00"}]
    }))
    .unwrap();
    h.operator_admin(AdminCommand::UpsertMarket(spec));
    h.price(AAPL, "96");
    let mut action = split("markout-price", 4, 1);
    action.previous_close = h.ts + 60_000;
    action.ex_open = h.ts + 120_000;
    let (capture, application) = (action.previous_close, action.ex_open);
    accepted(&schedule(&mut h, action));
    tick(&mut h, capture);
    // The pending markout's index scales four-for-one to zero, while every market price and position scales.
    let mut state = serde_json::to_value(&h.engine).unwrap();
    let mut pending = 0;
    for markout in state["markouts"].as_array_mut().unwrap() {
        if markout["market"] == serde_json::json!(AAPL) {
            markout["price"] = serde_json::json!("0.000000003");
            pending += 1;
        }
    }
    assert!(pending > 0, "the long's fill leaves a markout pending");
    h.engine = serde_json::from_value(state).unwrap();
    h.engine.rebuild_transients();
    let markouts = serde_json::to_value(&h.engine).unwrap()["markouts"].clone();
    let (market, position, house) =
        (h.engine.markets()[&AAPL].clone(), h.engine.accounts()[&acct(1)].position(AAPL), h.engine.house_cash());
    let events = tick(&mut h, application);
    let failed = |e: &Event| matches!(e, Event::CorporateActionFailed { reason, .. } if reason.as_str() == "split price rounds to zero");
    assert!(events.iter().any(failed), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::CorporateSplit { .. })), "{events:?}");
    assert_eq!(h.engine.accounts()[&acct(1)].position(AAPL), position);
    assert_eq!(serde_json::to_value(&h.engine).unwrap()["markouts"], markouts);
    let after = &h.engine.markets()[&AAPL];
    assert_eq!(
        (after.mark, after.client_qty, after.last_split_at),
        (market.mark, market.client_qty, market.last_split_at)
    );
    assert!(after.corporate_action_blocked, "a failed split blocks its market");
    assert_eq!(h.engine.house_cash(), house);
}
