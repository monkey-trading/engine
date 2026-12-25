//! A catch-up boundary that holds more than a unit's events, the start of oil's weekend gap where many clients close
//! out: reached inside it as the catch-up's first boundary, the command is refused naming it; reached inside it as a
//! later boundary, the command returns to its start and defers there, and the next commands finish the walk as the
//! unguarded one does.

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::Horizon;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{Millis, Side};

use crate::common::close_spread::trade;
use crate::common::weekend::{OIL, OIL_WEEKEND_BPS, chicago, client, genesis_at, globex};
use crate::common::{BTC, Harness, OPERATOR_SEED};
use crate::support::{guarded, horizon_at, replay, timeline_units, trace_of};

/// The clients that close out at the gap's start, so many that its events stream across units.
const CLOSING: u8 = 200;

#[test]
fn a_first_boundary_that_alone_reaches_the_horizon_is_refused_naming_it() {
    let mut h = closing();
    // Thursday after its rollover: Friday's close, where the gap starts and every client closes out, comes first.
    h.advance_to(chicago(2026, 10, 22, 17, 0));
    h.cmd(Command::Tick);
    h.advance_to(chicago(2026, 10, 23, 17, 0));
    let tick = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let at = inside_boundary(&h.log, &tick, 0);
    let horizon = horizon_at(at);
    let mut engine = replay(&h.log, horizon);
    let events = engine.apply(&tick).expect("in sequence");
    let gap = chicago(2026, 10, 23, 16, 0);
    assert_eq!(events, vec![Event::TraceHorizonRefused { horizon: horizon.units, boundary: Some(gap) }]);
    // No client closed out: every one still holds its oil.
    assert!(engine.accounts().values().filter(|account| account.position(OIL).qty.is_positive()).count() >= 200);
    let mut sparse = replay(&h.log, horizon);
    let stepped = guarded(&mut sparse, &tick);
    assert_eq!(stepped.events, events);
    assert_eq!(sparse.state_root(), engine.state_root());
}

#[test]
fn inside_a_later_boundary_the_catch_up_returns_to_its_start_and_the_rest_finishes_as_the_unguarded_walk() {
    let mut h = closing();
    // From Tuesday to Friday after the close: Tuesday's, Wednesday's and Thursday's rollovers, then the gap's start.
    h.advance_to(chicago(2026, 10, 23, 17, 0));
    let tick = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let boundaries = timeline_units(&h.log, &tick);
    let gap = chicago(2026, 10, 23, 16, 0);
    let index = boundaries.iter().position(|(_, time)| *time == gap).expect("the gap's start is a boundary");
    assert!(index >= 1, "the gap's start is not the first boundary");
    let at = inside_boundary(&h.log, &tick, index);
    let horizon = horizon_at(at);
    let mut engine = replay(&h.log, horizon);
    let events = engine.apply(&tick).expect("in sequence");
    assert_eq!(events.iter().find_map(due), Some(gap), "{events:?}");
    assert!(!events.iter().any(|event| matches!(event, Event::CloseOut { .. })), "the gap's close-outs are undone");
    let mut sparse = replay(&h.log, horizon);
    let stepped = guarded(&mut sparse, &tick);
    assert_eq!(stepped.events, events);
    assert!(stepped.restored.is_some(), "the sparse execution returned to the gap's start");
    assert_eq!(sparse.state_root(), engine.state_root());
    // The next Tick, under a horizon it fits, takes the gap's start first and closes every client out, as the
    // unguarded walk does.
    let mut unguarded = replay(&h.log, Horizon::RELEASE);
    let walked = unguarded.apply(&tick).expect("in sequence");
    engine.set_horizon(Horizon::RELEASE);
    let next = engine.apply(&Sequenced { seq: tick.seq + 1, ts: h.ts, cmd: Command::Tick }).expect("in sequence");
    let close_outs = |events: &[Event]| events.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count();
    assert_eq!(close_outs(&next), close_outs(&walked));
    assert!(close_outs(&next) >= usize::from(CLOSING));
    let balances = |engine: &Engine| engine.accounts().values().map(|account| account.balance).collect::<Vec<_>>();
    assert_eq!(balances(&engine), balances(&unguarded));
    assert_eq!(engine.house_cash(), unguarded.house_cash());
}

/// A log at the latest version with oil's 7.5% weekend margin, `CLOSING` clients each long $70,000 of oil on $1,000,
/// below it, and BTC priced, on Tuesday 20 October 2026.
fn closing() -> Harness {
    let mut h = genesis_at(ProtocolVersion::LATEST, globex(vec![]), OIL_WEEKEND_BPS, 0);
    h.price(OIL, "70");
    h.price(BTC, "100000");
    // The operator's key and the screening source's sign as no client.
    for seed in (1..=u8::MAX).filter(|seed| ![OPERATOR_SEED, 0x77].contains(seed)).take(usize::from(CLOSING)) {
        let client = client(&mut h, seed, "1000");
        trade(&mut h, &client, OIL, Side::Buy, "1000", "70");
    }
    h
}

/// The units before the first drain of the `index`-th boundary `tick`'s timeline takes after `log`: a horizon whose
/// guard falls there is reached inside that boundary.
fn inside_boundary(log: &[Sequenced], tick: &Sequenced, index: usize) -> u64 {
    let (start, _) = timeline_units(log, tick)[index];
    let trace = trace_of(log, tick);
    let after = start as usize + 1;
    assert!(trace[after].1, "the boundary's events stream across units: {:?}", &trace[start as usize..after + 1]);
    after as u64
}

/// The boundary a deferral names.
fn due(event: &Event) -> Option<Millis> {
    match event {
        Event::CatchUpDeferred { due } => Some(*due),
        _ => None,
    }
}
