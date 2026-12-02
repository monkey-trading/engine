//! `Engine::fill_times`: the time each fill of the last command was booked at, which the log does not carry.

mod common;

use common::events::fills;
use common::{BTC, Harness, acct};
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::types::Side;

#[test]
fn a_fill_takes_the_time_it_was_booked_at() {
    let mut h = Harness::v12();
    let a = acct(1);
    h.deposit(a, "100000");
    h.price(BTC, "100000");
    assert!(h.engine.fill_times().is_empty(), "no fill yet");
    h.advance(10);
    let events = h.market_order(a, BTC, Side::Buy, "0.1", "100000");
    assert_eq!(fills(&events).len(), 1, "{events:?}");
    assert_eq!(h.engine.fill_times(), [h.ts]);
    // A command that fills nothing leaves none, and another's fills do not carry over.
    h.advance(10);
    let events = h.cmd(Command::Tick);
    assert!(!events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    assert!(h.engine.fill_times().is_empty());
}
