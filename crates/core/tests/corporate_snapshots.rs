//! Corporate snapshots per holder from `V118`, through `Engine::apply`: a capture writes each holder's quantity to a
//! leaf of its own (kind 70) and the action's leaf the count, a dividend pays from those leaves as it paid from the
//! action's snapshot, and an action that completes takes its leaves with it; every scan of the pending actions walks
//! them all, which the remaining-state leaf counts, a scan that finds none due included; the activation splits each
//! snapshot captured before it into its holders' leaves, one holder a unit, whole and unit by unit to the same events
//! and root, on a market with 2,000 captured holders too; and a step's witness gives each holding its unit reads.

#[path = "corporate_snapshots/activation.rs"]
mod activation;
mod common;
#[path = "corporate_snapshots/support.rs"]
mod support;
#[path = "corporate_snapshots/walks.rs"]
mod walks;
#[path = "corporate_snapshots/witness.rs"]
mod witness;

use engine_core::Fixed;
use engine_core::event::Event;
use engine_core::merkle::{corporate_holding_hash, corporate_holding_key, verify};
use engine_core::protocol::ProtocolVersion;

use common::{AAPL, f, ny};
use support::{
    assert_fresh, assert_no_holdings, capture_at, dividend, ex_open, friday_close, genesis, holders, next_ex_open,
    next_friday_close, schedule, split, tick,
};

#[test]
fn a_capture_writes_each_holder_s_leaf_and_the_dividend_pays_from_them() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let clients = holders(&mut h, 3);
    schedule(&mut h, dividend("cash", friday_close(), ex_open()));
    let events = tick(&mut h, friday_close());
    assert!(events.iter().any(|e| matches!(e, Event::CorporateEntitlementsCaptured { accounts: 3, .. })), "{events:?}");
    let pending = &h.engine.corporate_actions()["cash"];
    assert_eq!((pending.holders, &pending.quantities), (Some(3), &None), "the action keeps the count alone");
    let quantities = h.engine.captured_quantities("cash");
    let mut expected: Vec<_> = clients.iter().map(|(client, qty)| (client.account, *qty)).collect();
    expected.sort_unstable_by_key(|(account, _)| *account);
    assert_eq!(quantities, expected);
    // Each holder's quantity is a leaf of the root.
    let root = h.engine.state_root().into();
    for (account, quantity) in &quantities {
        let siblings = h.engine.corporate_holding_siblings("cash", *account).expect("the root holds the holding");
        let key = corporate_holding_key("cash", *account);
        assert!(verify(root, key, corporate_holding_hash(*quantity), &siblings));
    }
    assert_fresh(&mut h);

    // The open pays each holder its captured quantity's dividend, then the action and its leaves go.
    let events = tick(&mut h, ex_open());
    let paid: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::CorporateDividend { account, quantity, amount, .. } => Some((*account, *quantity, *amount)),
            _ => None,
        })
        .collect();
    let net = |qty: Fixed| if qty.is_positive() { qty.mul(f("0.75")) } else { qty };
    let wanted: Vec<_> = quantities.iter().map(|(account, qty)| (*account, *qty, net(*qty))).collect();
    assert_eq!(paid, wanted);
    assert!(h.engine.corporate_actions().is_empty() && h.engine.captured_quantities("cash").is_empty());
    assert_no_holdings(&mut h, "cash", quantities.iter().map(|(account, _)| *account));
    assert_fresh(&mut h);
}

#[test]
fn a_dividend_pays_from_the_leaves_as_it_paid_from_the_action_s_snapshot() {
    let mut paid = Vec::new();
    for version in [ProtocolVersion::V117, ProtocolVersion::V118] {
        let mut h = genesis(version);
        holders(&mut h, 5);
        schedule(&mut h, dividend("cash", friday_close(), ex_open()));
        tick(&mut h, friday_close());
        let layout = &h.engine.corporate_actions()["cash"];
        assert_eq!(layout.quantities.is_some(), version < ProtocolVersion::V118, "{version:?}");
        paid.push(tick(&mut h, ex_open()));
    }
    assert!(paid[0].iter().any(|e| matches!(e, Event::CorporateDividend { .. })));
    assert_eq!(paid[0], paid[1]);
}

#[test]
fn a_split_takes_its_holders_leaves_when_it_applies_and_a_failed_split_keeps_them() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let clients = holders(&mut h, 2);
    let (close, open) = (next_friday_close(), next_ex_open());
    schedule(&mut h, split("four-for-one", 4, 1, close, open));
    capture_at(&mut h, close, 2);
    assert_eq!(h.engine.captured_quantities("four-for-one").len(), 2);
    assert_fresh(&mut h);
    let events = tick(&mut h, open);
    assert!(events.iter().any(|e| matches!(e, Event::CorporateSplit { new_units: 4, .. })), "{events:?}");
    let (first, qty) = &clients[0];
    assert_eq!(h.engine.accounts()[&first.account].position(AAPL).qty, qty.mul_int(4));
    assert!(h.engine.corporate_actions().is_empty());
    assert_no_holdings(&mut h, "four-for-one", clients.iter().map(|(client, _)| client.account));
    assert_fresh(&mut h);

    // A split whose price rounds to zero fails, and its action stays pending, holding its holders' leaves.
    let mut h = genesis(ProtocolVersion::LATEST);
    holders(&mut h, 2);
    schedule(&mut h, split("zero-price", 4, 1, close, open));
    h.price(AAPL, "0.000000003");
    capture_at(&mut h, close, 2);
    let events = tick(&mut h, open);
    assert!(events.iter().any(|e| matches!(e, Event::CorporateActionFailed { .. })), "{events:?}");
    let failed = &h.engine.corporate_actions()["zero-price"];
    assert_eq!((failed.failure.is_some(), failed.holders), (true, Some(2)));
    assert_eq!(h.engine.captured_quantities("zero-price").len(), 2);
    assert_fresh(&mut h);
}

#[test]
fn a_dividend_a_failed_split_blocks_fails_and_takes_its_holders_leaves() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let clients = holders(&mut h, 2);
    // A split whose price rounds to zero fails at its open and blocks the market; the dividend after it captures its
    // holders at the next close and fails at the open after that, on the blocked market.
    let (close, open) = (next_friday_close(), next_ex_open());
    let (after_close, after_open) = (ny(2026, 11, 2, 16, 0), ny(2026, 11, 3, 9, 30));
    schedule(&mut h, split("zero-price", 4, 1, close, open));
    schedule(&mut h, dividend("blocked", after_close, after_open));
    h.price(AAPL, "0.000000003");
    capture_at(&mut h, close, 2);
    let events = tick(&mut h, open);
    assert!(events.iter().any(|e| matches!(e, Event::CorporateActionFailed { id, .. } if id == "zero-price")));
    capture_at(&mut h, after_close, 2);
    assert_eq!(h.engine.captured_quantities("blocked").len(), 2);
    let events = tick(&mut h, after_open);
    let failed = |e: &Event| matches!(e, Event::CorporateActionFailed { id, reason, .. } if id == "blocked" && reason.contains("blocked"));
    assert!(events.iter().any(failed), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::CorporateDividend { .. })), "{events:?}");
    assert!(h.engine.corporate_actions().keys().eq(["zero-price"]));
    assert_no_holdings(&mut h, "blocked", clients.iter().map(|(client, _)| client.account));
    assert_fresh(&mut h);
}
