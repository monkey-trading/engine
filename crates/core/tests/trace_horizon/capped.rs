//! A catch-up past the `V33` bound under `V120`: deferred where the bound runs out, with a restore point kept at the
//! start of every boundary it walked, it is counted, stepped and proved from each unit's witness to the whole engine's
//! result, and the guard due after its deferral returns to its last boundary's start and defers there. The `Tick`s
//! after it, each held to the bound, catch up the rest.

use engine_core::command::{Command, Sequenced};
use engine_core::corporate::MAX_CATCH_UP_BOUNDARIES;
use engine_core::machine::Horizon;

use crate::support::{guarded, horizon_at, proved, replay, timeline_units};
use crate::{DAY, deferred, traded};

#[test]
fn a_catch_up_past_the_v33_bound_is_counted_stepped_and_proved_alike_and_defers_at_its_last_point() {
    let mut h = traded();
    h.advance(400 * DAY);
    let tick = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let boundaries = timeline_units(&h.log, &tick);
    assert!(boundaries.len() > MAX_CATCH_UP_BOUNDARIES, "{} boundaries", boundaries.len());
    let mut whole = replay(&h.log, Horizon::RELEASE);
    let events = whole.apply(&tick).expect("in sequence");
    let capped = deferred(&events).expect("the V33 bound defers it");
    // Counted, stepped and proved alike, every unit after the deferral resuming past the boundaries' points.
    let counted = replay(&h.log, Horizon::RELEASE).count_units(&tick);
    let mut sparse = replay(&h.log, Horizon::RELEASE);
    let stepped = guarded(&mut sparse, &tick);
    assert_eq!(stepped.events, events);
    assert_eq!(sparse.state_root(), whole.state_root());
    assert_eq!(stepped.units, counted);
    let (witnessed, sparse_units) = proved(&h.log, &tick, Horizon::RELEASE);
    assert_eq!(witnessed, events);
    assert_eq!(sparse_units, stepped.units, "every unit proved from its witness");

    // A guard due after the deferral returns to the start of the last boundary it walked and defers there instead.
    let (last, at_last) = *boundaries.last().expect("a boundary");
    for at in [stepped.units - 2, stepped.units - 1] {
        let horizon = horizon_at(at);
        let mut live = replay(&h.log, horizon);
        let events = live.apply(&tick).expect("in sequence");
        assert_eq!(deferred(&events), Some(at_last), "at {at}: deferred at the last point, {last} units in");
        assert!(at_last < capped, "at {at}");
        let mut sparse = replay(&h.log, horizon);
        let stepped = guarded(&mut sparse, &tick);
        assert_eq!(stepped.events, events, "at {at}");
        assert_eq!(sparse.state_root(), live.state_root(), "at {at}");
        assert_eq!(proved(&h.log, &tick, horizon).0, events, "at {at}");
    }

    // The `Tick`s after it, each within its bound, catch up to the stamp.
    let mut ts = h.ts;
    loop {
        ts += 1;
        let next = Sequenced { seq: whole.last_seq().expect("a log") + 1, ts, cmd: Command::Tick };
        let (bound, units) = (whole.trace_bound_at_own_size(&next), whole.count_units(&next));
        assert!(units <= bound, "{units} units past the bound of {bound}");
        if deferred(&whole.apply(&next).expect("in sequence")).is_none() {
            break;
        }
    }
}
