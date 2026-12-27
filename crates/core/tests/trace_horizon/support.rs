//! What the horizon tests share: horizons that fall at a chosen unit, replays under them, and counts of a command's
//! units and of where its timeline's boundaries start, measured at the release's horizon.

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Horizon};
use engine_core::price::SourceQuote;
use engine_core::types::{MarketId, Millis};

use crate::common::micro::{Stepped, step_through};
use crate::common::witness::{Proved, prove_command};
use crate::common::{Harness, f};

/// The units the tests' horizons keep for a command's end.
pub const RESERVE: u64 = 16;

/// The horizon whose guard falls at `at` units.
pub fn horizon_at(at: u64) -> Horizon {
    Horizon { units: at + RESERVE, reserve: RESERVE }
}

/// A fresh engine that has applied `log` at the release's horizon, then runs to `horizon`.
pub fn replay(log: &[Sequenced], horizon: Horizon) -> Engine {
    let mut engine = Engine::new();
    for sequenced in log {
        engine.apply(sequenced).expect("in sequence");
    }
    engine.set_horizon(horizon);
    engine
}

/// `sequenced` run unit by unit on `engine`, each unit from the continuation's encoding and the engine's transient
/// fields rebuilt, as a dispute's step runs it.
pub fn guarded(engine: &mut Engine, sequenced: &Sequenced) -> Stepped {
    step_through(engine, sequenced, None, true, true)
}

/// `sequenced` after `log` under `horizon`, each unit run on a whole engine and from its witness, which must reach the
/// whole engine's claim, a unit that returns to a restore point from the witness of the state there. Returns the
/// command's events and how many of its units were proved from a witness.
pub fn proved(log: &[Sequenced], sequenced: &Sequenced, horizon: Horizon) -> (Vec<Event>, u64) {
    let (mut lead, mut whole) = (replay(log, horizon), replay(log, horizon));
    let mut proved = Proved::default();
    let events = prove_command(&mut lead, &mut whole, sequenced, false, &mut proved, &mut |_| {});
    (events, proved.sparse)
}

/// The units each command of `log` takes at the release's horizon.
pub fn stepped_units(log: &[Sequenced]) -> Vec<u64> {
    let mut engine = Engine::new();
    log.iter().map(|sequenced| step_through(&mut engine, sequenced, None, false, false).units).collect()
}

/// Each boundary `sequenced`'s timeline begins after `log`, at the release's horizon: the units before the unit that
/// begins it, for a boundary past the first the start of its restore point's unit, and its time, the earliest
/// rollover or weekend boundary due then.
pub fn timeline_units(log: &[Sequenced], sequenced: &Sequenced) -> Vec<(u64, Millis)> {
    let mut engine = replay(log, Horizon::RELEASE);
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let mut boundaries = vec![];
    while continuation.halted().is_none() {
        let (units, begun) = (continuation.units(), continuation.boundaries_begun());
        let next = next_boundary(&engine).filter(|at| *at <= sequenced.ts);
        continuation = engine.step(continuation, &input).expect("a unit").0;
        if continuation.boundaries_begun() > begun {
            boundaries.push((units, next.expect("a boundary begun is due")));
        }
    }
    boundaries
}

/// The engine's next rollover or weekend boundary, as the corporate timeline finds them where no corporate action
/// is pending.
fn next_boundary(engine: &Engine) -> Option<Millis> {
    let weekend = engine
        .markets()
        .values()
        .filter_map(|market| market.weekend.map(|gap| if gap.closed_out { gap.reopen } else { gap.close }));
    weekend.chain(engine.next_rollover()).min()
}

/// A price of `mid` from two venues for `market`, sequenced next in `h`'s log at its time.
pub fn price_command(h: &Harness, market: MarketId, mid: &str) -> Sequenced {
    let quotes = (0..2)
        .map(|venue| SourceQuote { source: format!("venue{venue}"), mid: f(mid), ts: h.ts, contract: None })
        .collect();
    Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Prices { market, quotes } }
}
