//! From `V117` an accepted multi-leg order's walk carries the settlement of its account's debt once its overlay is
//! applied, a bet sold back a unit. A continuation whose walk carries a debt no unit leaves is refused as malformed
//! before it changes anything, and the continuation it was taken from resumes.

use super::binaries::{V117, settling};
use super::*;
use engine_core::command::Sequenced;
use engine_core::machine::{CommandInput, Continuation, StepError};
use serde_json::{Value, json};

/// A forged edit of the walk on top of a continuation's encoding, named for the assertion.
type Case<'a> = (&'a str, &'a dyn Fn(&mut Value));

/// The engine and the continuation's encoding at the unit boundary where the order's walk carries its debt, the
/// account's one bet sold back and the rest of its debt still to settle.
fn at_debt(before: &Engine, input: &CommandInput) -> (Engine, Value) {
    let mut engine = common::micro::copy(before);
    let sequenced = input.sequenced();
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, input).expect("an honest unit").0;
        let value: Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        let top = value["program"]["work"].as_array().and_then(|work| work.last());
        if top.is_some_and(|top| !top["multi"]["debt"].is_null()) {
            return (engine, value);
        }
        assert!(continuation.halted().is_none(), "the order's walk never carried its debt");
    }
}

/// The multi-order walk on top of `value`.
fn walk(value: &mut Value) -> &mut Value {
    let top = value["program"]["work"].as_array_mut().and_then(|work| work.last_mut()).expect("a walk");
    &mut top["multi"]
}

#[test]
fn a_continuation_carrying_a_debt_no_unit_leaves_is_refused() {
    let (h, client, _, cmd) = settling(V117);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd }, None);
    let (mut engine, taken) = at_debt(&h.engine, &input);
    assert_eq!(walk(&mut taken.clone())["debt"]["account"], json!(client.account), "the order's own debt");
    let cases: [Case; 4] = [
        ("a debt of another account", &|value| {
            walk(value)["debt"]["account"] = json!("0x1111111111111111111111111111111111111111")
        }),
        ("a debt whose sale has tried no market", &|value| walk(value)["debt"]["sale"] = json!({})),
        ("a debt on a walk not accepted", &|value| walk(value)["accepted"] = json!(false)),
        ("a debt before every leg is priced", &|value| {
            walk(value)["priced"].as_array_mut().expect("the priced legs").pop();
        }),
    ];
    let root = engine.state_root();
    for (case, edit) in cases {
        let mut value = taken.clone();
        edit(&mut value);
        let refused = Continuation::decode(&serde_json::to_vec(&value).unwrap())
            .map_err(|_| StepError::Malformed)
            .and_then(|continuation| engine.step(continuation, &input).map(|(_, report)| report));
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    let continuation = Continuation::decode(&serde_json::to_vec(&taken).unwrap()).expect("it decodes");
    engine.step(continuation, &input).expect("the continuation as taken resumes");
}
