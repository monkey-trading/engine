//! Splits that fail on a pending markout: the check of every markout before any account scales.

use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::types::Side;

use crate::common::*;
use crate::support::*;

/// Why a split fails on a price it cannot scale.
const REASON: &str = "split price rounds to zero";

/// A markout pending through a split's open whose price scales to zero fails the split before it scales any account,
/// whole and unit by unit, after the check has passed an earlier markout and resumed: the market, every account and
/// markout and house cash stay as they were, and the split stays pending with its failure, its market blocked.
#[test]
fn a_split_failing_on_a_pending_markout_commits_nothing() {
    let mut h = held("2", "0");
    // A close a minute on and an open two minutes on keep both fills' markouts pending through the open.
    let mut spec = h.engine.markets()[&AAPL].spec.clone();
    spec.schedule = serde_json::from_value(serde_json::json!({
        "kind": "weekly", "tz": "UTC",
        "windows": [{"open":"Tue 14:00", "close":"Tue 14:01"}],
        "special_sessions": [{"from":"2026-10-20T14:02:00", "to":"2026-10-20T15:00:00"}]
    }))
    .unwrap();
    h.operator_admin(AdminCommand::UpsertMarket(spec));
    h.price(AAPL, "96");
    // Five for three leaves the two-share long a fraction to settle in cash, so house cash would move if it applied.
    let mut action = split("markout-price", 5, 3);
    action.previous_close = h.ts + 60_000;
    action.ex_open = h.ts + 120_000;
    let (capture, application) = (action.previous_close, action.ex_open);
    accepted(&schedule(&mut h, action));
    assert_fill(&h.market_order(acct(2), AAPL, Side::Buy, "3", "96"));
    tick(&mut h, capture);
    // The last fill's markout scales five for three to zero, while every market price, position and earlier markout
    // scales, so the check passes the first markout and fails on the second.
    let mut state = serde_json::to_value(&h.engine).unwrap();
    let markouts = state["markouts"].as_array_mut().unwrap();
    let ours: Vec<usize> =
        (0..markouts.len()).filter(|at| markouts[*at]["market"] == serde_json::json!(AAPL)).collect();
    assert!(ours.len() >= 2, "both fills leave a markout pending: {markouts:?}");
    markouts[*ours.last().unwrap()]["price"] = serde_json::json!("0.000000001");
    h.engine = serde_json::from_value(state).unwrap();
    h.engine.rebuild_transients();
    let books = |h: &Harness| {
        let accounts = h.engine.accounts();
        let book = |account| (accounts[&account].balance, accounts[&account].position(AAPL));
        (book(acct(1)), book(acct(2)), h.engine.house_cash())
    };
    let markouts = serde_json::to_value(&h.engine).unwrap()["markouts"].clone();
    let (market, before) = (h.engine.markets()[&AAPL].clone(), books(&h));
    let events = tick(&mut h, application);
    let failed = |e: &Event| matches!(e, Event::CorporateActionFailed { reason, .. } if reason == REASON);
    assert!(events.iter().any(failed), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::CorporateSplit { .. })), "{events:?}");
    assert_eq!(h.engine.corporate_actions()["markout-price"].failure.as_deref(), Some(REASON));
    assert_eq!(books(&h), before);
    assert_eq!(serde_json::to_value(&h.engine).unwrap()["markouts"], markouts);
    let after = &h.engine.markets()[&AAPL];
    assert_eq!(
        (after.mark, after.client_qty, after.last_split_at),
        (market.mark, market.client_qty, market.last_split_at)
    );
    assert!(after.corporate_action_blocked, "a failed split blocks its market");
}
