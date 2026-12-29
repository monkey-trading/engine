//! The accounts a command's fills touched as micro-steps: the continuation commits them by their trees' roots and
//! counts, a unit runs only on an engine that holds the accounts the continuation commits, and a continuation whose
//! sets of them break a rule of their shape is refused before a unit runs.

use engine_core::command::OrderKind;
use engine_core::machine::{CommandInput, Continuation, StepError};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{rest, trade};
use crate::common::micro::{copy, replayed};
use crate::common::portfolio::{genesis_with_grid, pairs};
use crate::common::weekend::client;
use crate::common::{BTC, f};
use crate::tampered::Case;

/// Three accounts long BTC under a grid, each with a sell stop at 99,500, and the price that fires every stop: a
/// continuation of the price once two of the stops' fills have noted their accounts, the engine standing there and the
/// price's input.
fn two_noted() -> (engine_core::Engine, Continuation, CommandInput) {
    let mut h = genesis_with_grid(ProtocolVersion::LATEST, pairs(100), 750, 0);
    h.price(BTC, "100000");
    for seed in 1..=3 {
        let a = client(&mut h, seed, "100000");
        trade(&mut h, &a, BTC, Side::Buy, "0.2", "100000");
        rest(&mut h, &a, BTC, Side::Sell, "0.1", OrderKind::Stop { price: f("99500") });
    }
    h.advance(1_000);
    h.price(BTC, "99000");
    let (price, before) = h.log.split_last().expect("the price");
    let mut engine = replayed(before);
    let input = CommandInput::new(price.clone(), None);
    let mut continuation = Continuation::init(price.seq, price.ts, input.commitment(), false);
    while noted(&continuation)["count"] != 2 {
        assert!(continuation.halted().is_none(), "two stops fill");
        continuation = engine.step(continuation, &input).expect("a unit").0;
    }
    (engine, continuation, input)
}

/// The noted accounts the continuation commits, as its encoding has them.
fn noted(continuation: &Continuation) -> serde_json::Value {
    let value: serde_json::Value = serde_json::from_slice(&continuation.encode()).unwrap();
    value["filled_accounts"]["noted"].clone()
}

/// `continuation` with its noted accounts' `field` set to `value`.
fn with_noted(continuation: &Continuation, field: &str, value: serde_json::Value) -> Continuation {
    let mut encoded: serde_json::Value = serde_json::from_slice(&continuation.encode()).unwrap();
    encoded["filled_accounts"]["noted"][field] = value;
    Continuation::decode(&serde_json::to_vec(&encoded).unwrap()).expect("it decodes")
}

#[test]
fn a_unit_is_refused_on_an_engine_that_does_not_hold_the_accounts_a_fill_touched() {
    let (mut engine, continuation, input) = two_noted();
    // An engine decoded from its state holds none of them.
    let refused = copy(&engine).step(continuation.clone(), &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Untouched), "an engine decoded after a fill");
    // A continuation committing another tree, or another count, than the accounts the engine holds.
    let other_root = with_noted(&continuation, "root", serde_json::json!(format!("0x{}", "11".repeat(32))));
    let refused = engine.step(other_root, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Untouched), "another root");
    let other_count = with_noted(&continuation, "count", serde_json::json!(3));
    let refused = engine.step(other_count, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Untouched), "another count");
    engine.step(continuation, &input).expect("the genuine continuation goes on");
}

/// The price's continuation stepped on from `two_noted` to the check after its fills, with the check on top having
/// checked one of its three accounts.
fn checking(
    engine: &mut engine_core::Engine,
    mut continuation: Continuation,
    input: &CommandInput,
) -> serde_json::Value {
    loop {
        continuation = engine.step(continuation, input).expect("a unit").0;
        let value: serde_json::Value = serde_json::from_slice(&continuation.encode()).unwrap();
        let work = value["program"]["work"].as_array().cloned().unwrap_or_default();
        if work.len() == 1 && work[0]["filled_check"]["at"] == 1 {
            return value;
        }
        assert!(continuation.halted().is_none(), "the check takes its first account");
    }
}

/// `value` as a continuation, stepped on `engine`.
fn stepped(engine: &mut engine_core::Engine, value: &serde_json::Value, input: &CommandInput) -> Result<(), StepError> {
    let continuation = Continuation::decode(&serde_json::to_vec(value).unwrap()).expect("it decodes");
    engine.step(continuation, input).map(drop)
}

#[test]
fn a_continuation_whose_touched_accounts_break_their_shape_is_refused() {
    let (mut engine, continuation, input) = two_noted();
    let base: serde_json::Value = serde_json::from_slice(&continuation.encode()).unwrap();
    let some_root = serde_json::json!(format!("0x{}", "11".repeat(32)));
    let zero_root = serde_json::json!(format!("0x{}", "00".repeat(32)));
    let fills: [Case; 4] = [
        ("noted accounts at the empty tree's root", &|value| {
            value["filled_accounts"]["noted"]["root"] = zero_root.clone();
        }),
        ("no noted account at another root", &|value| {
            value["filled_accounts"]["noted"] = serde_json::json!({ "root": some_root, "count": 0 });
        }),
        ("accounts checked with no check under way", &|value| {
            value["filled_accounts"]["checking"] = serde_json::json!({ "root": some_root, "count": 1 });
        }),
        ("no account at a restore point at another root", &|value| {
            value["guard"]["init"]["filled_accounts"] = serde_json::json!({ "root": some_root, "count": 0 });
        }),
    ];
    for (case, edit) in fills {
        let mut value = base.clone();
        edit(&mut value);
        assert_eq!(stepped(&mut engine, &value, &input), Err(StepError::Malformed), "{case}");
    }
    let base = checking(&mut engine, continuation, &input);
    let check = base["program"]["work"][0].clone();
    let after = check["filled_check"]["after"].clone();
    let level = check["filled_check"]["level_bps"].clone();
    let other = serde_json::json!(format!("0x{}", "ee".repeat(20)));
    let close_out = |account: &serde_json::Value| serde_json::json!({ "close_out": { "account": account, "context": { "price": { "level_bps": level } } } });
    let checks: [Case; 4] = [
        ("a check counting other accounts than it walks", &|value| {
            value["program"]["work"][0]["filled_check"]["count"] = 4.into();
        }),
        ("a check that took an account but names none", &|value| {
            value["program"]["work"][0]["filled_check"].as_object_mut().unwrap().remove("after");
        }),
        ("a check that took no account but names one", &|value| {
            value["program"]["work"][0]["filled_check"]["at"] = 0.into();
        }),
        ("a close-out under a check of another account than the check took", &|value| {
            value["program"]["work"] = serde_json::json!([check, close_out(&other)]);
        }),
    ];
    for (case, edit) in checks {
        let mut value = base.clone();
        edit(&mut value);
        assert_eq!(stepped(&mut engine, &value, &input), Err(StepError::Malformed), "{case}");
    }
    stepped(&mut engine, &base, &input).expect("the genuine continuation goes on");
    // A close-out under the check of the account it took is one a unit resumes from.
    let (mut engine, continuation, input) = two_noted();
    let mut value = checking(&mut engine, continuation, &input);
    value["program"]["work"] = serde_json::json!([check, close_out(&after)]);
    stepped(&mut engine, &value, &input).expect("a close-out of the account the check took resumes");
}
