//! The vault's counting as micro-steps: a frontier's advance counts one deposit id a unit, before it covers any
//! receipt, whole and unit by unit to the same events and roots, an id it cannot count refusing it with nothing
//! changed; and a unit goes on only from a counter that counting leaves.

use alloy_primitives::B256;
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::deposits::DepositReceipt;
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputCounters, InputSource};
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use serde_json::{Value, json};

use crate::common::Harness;
use crate::common::micro::{apply_both_ways, at_phase, copy, with_walk};
use crate::support::{counted_harness, counter, every, harness, init};
use crate::vault::{PAYER, chained, credit, event, finalise, frontier, receipt};

/// `h` with the trader's deposits at `ids` credited and finalised, each carrying its event.
fn finalised(h: &mut Harness, ids: &[u64]) -> Vec<DepositReceipt> {
    let receipts: Vec<_> = ids.iter().map(|id| receipt(*id, event(*id, Some(PAYER)))).collect();
    for receipt in &receipts {
        credit(h, receipt);
        finalise(h, receipt);
    }
    receipts
}

/// `cmd` as `h`'s next command, and a copy of `h`'s engine at its dispatch.
fn at_dispatch(h: &Harness, cmd: Command) -> (Engine, CommandInput, Continuation) {
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd }, None);
    let continuation = at_phase(&mut engine, &input, Phase::Dispatch);
    (engine, input, continuation)
}

/// The frontier's advance `continuation` carries.
fn advance(continuation: &Continuation) -> Value {
    let encoded: Value = serde_json::from_slice(&continuation.encode()).expect("it encodes as JSON");
    encoded["program"]["locals"]["frontier"].clone()
}

/// Checks each case's advance, set on `honest`, is refused, changing nothing, and `fits` steps.
fn refused(engine: &mut Engine, input: &CommandInput, honest: &Continuation, cases: &[(&str, Value)], fits: &Value) {
    let root = engine.state_root();
    for (case, walk) in cases {
        let refused = engine.step(with_walk(honest, "frontier", walk), input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    engine.step(with_walk(honest, "frontier", fits), input).expect("an advance a unit can go on from");
}

#[test]
fn a_frontier_counts_one_deposit_id_a_unit_before_it_covers_a_receipt() {
    let mut h = counted_harness();
    let receipts = finalised(&mut h, &[0, 1, 2, 3, 4, 5]);
    let cmd = frontier(105, 6);
    let (mut engine, input, mut continuation) = at_dispatch(&h, cmd.clone());
    let root = engine.state_root();
    for id in 0..6u64 {
        continuation = engine.step(continuation, &input).expect("an honest unit").0;
        let counted: Vec<_> = receipts.iter().take(id as usize + 1).collect();
        assert_eq!(advance(&continuation)["vault"], json!(chained(&counted)), "id {id} counted alone");
        assert_eq!(engine.state_root(), root, "counting id {id} changes nothing");
    }
    continuation = engine.step(continuation, &input).expect("an honest unit").0;
    assert_ne!(engine.state_root(), root, "the next unit covers a receipt");
    assert_eq!(advance(&continuation)["vault"]["count"], json!(6));

    let (events, units) = apply_both_ways(&mut h.engine, h.ts, cmd, true);
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(counter(&h, InputSource::Vault), chained(&receipts.iter().collect::<Vec<_>>()));
    let dispatch = units.units_in(Phase::Dispatch);
    assert!(dispatch >= 12, "{dispatch} units for six ids counted and six receipts covered");
}

#[test]
fn a_frontier_refused_at_a_later_id_changes_nothing() {
    let mut h = counted_harness();
    finalised(&mut h, &[0, 1, 2, 4]);
    let seq = h.engine.last_seq().map_or(0, |seq| seq + 1);
    // A command refused before it acts, at the same seq and time: a malformed scan frontier.
    let mut nothing = copy(&h.engine);
    let noop = Command::StakingProgress { block: u64::MAX, block_hash: B256::ZERO, block_time: None, named_turn: None };
    nothing.apply(&Sequenced { seq, ts: h.ts, cmd: noop }).expect("in sequence");
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, frontier(104, 5), true);
    let reason = "no single live receipt holds deposit id 3 the frontier passes";
    assert_eq!(events, [Event::AdminRejected { reason: reason.into() }]);
    assert_eq!(h.engine.state_root(), nothing.state_root(), "the refused frontier changes nothing");
    assert_eq!(counter(&h, InputSource::Vault), InputCounter::default());
    assert_eq!(units.units_in(Phase::Dispatch), 4, "ids 0 to 2 counted a unit each, then the refusal at id 3");
}

#[test]
fn a_counter_no_counting_leaves_is_refused() {
    let mut h = counted_harness();
    finalised(&mut h, &[0, 1, 2, 3]);
    assert!(h.cmd(frontier(100, 1)).is_empty());
    let from = counter(&h, InputSource::Vault);
    let (mut engine, input, at_start) = at_dispatch(&h, frontier(103, 4));
    let honest = engine.step(at_start, &input).expect("the unit that counts id 1").0;
    let walk = advance(&honest);
    assert_eq!(walk["vault"]["count"], json!(2), "{walk}");
    let edited = |vault: Value| {
        let mut edited = walk.clone();
        edited["vault"] = vault;
        edited
    };
    let other = B256::repeat_byte(0x99);
    let cases = [
        ("no counter while the vault is counted", edited(Value::Null)),
        ("a count below the counter's before the command", edited(json!({ "count": 0, "hash": B256::ZERO }))),
        ("a count past the frontier's deposit count", edited(json!({ "count": 5, "hash": other }))),
        ("the counter's count with another hash", edited(json!({ "count": from.count, "hash": other }))),
        ("the counter before the command, with ids left to count", edited(json!(from))),
        ("a count past the counter's with a zero hash", edited(json!({ "count": 3, "hash": B256::ZERO }))),
    ];
    refused(&mut engine, &input, &honest, &cases, &walk);

    // Where the vault is not counted, an advance carries no counter.
    let mut h = harness();
    let uncounted = InputCounters { vault: None, ..every(InputCounter::default()) };
    assert_eq!(init(&mut h, uncounted), [Event::AdminApplied]);
    finalised(&mut h, &[0, 1]);
    let (mut engine, input, at_start) = at_dispatch(&h, frontier(101, 2));
    let honest = engine.step(at_start, &input).expect("the unit that covers the first receipt").0;
    let walk = advance(&honest);
    assert!(walk["vault"].is_null(), "{walk}");
    let mut counted = walk.clone();
    counted["vault"] = json!(InputCounter::default());
    refused(&mut engine, &input, &honest, &[("a counter while the vault is not counted", counted)], &walk);
}
