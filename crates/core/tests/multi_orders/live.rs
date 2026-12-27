//! An order whose leg releases a trailing stop, accepted and refused, run unit by unit on a live engine, its transient
//! fields kept between units as `apply`'s in-place count keeps them, and through that count: each leaves the trail
//! index, the derived indexes and the fill times as the whole run does, and the count is the copy's.

use super::*;
use engine_core::command::Sequenced;
use engine_core::machine::{Horizon, TAIL_UNITS_PER_FILLED_ACCOUNT};

use common::levels::{open_with, trailing};
use common::micro::step_through;

#[test]
fn a_live_engines_units_and_the_in_place_count_leave_a_released_trailing_stop_as_the_whole_run_does() {
    // The ETH leg at its price fills; far above it, it slips after the BTC leg has filled.
    for (eth_quote, accepted) in [("4000", true), ("9000", false)] {
        let (mut h, a) = book(ProtocolVersion::LATEST, "500000");
        let opened = open_with(&mut h, &a, BTC, Side::Buy, "4", "100000", trailing(None, Some(200)));
        assert_eq!(fills(&opened).len(), 1, "{opened:?}");
        // The BTC leg closes the position and releases its trail.
        let specs = legs(&[(BTC, Side::Sell, "4", "100000"), (ETH, Side::Sell, "1", eth_quote)]);
        let cmd = multi_order(&h, &a, a.account, nonce(&h, a.account), specs, false, None);
        let order = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
        let mut whole = replayed(&h);
        let events = whole.apply(&order).expect("in sequence");
        let filled = events.iter().any(|event| matches!(event, Event::MultiOrderAccepted { .. }));
        assert_eq!(filled, accepted, "{events:?}");

        let mut live = Engine::new();
        for sequenced in &h.log {
            step_through(&mut live, sequenced, None, false, false);
        }
        assert_eq!(step_through(&mut live, &order, None, false, false).events, events);

        // A horizon a sixteenth of which the order's bound reaches, and whose floor, every account's room taken, it
        // does not: `apply` counts the order in place.
        let mut in_place = replayed(&h);
        let bound = in_place.trace_bound(&order);
        let room = in_place.accounts().len() as u64 * TAIL_UNITS_PER_FILLED_ACCOUNT;
        in_place.set_horizon(Horizon { units: 4 * bound + room + 16, reserve: 16 });
        let units = in_place.count_units(&order);
        assert_eq!(in_place.apply(&order).expect("in sequence"), events);
        assert_eq!(in_place.trace_units(), Some(units), "counted in place to the copy's units");

        for (engine, path) in [(&mut live, "a live engine's units"), (&mut in_place, "counted in place")] {
            assert_eq!(engine.state_root(), whole.state_root(), "{path}");
            assert_eq!(engine.fill_times(), whole.fill_times(), "{path}: accepted {accepted}");
            assert!(engine.indexes_match_restore(), "{path}: the derived indexes");
            assert!(engine.trails_match_rebuild(), "{path}: accepted {accepted}, the trail index");
        }
    }
}
