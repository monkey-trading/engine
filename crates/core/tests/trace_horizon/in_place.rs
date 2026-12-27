//! A command whose bound reaches a sixteenth of the horizon but not the guard's floor with every account's room taken
//! is counted in place, unit by unit, with no copy: its count is the copy's, and its events and root are the
//! unguarded result. Where the bound reaches that floor, the copy counts it to the same units.

use engine_core::command::{Command, Sequenced};
use engine_core::machine::{Horizon, TAIL_UNITS_PER_FILLED_ACCOUNT};

use crate::common::BTC;
use crate::support::{price_command, replay, stepped_units};
use crate::{DAY, traded};

#[test]
fn below_the_guards_floor_a_command_is_counted_in_place_to_the_copys_count_and_the_unguarded_result() {
    let mut h = traded();
    h.advance(3 * DAY);
    let tick = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    for sequenced in [tick, price_command(&h, BTC, "100500")] {
        let unguarded = replay(&h.log, Horizon::RELEASE);
        let bound = unguarded.trace_bound(&sequenced);
        let room = unguarded.accounts().len() as u64 * TAIL_UNITS_PER_FILLED_ACCOUNT;
        let units = *stepped_units(&[h.log.clone(), vec![sequenced.clone()]].concat()).last().expect("the command");
        // A horizon a sixteenth of which the bound reaches and whose floor, every account's room taken, it does not.
        let in_place_horizon = Horizon { units: 1 << 24, reserve: 16 };
        assert!(bound >= in_place_horizon.near() && bound < in_place_horizon.guard_at() - room, "bound {bound}");
        let mut in_place = replay(&h.log, in_place_horizon);
        let counted = in_place.count_units(&sequenced);
        let events = in_place.apply(&sequenced).expect("in sequence");
        assert_eq!((in_place.trace_units(), counted), (Some(units), units), "the step's units, counted in place");
        let mut whole = replay(&h.log, Horizon::RELEASE);
        assert_eq!(events, whole.apply(&sequenced).expect("in sequence"));
        assert_eq!(whole.trace_units(), None, "the release's horizon counts nothing at this size");
        assert_eq!(in_place.state_root(), whole.state_root());
        // A horizon whose floor the bound reaches counts on a copy instead, to the same units and result.
        let mut copied = replay(&h.log, Horizon { units: bound + 16, reserve: 16 });
        assert_eq!(copied.apply(&sequenced).expect("in sequence"), events);
        assert_eq!(copied.trace_units(), Some(units));
        assert_eq!(copied.state_root(), whole.state_root());
    }
}
