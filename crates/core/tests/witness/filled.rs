//! The accounts a command's fills touched, from their witnesses: the continuation commits them by their trees' roots,
//! and each unit proves from the parts of the trees its witness gives, a return to a catch-up boundary's restore point
//! among them. A forged part is refused, and a check whose cursor's subtree is left opaque, or a noted account left
//! out, ends the step with no claim.

use common::close_spread::{rest, trade};
use common::portfolio::{genesis_with_grid, pairs};
use common::weekend::client;
use common::witness::{Proved, copy, prove_command};
use engine_core::Engine;
use engine_core::command::{Command, OrderKind, Sequenced};
use engine_core::eip712::B256;
use engine_core::machine::{
    CommandInput, Continuation, Horizon, StepError, TAIL_UNITS_PER_FILLED_ACCOUNT, TRACE_RESERVE,
};
use engine_core::witness::{Missing, Part, WitnessError};
use serde_json::{Value, json};

use super::forged::{altered, joined, sections};
use super::*;

/// Accounts each long BTC under a grid, each with a sell stop at 99,500, and the price of 99,000 that fires every stop.
fn stops_fired(accounts: u8) -> Harness {
    let mut h = genesis_with_grid(ProtocolVersion::LATEST, pairs(100), 750, 0);
    h.price(BTC, "100000");
    for seed in 1..=accounts {
        let a = client(&mut h, seed, "100000");
        trade(&mut h, &a, BTC, Side::Buy, "0.2", "100000");
        rest(&mut h, &a, BTC, Side::Sell, "0.1", OrderKind::Stop { price: common::f("99500") });
    }
    h.advance(1_000);
    let events = h.price(BTC, "99000");
    let fills = events.iter().filter(|event| matches!(event, Event::Fill(_))).count();
    assert_eq!(fills, usize::from(accounts), "every stop fills: {events:?}");
    h
}

/// The continuation's sets of touched accounts, as its encoding has them.
fn filled(continuation: &engine_core::machine::Continuation) -> Value {
    let value: Value = serde_json::from_slice(&continuation.encode()).unwrap();
    value["filled_accounts"].clone()
}

/// `part` with the deepest branch on `key`'s path given by its children's hashes, as a part that leaves that subtree
/// off its paths gives it: the same root, deciding nothing in it.
fn hidden(part: &Part, key: &B256, depth: usize) -> Part {
    let bit = key[depth / 8] & (0x80 >> (depth % 8)) != 0;
    match part {
        Part::Branch(left, right) => {
            let next = if bit { right } else { left };
            if !matches!(**next, Part::Branch(..)) {
                return Part::Opaque { left: left.hash(), right: right.hash() };
            }
            let hide = |child: &Part| Box::new(hidden(child, key, depth + 1));
            if bit { Part::Branch(left.clone(), hide(right)) } else { Part::Branch(hide(left), right.clone()) }
        }
        other => other.clone(),
    }
}

/// A part's hex as the witness carries it, and back.
fn encoded(part: &Part) -> Value {
    let mut bytes = Vec::new();
    part.encode(&mut bytes);
    json!(format!("0x{}", hex::encode(bytes)))
}

fn decoded(hex_part: &Value) -> Part {
    let bytes = hex::decode(hex_part.as_str().unwrap().trim_start_matches("0x")).unwrap();
    Part::decode(&bytes, &mut 0).unwrap()
}

#[test]
fn every_unit_of_a_price_that_fires_stops_across_accounts_proves_from_the_parts_its_witness_gives() {
    let h = stops_fired(12);
    let price = h.log.last().expect("the price").seq;
    let (mut noting, mut checking) = (0, 0);
    let proved = prove_log(&h.log, |unit| {
        if unit.input.sequenced().seq != price {
            return;
        }
        let before = filled(unit.continuation);
        let after = filled(&unit.outcome.continuation);
        if after["noted"]["count"].as_u64() > before["noted"]["count"].as_u64() {
            noting += 1;
        }
        if unit.outcome.report.phase == Phase::FilledCheck && !before["checking"].is_null() {
            checking += 1;
        }
    });
    assert!(proved.sparse > 0, "{proved:?}");
    assert_eq!(noting, 12, "each stop's fill notes its account in a unit from its witness");
    assert!(checking >= 12, "the check takes each account in a unit from its witness: {checking}");
}

#[test]
fn a_forged_part_is_refused_and_an_opaque_cursor_or_a_noted_account_left_out_ends_the_step() {
    let h = stops_fired(12);
    let (mut forged, mut opaque, mut left_out) = (0, 0, 0);
    prove_log(&h.log, |unit| {
        let (header, engine, markets, part) = sections(unit.witness);
        let given = &header["given"]["filled"];
        if given.is_null() {
            return;
        }
        let step = |header: &Value| {
            catch_unwind(AssertUnwindSafe(|| joined(header, &engine, &markets, &part).step(unit.input)))
        };
        // A leaf of either part changed: the part's root is not the set's.
        for set in ["noted", "checking"] {
            if given[set].is_null() {
                continue;
            }
            let mut header = header.clone();
            header["given"]["filled"][set] = encoded(&altered(&decoded(&given[set])));
            assert_eq!(step(&header).expect("a refusal").err(), Some(WitnessError::Filled), "a forged {set} part");
            forged += 1;
        }
        // The cursor's subtree opaque: the step cannot say which account the check takes next.
        let check = &header["continuation"]["program"]["work"][0]["filled_check"];
        if let (Some(after), false) = (check["after"].as_str(), given["checking"].is_null()) {
            let account: AccountId = serde_json::from_value(json!(after)).unwrap();
            let mut key = [0u8; 32];
            key[..20].copy_from_slice(&account.0);
            let mut header = header.clone();
            header["given"]["filled"]["checking"] = encoded(&hidden(&decoded(&given["checking"]), &key.into(), 0));
            match step(&header) {
                Err(payload) => {
                    assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Filled(account)), "the payload");
                    opaque += 1;
                }
                // The check's last unit takes no account past the cursor.
                Ok(Ok(outcome)) => assert_eq!(outcome.claim, unit.outcome.claim, "a unit that reads no next account"),
                Ok(Err(refused)) => panic!("a refusal where the step should run or end: {refused}"),
            }
        }
        // A unit that notes an account, given no part of the noted accounts' tree.
        let noted = |continuation| filled(continuation)["noted"]["count"].as_u64().unwrap_or(0);
        if noted(&unit.outcome.continuation) > noted(unit.continuation) && !given["noted"].is_null() {
            let mut header = header.clone();
            header["given"]["filled"].as_object_mut().unwrap().remove("noted");
            let payload = step(&header).expect_err("the step ends");
            assert!(matches!(payload.downcast_ref::<Missing>(), Some(Missing::Filled(_))), "the payload");
            left_out += 1;
        }
    });
    assert!(forged > 12 && left_out == 11, "{forged} forged parts, {left_out} noted accounts left out");
    assert!(opaque >= 11, "{opaque} checks with their cursor's subtree opaque");
}

/// A catch-up `Tick` over four rollovers on a book under a grid, whose first boundary fills a resting sell of `a`, with
/// the units at which its last boundary begins, where it keeps its last restore point, and at which the check after its
/// timeline first holds the account, counted at the release's horizon.
struct BoundaryFill {
    h: Harness,
    a: AccountId,
    tick: Sequenced,
    last: u64,
    checking: u64,
}

fn boundary_fill() -> BoundaryFill {
    const DAY: i64 = 86_400_000;
    let mut h = genesis_with_grid(ProtocolVersion::LATEST, pairs(100), 750, 0);
    let a = client(&mut h, 1, "1000000");
    h.price(BTC, "100000");
    trade(&mut h, &a, BTC, Side::Buy, "10", "100000");
    // A quote ages out at the next rollover and lifts BTC's index through a resting sell limit.
    let rollover = h.engine.next_rollover().expect("a rollover is scheduled");
    h.advance_to(rollover - 1_100);
    let quotes = |mids: &[(usize, &str)], ts| {
        mids.iter().map(|(venue, mid)| common::quote(&format!("venue{venue}"), mid, ts)).collect::<Vec<_>>()
    };
    h.cmd(Command::Prices { market: BTC, quotes: quotes(&[(0, "100000"), (1, "99995"), (2, "100090")], h.ts) });
    rest(&mut h, &a, BTC, Side::Sell, "10", OrderKind::Limit { price: common::f("100005") });
    h.advance(900);
    h.cmd(Command::Prices { market: BTC, quotes: quotes(&[(1, "99995"), (2, "100090")], h.ts) });
    h.advance_to(rollover + 3 * DAY + 1);
    let tick = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let input = CommandInput::new(tick.clone(), None);
    let mut run = copy(&h.engine);
    let mut continuation = Continuation::init(tick.seq, tick.ts, input.commitment(), false);
    let (mut last, mut checking) = (None, None);
    while continuation.halted().is_none() {
        let (units, begun) = (continuation.units(), continuation.boundaries_begun());
        let in_check = continuation.frames()[0].phase == Phase::FilledCheck;
        if checking.is_none() && in_check && !filled(&continuation)["checking"].is_null() {
            checking = Some(units);
        }
        continuation = run.step(continuation, &input).expect("a unit").0;
        // A boundary past the first begins at the start of a unit of its own, which keeps its restore point.
        if begun >= 1 && continuation.boundaries_begun() > begun {
            last = Some(units);
        }
    }
    let (last, checking) = (last.expect("a boundary past the first"), checking.expect("a check after the timeline"));
    BoundaryFill { h, a: a.account, tick, last, checking }
}

impl BoundaryFill {
    /// A copy of the book's engine whose guard falls due at `due`, once a boundary's point keeps room for one account.
    fn engine(&self, due: u64) -> Engine {
        let guard_at = due + TAIL_UNITS_PER_FILLED_ACCOUNT;
        let mut engine = copy(&self.h.engine);
        engine.set_horizon(Horizon { units: guard_at + TRACE_RESERVE, reserve: TRACE_RESERVE });
        engine.state_root();
        engine
    }
}

/// A return to the last boundary's restore point checks the account the first boundary filled, which the point keeps,
/// unit by unit on the whole engine and from each unit's witness, the return's among them, as `apply` runs it: with the
/// guard due just after that boundary begins, and due inside the check after the timeline, where the continuation's
/// accounts, all of them being checked, are not the point's. The return's own unit defers and begins the check.
#[test]
fn a_return_to_a_boundary_s_restore_point_checks_the_accounts_its_boundaries_filled() {
    let fill = boundary_fill();
    for (case, due) in
        [("after the last boundary begins", fill.last + 1), ("in the check after the timeline", fill.checking)]
    {
        let (mut lead, mut whole, mut proved) = (fill.engine(due), fill.engine(due), Proved::default());
        let (mut returned, mut checked) = (0, 0);
        let events = prove_command(&mut lead, &mut whole, &fill.tick, false, &mut proved, &mut |unit| {
            if unit.outcome.report.restored.is_some() {
                returned += 1;
                let (from, to) = (filled(unit.continuation), filled(&unit.outcome.continuation));
                assert!(
                    to["noted"].is_null() && to["checking"]["count"] == 1,
                    "{case}: the point's account checked: {to}"
                );
                if due == fill.checking {
                    assert!(from["noted"].is_null() && !from["checking"].is_null(), "{case}: being checked: {from}");
                }
            }
            let value: Value = serde_json::from_slice(&unit.continuation.encode()).unwrap();
            let tasks = value["program"]["work"].as_array().cloned().unwrap_or_default();
            checked += usize::from(tasks.iter().any(|task| task["filled_check"]["count"] == json!(1)));
        });
        assert_eq!(returned, 1, "{case}: the command returns to the boundary's point from its witness: {proved:?}");
        assert!(checked > 0, "{case}: the account its first boundary filled is checked, from its witness");
        let filled = events.iter().any(|e| matches!(e, Event::Fill(f) if f.account == fill.a && !f.liquidation));
        assert!(filled, "{case}: the first boundary fills the resting sell: {events:?}");
        assert!(events.iter().any(|e| matches!(e, Event::CatchUpDeferred { .. })), "{case}: {events:?}");
        assert_eq!(fill.engine(due).apply(&fill.tick).expect("in sequence"), events, "{case}: as apply runs it");
    }
}

/// An engine rebuilt from the state alone, given the last boundary's state and the account its point keeps, returns
/// there and runs to the root `apply` reaches; given the state with no account, it is refused.
#[test]
fn a_rebuilt_engine_returns_to_a_boundary_s_point_given_its_state_and_accounts() {
    let fill = boundary_fill();
    let due = fill.last + 1;
    let mut engine = fill.engine(due);
    let input = CommandInput::new(fill.tick.clone(), None);
    let mut continuation = Continuation::init(fill.tick.seq, fill.tick.ts, input.commitment(), false);
    let mut state = None;
    while continuation.units() < due {
        if continuation.units() == fill.last {
            state = Some(serde_json::to_vec(&engine).expect("the engine encodes"));
        }
        continuation = engine.step(continuation, &input).expect("a unit").0;
    }
    let state = state.expect("stepped past the last boundary's start");
    let mut rebuilt = copy(&engine);
    rebuilt.set_horizon(engine.horizon());
    let none = std::collections::BTreeSet::new();
    assert_eq!(rebuilt.witness_restore(&continuation, &state, &none), Err(StepError::WitnessMismatch));
    rebuilt.witness_restore(&continuation, &state, &[fill.a].into()).expect("the point's state and account");
    let (mut continuation, report) = rebuilt.step(continuation, &input).expect("the return");
    assert!(report.restored.is_some(), "the unit returns to the point");
    while continuation.halted().is_none() {
        continuation = rebuilt.step(continuation, &input).expect("a unit").0;
    }
    let mut applied = fill.engine(due);
    applied.apply(&fill.tick).expect("in sequence");
    assert_eq!(rebuilt.state_root(), applied.state_root());
}
