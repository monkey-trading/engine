//! A continuation naming a custody walk no unit can go on from is refused before it changes anything: each case edits
//! an honest continuation at the walk's dispatch, and the walk an honest unit leaves steps.

use alloy_primitives::B256;
use engine_core::command::{Command, Sequenced};
use engine_core::deposits::{CustodyCheckpoint, DepositReceipt};
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};
use serde_json::{Value, json};

use crate::common::close_spread::trade;
use crate::common::events::fills;
use crate::common::micro::{at_phase, copy, with_walk};
use crate::common::{BTC, Harness};
use crate::reorg::{credit, credited_deposits, moved, moves, receipt, rejected, revision};
use crate::{FRONTIER_BLOCK, populated};

/// A named change to a continuation's walk.
pub(crate) type Case<'a> = (&'a str, Value);

/// Checks each case's walk in `local`, set on `honest`, is refused, changing nothing, and `fits` steps.
pub(crate) fn refused(
    engine: &mut engine_core::Engine,
    input: &CommandInput,
    honest: &Continuation,
    local: &str,
    cases: &[Case<'_>],
    fits: &Value,
) {
    let root = engine.state_root();
    for (case, walk) in cases {
        let refused = engine.step(with_walk(honest, local, walk), input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    engine.step(with_walk(honest, local, fits), input).expect("a walk a unit can go on from");
}

/// `cmd` as `h`'s next command, and a copy of `h`'s engine at its dispatch.
pub(crate) fn at_dispatch(h: &Harness, cmd: Command) -> (engine_core::Engine, CommandInput, Continuation) {
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd }, None);
    let honest = at_phase(&mut engine, &input, Phase::Dispatch);
    (engine, input, honest)
}

#[test]
fn a_frontier_advance_no_unit_can_go_on_from_is_refused() {
    let (mut h, _) = populated(ProtocolVersion::LATEST, 10);
    let block = FRONTIER_BLOCK + 4;
    for record in h.engine.unfinalised_deposit_records(0, block) {
        let finalise = engine_core::deposits::DepositUpdate::Finalise {
            receipt: record.receipt,
            observed_at_seq: record.updated_at_seq,
        };
        h.cmd(Command::CustodyDeposit(Box::new(finalise)));
    }
    let checkpoint = CustodyCheckpoint { block, block_hash: B256::repeat_byte(0x60), deposit_count: 6 };
    let other = CustodyCheckpoint { deposit_count: 7, ..checkpoint };
    let (mut engine, input, honest) = at_dispatch(&h, Command::CustodyFinalised(checkpoint));
    // A refresh beside the advance, which an honest unit starts only once the advance is done.
    let base = engine.custody_checkpoint().map_or(0, |checkpoint| checkpoint.deposit_count);
    let advancing = with_walk(&honest, "frontier", &json!({ "checkpoint": checkpoint }));
    let both = with_walk(&advancing, "terms", &json!({ "base": base }));
    assert_eq!(engine.step(both, &input).map(|(_, report)| report), Err(StepError::Malformed));
    let cases: [Case<'_>; 1] = [("an advance to another frontier than the command's", json!({ "checkpoint": other }))];
    refused(&mut engine, &input, &honest, "frontier", &cases, &json!({ "checkpoint": checkpoint }));
    // Once the advance has covered ids 2 to 5, its refresh forgets the missing ids 1 to 5 below the new base, then each
    // id's principal, one a unit: a naming before that is done is refused, though it names the first gap from the base,
    // id 6, below the cursor one past the highest live id, 13, with the exclusion at it.
    let (mut engine, input, honest) = at_dispatch(&h, Command::CustodyFinalised(checkpoint));
    let (pruning, refresh) = until_walk(&mut engine, &input, honest, "terms", |walk| walk.is_object());
    assert_eq!(refresh, json!({ "base": 6 }), "the refresh has forgotten the ids, not yet their principal");
    let named = json!({ "base": 6, "cursor": 14, "next": 7, "run_end": 6, "gaps": [6], "named": "0" });
    let cases: [Case<'_>; 1] =
        [("a naming before what lies below the base is forgotten", json!({ "base": 6, "naming": named }))];
    refused(&mut engine, &input, &pruning, "terms", &cases, &refresh);
    // A frontier past a receipt still unfinalised, which the first unit refuses with no walk.
    let past = CustodyCheckpoint { block: FRONTIER_BLOCK + 8, ..checkpoint };
    let (mut engine, input, honest) = at_dispatch(&h, Command::CustodyFinalised(past));
    let cases: [Case<'_>; 1] = [("an advance the rules refuse", json!({ "checkpoint": past }))];
    refused(&mut engine, &input, &honest, "frontier", &cases, &Value::Null);
}

#[test]
fn a_reorganisation_no_unit_can_go_on_from_is_refused() {
    let (h, [first, second], [first_old, second_old]) = credited_deposits(ProtocolVersion::LATEST, false);
    let (first_new, second_new) = (moved(&first_old, 1, 0xc1), moved(&second_old, 0, 0xc2));
    let batch = moves(&h, [(&first_old, &first_new, first.account), (&second_old, &second_new, second.account)]);
    let (mut engine, input, honest) = at_dispatch(&h, Command::CustodyReorganisation { moves: batch.clone() });
    let cases: [Case<'_>; 4] = [
        ("a check past the last move", json!({ "step": { "check": { "at": 3 } } })),
        ("a pending move the command does not name", json!({ "pending": [5], "step": { "conflicts": { "at": 0 } } })),
        (
            "a plan whose move is not pending",
            json!({ "pending": [0], "plans": [{ "at": 1 }], "step": { "plan": { "at": 1 } } }),
        ),
        (
            "a replacement recorded while its orphan is live",
            json!({ "plans": [{ "at": 0 }, { "at": 1 }], "step": { "replacements": { "at": 0 } } }),
        ),
    ];
    refused(&mut engine, &input, &honest, "reorganisation", &cases, &json!({ "step": { "check": { "at": 0 } } }));
    // Each stage that acts on a move holds the plan, repayment or account it reads to what the state gives, from
    // here, where every move is planned: neither receipt changes its credit.
    let held = json!({ "payer": null, "reason": "source_unavailable" });
    let repayment =
        json!({ "account": first.account, "transaction": "0x01", "principal": "10", "step": { "find": { "at": 0 } } });
    let planned = |step: Value, plans: Value| json!({ "plans": plans, "step": step });
    let honest_plans = json!([{ "at": 0 }, { "at": 1 }]);
    let rollback =
        |failed: u64| json!({ "rollback": { "at": 0, "failed": failed, "reason": { "kind": "invalid_receipt" } } });
    let stages: [(&str, Value, Value); 5] = [
        (
            "a refusal of a move the command does not name",
            planned(rollback(5), honest_plans.clone()),
            planned(rollback(1), honest_plans.clone()),
        ),
        (
            "a plan the move does not read now",
            planned(json!({ "cash": { "at": 0 } }), json!([{ "at": 0, "new": held }, { "at": 1 }])),
            planned(json!({ "cash": { "at": 0 } }), honest_plans.clone()),
        ),
        (
            "an orphan reversed with a hold it does not have",
            planned(json!({ "orphans": { "at": 0 } }), json!([{ "at": 0, "old": held }, { "at": 1 }])),
            planned(json!({ "orphans": { "at": 0 } }), honest_plans.clone()),
        ),
        (
            "a repayment for a move that keeps its credit",
            planned(json!({ "settle": { "at": 0, "repayment": repayment } }), honest_plans.clone()),
            planned(json!({ "settle": { "at": 0 } }), honest_plans.clone()),
        ),
        (
            "a close-out of an account that does not exist",
            json!({ "plans": honest_plans, "debited": [AccountId([9; 20])], "step": { "close_outs": {} } }),
            json!({ "plans": honest_plans, "debited": [first.account], "step": { "close_outs": {} } }),
        ),
    ];
    for (case, walk, fits) in stages {
        let (mut engine, input, honest) = at_dispatch(&h, Command::CustodyReorganisation { moves: batch.clone() });
        refused(&mut engine, &input, &honest, "reorganisation", &[(case, walk)], &fits);
    }
}

#[test]
fn an_exit_terms_refresh_no_unit_can_go_on_from_is_refused() {
    // A frontier past every receipt: the refresh at its end forgets each missing run and principal below the new
    // base, one a unit.
    let (mut h, _) = populated(ProtocolVersion::LATEST, 10);
    let block = FRONTIER_BLOCK + 25;
    let records = h.engine.unfinalised_deposit_records(0, block);
    let count = records.iter().map(|record| record.receipt.deposit_id + 1).max().expect("receipts below the block");
    for record in records {
        let finalise = engine_core::deposits::DepositUpdate::Finalise {
            receipt: record.receipt,
            observed_at_seq: record.updated_at_seq,
        };
        h.cmd(Command::CustodyDeposit(Box::new(finalise)));
    }
    let checkpoint = CustodyCheckpoint { block, block_hash: B256::repeat_byte(0x60), deposit_count: count };
    let (mut engine, input, at_start) = at_dispatch(&h, Command::CustodyFinalised(checkpoint));
    let stale: [Case<'_>; 1] = [("a change noted with no reorganisation under way", json!(true))];
    refused(&mut copy(&engine), &input, &at_start, "terms_stale", &stale, &json!(false));
    let (pruning, refresh) = until_walk(&mut engine, &input, at_start, "terms", |walk| walk.is_object());
    let cases: [Case<'_>; 2] = [
        ("a refresh from another base", json!({ "base": count - 1 })),
        ("a crossing before what lies below the base is forgotten", json!({ "base": count, "crossing": {} })),
    ];
    refused(&mut engine, &input, &pruning, "terms", &cases, &refresh);
    // A refresh for a command that changes no receipt.
    let (mut engine, input, honest) = at_dispatch(&h, Command::Tick);
    let cases: [Case<'_>; 1] = [("a refresh for a tick", json!({ "base": 1 }))];
    refused(&mut engine, &input, &honest, "terms", &cases, &Value::Null);
}

#[test]
fn an_exit_terms_crossing_no_unit_can_go_on_from_is_refused() {
    // The highest receipt moves to a free low id, so the refresh crosses each principal recorded between them.
    let mut h = crate::support::harness(ProtocolVersion::LATEST);
    let client = crate::common::Client::new(0x51);
    crate::common::close_spread::attest(&mut h, &client);
    let receipts: Vec<_> =
        (0..=12).map(|id| receipt(id, 1_000 + id, 0xa0, 0x10 + id as u8, client.account, "10")).collect();
    for deposit in &receipts {
        assert_eq!(rejected(&credit(&mut h, deposit, client.account)), None);
    }
    for deposit in &receipts[1..12] {
        let observed_at_seq = revision(&h, deposit);
        let reverse = engine_core::deposits::DepositUpdate::Reverse { receipt: deposit.clone(), observed_at_seq };
        assert_eq!(rejected(&h.cmd(Command::CustodyDeposit(Box::new(reverse)))), None);
    }
    let batch = moves(&h, [(&receipts[12], &moved(&receipts[12], 1, 0xc1), client.account)]);
    let (mut engine, input, at_start) = at_dispatch(&h, Command::CustodyReorganisation { moves: batch });
    let crossing = |walk: &Value| !walk["crossing"]["after"].is_null();
    let (honest, refresh) = until_walk(&mut engine, &input, at_start, "terms", crossing);
    let edited = |field: &str, value: Value| {
        let mut walk = refresh.clone();
        walk["crossing"][field] = value;
        walk
    };
    let cases: [Case<'_>; 4] = [
        ("a crossing with a sum and no principal crossed", edited("after", Value::Null)),
        ("a crossing towards another than the highest live id", edited("to", json!(0))),
        ("a crossing resumed below the ids the move crosses", edited("after", json!(1))),
        ("a negative sum crossed", edited("crossed", json!("-1"))),
    ];
    refused(&mut engine, &input, &honest, "terms", &cases, &refresh);
}

#[test]
fn a_naming_while_the_exclusion_moves_is_refused() {
    // Over the populated receipts, a credit at id 15 and its reversal leave its principal past the highest live id, 13,
    // so a credit at id 20 crosses it: its refresh's first unit takes it, a unit before the crossing ends.
    let (mut h, client) = populated(ProtocolVersion::LATEST, 10);
    let fifteenth = crate::deposit(15, FRONTIER_BLOCK + 30, &client);
    assert_eq!(rejected(&h.cmd(crate::credit_command(&fifteenth))), None);
    crate::reverse(&mut h, &fifteenth);
    let cmd = crate::credit_command(&crate::deposit(20, FRONTIER_BLOCK + 31, &client));
    let (mut engine, input, at_start) = at_dispatch(&h, cmd);
    let crossing = |walk: &Value| !walk["crossing"]["after"].is_null();
    let (honest, refresh) = until_walk(&mut engine, &input, at_start, "terms", crossing);
    assert_eq!(refresh["crossing"]["after"], json!(15), "the first unit crosses id 15's principal: {refresh}");
    // A naming of the first gap from the base, id 1, below the cursor one past the new highest live id, 20, refused
    // while the exclusion has not reached that id.
    let named = json!({ "base": 1, "cursor": 21, "next": 2, "run_end": 1, "gaps": [1], "named": "0" });
    let cases: [Case<'_>; 1] =
        [("a naming while the exclusion moves", json!({ "base": refresh["base"], "naming": named }))];
    refused(&mut engine, &input, &honest, "terms", &cases, &refresh);
}

/// Steps `engine` from `continuation` until its walk in `local` is one `found` picks: that continuation and walk.
pub(crate) fn until_walk(
    engine: &mut engine_core::Engine,
    input: &CommandInput,
    mut continuation: Continuation,
    local: &str,
    found: impl Fn(&Value) -> bool,
) -> (Continuation, Value) {
    loop {
        let encoded: Value = serde_json::from_slice(&continuation.encode()).expect("it encodes as JSON");
        let walk = &encoded["program"]["locals"][local];
        if found(walk) {
            return (continuation, walk.clone());
        }
        assert!(continuation.halted().is_none(), "the command halts before its walk in {local} is found");
        continuation = engine.step(continuation, input).expect("an honest unit").0;
    }
}

#[test]
fn a_repayment_no_unit_can_go_on_from_is_refused() {
    let (mut h, [_, second], [_, second_old]) = credited_deposits(ProtocolVersion::LATEST, true);
    let sold = trade(&mut h, &second, BTC, Side::Sell, "0.05", "97000");
    assert_eq!(fills(&sold).len(), 1, "{sold:?}");
    let observed_at_seq = revision(&h, &second_old);
    let reverse = engine_core::deposits::DepositUpdate::Reverse { receipt: second_old.clone(), observed_at_seq };
    assert_eq!(rejected(&h.cmd(Command::CustodyDeposit(Box::new(reverse)))), None);
    let second_new = DepositReceipt { block: 9_020, block_hash: B256::repeat_byte(0xc5), ..second_old.clone() };
    let deposit = engine_core::access::receipt_access_deposit(&second_new, Some(second.account));
    let hash = engine_core::eip712::deposit_screening_hash(&deposit);
    let evidence = crate::common::close_spread::evidence(&h, hash, deposit.account, deposit.payer);
    let cmd = Command::AccessCustodyDeposit { receipt: second_new, payer: Some(second.account), evidence };
    let (mut engine, input, at_credit) = at_dispatch(&h, cmd);
    // The unit that credits the deposit starts its repayment, which the next unit goes on with.
    let (honest, _) = engine.step(at_credit, &input).expect("the credit");
    let encoded: Value = serde_json::from_slice(&honest.encode()).expect("it encodes as JSON");
    let repayment = encoded["program"]["locals"]["repayment"].clone();
    assert!(repayment.is_object(), "the credit's repayment is under way: {encoded}");
    let edited = |field: &str, value: Value| {
        let mut walk = repayment.clone();
        walk[field] = value;
        walk
    };
    let principal = repayment["principal"].clone();
    let cases: [Case<'_>; 6] = [
        ("a repayment for another account", edited("account", json!(AccountId([9; 20])))),
        ("a repayment of another principal", edited("principal", json!("999"))),
        ("a search past the kept deposits", edited("step", json!({ "find": { "at": 5 } }))),
        (
            "a repayment that has paid before it takes its first deposit",
            edited("step", json!({ "repay": { "index": 0, "at": 0, "paid": principal, "left": "0" } })),
        ),
        (
            "a move down at the deposit released",
            edited("step", json!({ "shift": { "index": 0, "at": 0, "paid": "0", "released": "0" } })),
        ),
        (
            "a move down past the kept deposits",
            edited("step", json!({ "shift": { "index": 0, "at": 1, "paid": "0", "released": "0" } })),
        ),
    ];
    refused(&mut engine, &input, &honest, "repayment", &cases, &repayment);
}
