//! The MONKEY period close as micro-steps: a weighing unit appends to the close's accumulator only where it has room
//! and only over the weights the engine holds with it.

use engine_core::command::{Command, Sequenced};
use engine_core::emissions::weight_leaf;
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};

use crate::common::emissions::{funded, round_trip};
use crate::common::micro::replayed;
use crate::common::{Harness, acct, f};

/// A weighing unit appends the next weight to the close's accumulator, so a continuation whose accumulator is full is
/// refused before the unit weighs anything, and one with room for a weight goes on.
#[test]
fn a_weighing_unit_is_refused_an_accumulator_with_no_room() {
    let mut h = Harness::emitting(1_000_000);
    let [account] = funded(&mut h);
    round_trip(&mut h, &[(account, "1")], "100000", "99900");
    let mut engine = replayed(&h.log);
    let emissions = engine.emissions().expect("emissions are initialised");
    let (open, budget) = (emissions.period, emissions.schedule.budget(emissions.period));
    let tick = Sequenced { seq: h.log.len() as u64, ts: emissions.schedule.period_end(open), cmd: Command::Tick };
    let input = CommandInput::new(tick.clone(), None);
    // A close weighing the account that lost, after `count` weights whose frontier is 32 hashes.
    let weighing = |count: u64| {
        let init = Continuation::init(tick.seq, tick.ts, input.commitment(), true).encode();
        let mut value: serde_json::Value = serde_json::from_slice(&init).unwrap();
        value["read"] = 1.into();
        let frame = serde_json::json!({ "phase": "emission_weigh", "cursor": { "account": acct(0) }, "left": 1 });
        value["program"]["frames"] = serde_json::json!([frame]);
        let frontier = vec![format!("0x{}", "11".repeat(32)); 32];
        value["program"]["locals"]["emission"] = serde_json::json!({
            "open": open, "current": open + 1, "budget": budget.to_string(),
            "weights": { "count": count, "frontier": frontier }, "total": "0x1", "allocated": "0"
        });
        Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes")
    };
    let full = (1u64 << 32) - 1;
    let refused = engine.step(weighing(full), &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a weighing unit with no room in its accumulator");
    let (after, report) = engine.step(weighing(full - 1), &input).expect("a weighing unit with room for one weight");
    assert_eq!(report.phase, Phase::EmissionWeigh);
    let after: serde_json::Value = serde_json::from_slice(&after.encode()).unwrap();
    assert_eq!(after["program"]["locals"]["emission"]["weights"]["count"], full, "the unit fills the accumulator");
}

/// The weights an engine holds belong to the accumulator it built, so a continuation whose frontier commits other
/// weights is refused at the next weighing unit, before the engine extends the weights it holds.
#[test]
fn a_weighing_unit_is_refused_a_frontier_other_than_the_weights_the_engine_holds() {
    let mut h = Harness::emitting(1_000_000);
    let accounts: [_; 2] = funded(&mut h);
    let trades: Vec<_> = accounts.iter().map(|account| (*account, "1")).collect();
    round_trip(&mut h, &trades, "100000", "99900");
    let mut engine = replayed(&h.log);
    let emissions = engine.emissions().expect("emissions are initialised");
    let tick =
        Sequenced { seq: h.log.len() as u64, ts: emissions.schedule.period_end(emissions.period), cmd: Command::Tick };
    let input = CommandInput::new(tick.clone(), None);
    let mut continuation = Continuation::init(tick.seq, tick.ts, input.commitment(), true);
    loop {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if report.phase == Phase::EmissionWeigh {
            break;
        }
    }
    let mut value: serde_json::Value = serde_json::from_slice(&continuation.encode()).unwrap();
    assert_eq!(value["program"]["locals"]["emission"]["weights"]["count"], 1, "the first account is weighed");
    value["program"]["locals"]["emission"]["weights"]["frontier"][0] = serde_json::json!(weight_leaf(acct(9), f("1")));
    let forged = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
    let refused = engine.step(forged, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a frontier other than the weights the engine holds");
    engine.step(continuation, &input).expect("the genuine continuation goes on");
}
