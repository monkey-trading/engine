//! `V120`'s horizon guard, under horizons small enough to reach: a catch-up is deferred at the latest boundary's
//! restore point kept when its count reaches the horizon less its reserve, and the next commands go on from there to
//! the unguarded walk's balances; a command whose trace fits gives the unguarded result; any other command reaching it
//! is undone and refused; and full and sparse execution decide alike: unit by unit, returning to the restore point, and
//! from each unit's witness, a return from the witness of the state at its point.

#[path = "trace_horizon/capped.rs"]
mod capped;
mod common;
#[path = "trace_horizon/in_place.rs"]
mod in_place;
#[path = "trace_horizon/restarts.rs"]
mod restarts;
#[path = "trace_horizon/restore_points.rs"]
mod restore_points;
#[path = "trace_horizon/rounds.rs"]
mod rounds;
#[path = "trace_horizon/stall.rs"]
mod stall;
#[path = "trace_horizon/support.rs"]
mod support;

use common::micro::{entry_digest, step_through};
use common::weekend::{client, genesis_at, globex};
use common::{BTC, Harness};
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Horizon, StepError};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{Millis, Side};
use support::{guarded, horizon_at, price_command, proved, replay, stepped_units, timeline_units};

const DAY: Millis = 86_400_000;

#[test]
fn a_catch_up_defers_at_the_boundary_its_count_reaches_the_horizon_in() {
    let mut h = traded();
    h.advance(40 * DAY);
    let tick = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let boundaries = timeline_units(&h.log, &tick);
    assert!(boundaries.len() >= 40, "{} boundaries", boundaries.len());
    // The horizon less its reserve falls at the start of the eleventh boundary's unit: the Tick defers there in place.
    let (at, eleventh) = boundaries[10];
    let mut engine = replay(&h.log, horizon_at(at));
    let events = engine.apply(&tick).expect("in sequence");
    assert_eq!(deferred(&events), Some(eleventh), "{events:?}");
    assert_eq!(engine.trace_units(), Some(at));
    // The rollovers of the first ten boundaries were charged, and the next Tick starts with the eleventh.
    let charged = boundaries[..10].iter().filter(|(_, time)| *time < eleventh).count();
    assert!(rollovers(&events) <= charged && rollovers(&events) > 0, "{events:?}");
    assert!(engine.next_rollover() >= Some(eleventh));
    // Unit by unit the same Tick defers at the same boundary, with the same events and root.
    let mut sparse = replay(&h.log, horizon_at(at));
    let units = guarded(&mut sparse, &tick);
    assert_eq!(units.events, events);
    assert_eq!(sparse.state_root(), engine.state_root());
    assert_eq!(units.restored, None, "deferred where it stood, with nothing to undo");
    // Deferring where it stands takes up no restore point, so there is no state to give for one.
    let mut resumed = replay(&h.log, horizon_at(at));
    let input = CommandInput::new(tick.clone(), None);
    let mut continuation = Continuation::init(tick.seq, tick.ts, input.commitment(), false);
    while continuation.units() < at {
        continuation = resumed.step(continuation, &input).expect("a unit").0;
    }
    let state = serde_json::to_vec(&resumed).expect("the engine encodes");
    assert_eq!(resumed.witness_restore(&continuation, &state, &Default::default()), Err(StepError::NoRestorePoint));
}

#[test]
fn at_every_unit_full_and_sparse_execution_decide_alike_and_no_trace_passes_the_horizon() {
    let mut h = traded();
    h.advance(12 * DAY);
    for cmd in [Command::Tick, price_command(&h, BTC, "100500").cmd] {
        let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
        let units = *stepped_units(&[h.log.clone(), vec![sequenced.clone()]].concat()).last().expect("the command");
        let unguarded = replay(&h.log, Horizon::RELEASE).apply(&sequenced).expect("in sequence");
        for at in 2..=units {
            let horizon = horizon_at(at);
            let mut live = replay(&h.log, horizon);
            let events = live.apply(&sequenced).expect("in sequence");
            let mut sparse = replay(&h.log, horizon);
            let stepped = guarded(&mut sparse, &sequenced);
            assert_eq!(stepped.events, events, "at {at}");
            assert_eq!(sparse.state_root(), live.state_root(), "at {at}");
            assert_eq!(stepped.digest, entry_digest(&sequenced, &events, None, true), "at {at}");
            assert!(stepped.units <= horizon.units, "at {at}: {} units past {}", stepped.units, horizon.units);
            // From its witnesses every unit, the return to a restore point included, reaches the whole engine's claim.
            let (witnessed, sparse) = proved(&h.log, &sequenced, horizon);
            assert_eq!(witnessed, events, "at {at}");
            assert_eq!(sparse, stepped.units, "at {at}: every unit proved from its witness");
            // Only the trace that fits, at the horizon whose guard falls at its last unit, gives the unguarded result.
            assert_eq!(events == unguarded, at == units, "at {at}: {events:?}");
        }
    }
}

#[test]
fn every_command_whose_trace_fits_gives_the_unguarded_result() {
    let mut h = traded();
    h.advance(3 * DAY);
    h.cmd(Command::Tick);
    h.price(BTC, "101000");
    let units = stepped_units(&h.log);
    let largest = *units.iter().max().expect("a log");
    // A horizon whose guard falls at the largest command's units leaves every one as it was.
    let mut guarded = replay(&[], horizon_at(largest));
    let mut unguarded = Engine::new();
    for (sequenced, units) in h.log.iter().zip(&units) {
        let guarded_from = guarded.protocol_version() >= ProtocolVersion::V120;
        assert_eq!(guarded.apply(sequenced).ok(), unguarded.apply(sequenced).ok(), "seq {}", sequenced.seq);
        assert_eq!(guarded.state_root(), unguarded.state_root(), "seq {}", sequenced.seq);
        // Under `V120` the live path counted the command on a copy, to the units its sparse execution takes.
        if guarded_from {
            assert_eq!(guarded.trace_units(), Some(*units), "seq {}", sequenced.seq);
        }
    }
}

#[test]
fn any_other_command_reaching_the_horizon_is_undone_and_refused() {
    let mut h = traded();
    h.advance(1_000);
    let price = price_command(&h, BTC, "120000");
    let units = stepped_units(&[h.log.clone(), vec![price.clone()]].concat());
    let at = units.last().expect("the price") - 3;
    let horizon = horizon_at(at);
    let mut engine = replay(&h.log, horizon);
    let before = serde_json::to_value(&engine).expect("the engine encodes");
    let events = engine.apply(&price).expect("in sequence");
    assert_eq!(events, vec![Event::TraceHorizonRefused { horizon: horizon.units, boundary: None }]);
    // Nothing changed but the seq the command took: the price is not stored and BTC keeps its mark.
    let mut after = serde_json::to_value(&engine).expect("the engine encodes");
    assert_eq!(after["last_seq"], serde_json::json!(price.seq));
    after["last_seq"] = before["last_seq"].clone();
    assert_eq!(after, before);
    // Unit by unit the command returns to INIT and is refused the same way.
    let mut sparse = replay(&h.log, horizon);
    let stepped = guarded(&mut sparse, &price);
    assert_eq!(stepped.events, events);
    assert_eq!(stepped.restored.map(|(_, kept)| kept), Some(0));
    assert_eq!(sparse.state_root(), engine.state_root());
    // The next command runs as ever.
    let next = Sequenced { seq: price.seq + 1, ts: price.ts, cmd: Command::Tick };
    assert!(engine.apply(&next).is_ok());
}

#[test]
fn a_step_resumed_on_a_rebuilt_engine_takes_the_restore_points_state_held_to_its_root() {
    let mut h = traded();
    h.advance(1_000);
    let price = price_command(&h, BTC, "120000");
    let units = stepped_units(&[h.log.clone(), vec![price.clone()]].concat());
    let at = units.last().expect("the price") - 3;
    let horizon = horizon_at(at);
    let mut sparse = replay(&h.log, horizon);
    let init = serde_json::to_vec(&sparse).expect("the engine encodes");
    let input = CommandInput::new(price.clone(), None);
    let mut continuation = Continuation::init(price.seq, price.ts, input.commitment(), false);
    while continuation.units() < at {
        continuation = sparse.step(continuation, &input).expect("a unit").0;
    }
    // An engine rebuilt from the state alone keeps no state at INIT, so the return needs it given.
    let mut rebuilt: Engine = serde_json::from_slice(&serde_json::to_vec(&sparse).unwrap()).unwrap();
    rebuilt.rebuild_resting();
    rebuilt.restore_indexes();
    rebuilt.set_horizon(horizon);
    assert_eq!(rebuilt.step(continuation.clone(), &input).err(), Some(StepError::Unrestorable));
    let here = serde_json::to_vec(&rebuilt).unwrap();
    assert_eq!(rebuilt.witness_restore(&continuation, &here, &Default::default()), Err(StepError::WitnessMismatch));
    rebuilt.witness_restore(&continuation, &init, &Default::default()).expect("the state at INIT is the root's");
    let (mut continuation, report) = rebuilt.step(continuation, &input).expect("the return");
    assert_eq!(report.restored, Some(0));
    assert_eq!(report.events, vec![Event::TraceHorizonRefused { horizon: horizon.units, boundary: None }]);
    while continuation.halted().is_none() {
        continuation = rebuilt.step(continuation, &input).expect("a unit").0;
    }
    let mut live = replay(&h.log, horizon);
    live.apply(&price).expect("in sequence");
    assert_eq!(rebuilt.state_root(), live.state_root());
}

/// As above with the guard due at an allocation unit of a MONKEY period close: the return reads no weight, so an
/// engine decoded from the state, which holds none, takes it once given the state at INIT.
#[test]
fn a_return_at_a_period_close_allocation_reads_no_weight() {
    let mut h = Harness::emitting_at(ProtocolVersion::LATEST, 1_000_000);
    let clients: Vec<common::Client> = (11..14).map(common::Client::new).collect();
    for client in &clients {
        common::close_spread::attest(&mut h, client);
        common::close_spread::fund(&mut h, client, "50000");
    }
    for (price, side) in [("100000", Side::Buy), ("99000", Side::Sell)] {
        h.price(BTC, price);
        for client in &clients {
            common::close_spread::trade(&mut h, client, BTC, side, "0.1", price);
        }
    }
    let emissions = h.engine.emissions().expect("emissions are initialised");
    let ts = emissions.schedule.period_end(emissions.period);
    let tick = Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick };
    let whole = step_through(&mut replay(&h.log, Horizon::RELEASE), &tick, None, false, false);
    let mut allocations = whole
        .trace
        .iter()
        .enumerate()
        .filter(|(_, (phase, drain))| *phase == engine_core::machine::Phase::EmissionAllocate && !drain);
    let at = allocations.nth(1).expect("a second allocation unit").0 as u64;
    let horizon = horizon_at(at);
    let mut sparse = replay(&h.log, horizon);
    let init = serde_json::to_vec(&sparse).expect("the engine encodes");
    let input = CommandInput::new(tick.clone(), None);
    let mut continuation = Continuation::init(tick.seq, tick.ts, input.commitment(), false);
    while continuation.units() < at {
        continuation = sparse.step(continuation, &input).expect("a unit").0;
    }
    assert_eq!(continuation.frames()[0].phase, engine_core::machine::Phase::EmissionAllocate);
    let mut rebuilt: Engine = serde_json::from_slice(&serde_json::to_vec(&sparse).unwrap()).unwrap();
    rebuilt.rebuild_resting();
    rebuilt.restore_indexes();
    rebuilt.set_horizon(horizon);
    assert_eq!(rebuilt.step(continuation.clone(), &input).err(), Some(StepError::Unrestorable));
    rebuilt.witness_restore(&continuation, &init, &Default::default()).expect("the state at INIT is the root's");
    let (_, report) = rebuilt.step(continuation, &input).expect("the return");
    assert_eq!(report.restored, Some(0));
    assert_eq!(report.events, vec![Event::TraceHorizonRefused { horizon: horizon.units, boundary: None }]);
}

#[test]
fn a_command_the_bound_keeps_below_a_sixteenth_of_the_horizon_is_not_counted() {
    let mut h = traded();
    h.advance(1_000);
    h.price(BTC, "100500");
    assert_eq!(h.engine.trace_units(), None, "the release's horizon counts nothing at this size");
    let price = price_command(&h, BTC, "100600");
    assert!(h.engine.trace_bound(&price) < Horizon::RELEASE.near());
    assert!(h.engine.protocol_version() >= ProtocolVersion::V120);
}

/// A log at the latest version with two clients trading BTC, holding positions the rollovers finance.
fn traded() -> Harness {
    let mut h = genesis_at(ProtocolVersion::LATEST, globex(vec![]), 0, 0);
    let (a, b) = (client(&mut h, 1, "100000"), client(&mut h, 2, "100000"));
    h.price(BTC, "100000");
    common::close_spread::trade(&mut h, &a, BTC, Side::Buy, "0.5", "100000");
    common::close_spread::trade(&mut h, &b, BTC, Side::Sell, "0.5", "100000");
    h
}

/// The rollovers `events` charged: one `FinancingApplied` each.
fn rollovers(events: &[Event]) -> usize {
    events.iter().filter(|event| matches!(event, Event::FinancingApplied { .. })).count()
}

/// The boundary a deferral in `events` names.
fn deferred(events: &[Event]) -> Option<Millis> {
    events.iter().find_map(|event| match event {
        Event::CatchUpDeferred { due } => Some(*due),
        _ => None,
    })
}
