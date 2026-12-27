//! A restore point holds the continuation as an honest unit left it at INIT, before the command's first phase acts,
//! or at a catch-up boundary's start, where no walk is under way: a point whose saved program has the waiting
//! elections or a walk of a dispatch's own under way is refused before a unit runs, and the honest continuation steps.

use alloy_primitives::B256;
use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use engine_core::types::AccountId;
use serde_json::{Value, json};

use crate::common::micro::{at_phase, copy};
use crate::{DAY, traded};

#[test]
fn an_init_point_whose_program_has_a_walk_under_way_is_refused() {
    let mut h = traded();
    h.advance(1_000);
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    let begin = at_phase(&mut engine, &input, Phase::Begin);
    let (honest, _) = engine.step(begin, &input).expect("Begin's first unit, which opens the guard at INIT");
    refused_at(&mut engine, &input, &honest, "init");
}

#[test]
fn a_boundary_point_whose_program_has_a_walk_under_way_is_refused() {
    let mut h = traded();
    h.advance(3 * DAY);
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    let mut honest = Continuation::init(input.sequenced().seq, h.ts, input.commitment(), true);
    while point(&honest, "boundary").is_null() {
        assert!(honest.halted().is_none(), "the Tick keeps a boundary's restore point");
        honest = engine.step(honest, &input).expect("an honest unit").0;
    }
    refused_at(&mut engine, &input, &honest, "boundary");
}

// ── Helpers ──

/// Checks that `honest` with each walk under way in the program its guard keeps at `at` is refused, changing nothing,
/// and that `honest` steps.
fn refused_at(engine: &mut Engine, input: &CommandInput, honest: &Continuation, at: &str) {
    assert!(point(honest, at).is_object(), "the guard keeps its {at} point");
    let root = engine.state_root();
    for (local, walk) in walks() {
        let refused = engine.step(with_point_walk(honest, at, local, &walk), input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{at}: {local}");
        assert_eq!(engine.state_root(), root, "{at}: {local} changes nothing");
    }
    engine.step(honest.clone(), input).expect("the honest continuation steps");
}

/// The restore point the guard of `continuation` keeps at `at`, `init` or `boundary`, encoded; null for none.
fn point(continuation: &Continuation, at: &str) -> Value {
    let encoded: Value = serde_json::from_slice(&continuation.encode()).expect("it encodes as JSON");
    encoded["guard"][at].clone()
}

/// `continuation` with `walk` under way as `local` in the program its guard keeps at `at`.
fn with_point_walk(continuation: &Continuation, at: &str, local: &str, walk: &Value) -> Continuation {
    let mut encoded: Value = serde_json::from_slice(&continuation.encode()).expect("it encodes as JSON");
    encoded["guard"][at]["program"]["locals"][local] = walk.clone();
    Continuation::decode(&serde_json::to_vec(&encoded).expect("JSON encodes")).expect("it decodes")
}

/// Each walk no restore point's program holds under way, as an honest unit leaves it in its own phase: `Begin`'s
/// waiting elections, and the custody, carry and credit walks of a dispatch's own.
fn walks() -> [(&'static str, Value); 7] {
    let checkpoint = json!({ "block": 1, "block_hash": B256::ZERO, "deposit_count": 1 });
    let repayment = json!({
        "account": AccountId([0x51; 20]),
        "transaction": "0x01",
        "principal": "10",
        "step": { "find": { "at": 0 } },
    });
    [
        ("elections", json!({ "drop": { "left": 1 } })),
        ("frontier", json!({ "checkpoint": checkpoint })),
        ("reorganisation", json!({ "step": { "check": { "at": 0 } } })),
        ("carry", json!({ "at": 0 })),
        ("terms_stale", json!(true)),
        ("terms", json!({ "base": 0 })),
        ("repayment", repayment),
    ]
}
