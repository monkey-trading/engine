//! In protocol version `V119` and later, every unit of a custody command proves from its witness. Each reaches the
//! claim that the whole engine reaches. The commands are credits, screened and not, a reversal, a replacement and a
//! frontier's advance. They also include a reorganisation's moves, and a credit that repays the write-offs kept against
//! its deposit. Each ends with the exit terms' refresh, and the exit terms' totals move with the pending and held
//! deposits.
//!
//! A witness that leaves out a custody entry it gives is rejected, or reaches the same claim. A witness without the
//! exit terms, or with other totals, is rejected. A frontier's advance that passes the trace horizon returns to its
//! start from its witness.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use alloy_primitives::B256;
use engine_core::Fixed;
use engine_core::access::receipt_access_deposit;
use engine_core::command::{Command, Sequenced};
use engine_core::deposits::{DepositReceipt, DepositUpdate};
use engine_core::eip712::deposit_screening_hash;
use engine_core::event::Event;
use engine_core::guest::{Binding, Inputs, Selection};
use engine_core::machine::{CommandInput, Horizon, Phase, TRACE_RESERVE};
use engine_core::merkle::exit_terms_key;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use engine_core::witness::WitnessError;

use crate::common::BTC;
use crate::common::close_spread::trade;
use crate::common::events::fills;
use crate::common::witness::{Proved, Unit, copy, prove_command, prove_log, quiet_missing};
use crate::frontier::finalised_through;
use crate::reorg::{credit, credited_deposits, moved, moves, receipt, rejected, reorganise, replace, revision};
use crate::{FRONTIER_BLOCK, Harness, populated};

#[test]
fn every_unit_of_credits_a_reversal_a_replacement_and_a_frontier_advance_proves_from_its_witness() {
    let h = credits_and_a_frontier_advance();
    let mut kinds = BTreeSet::new();
    let proved = prove_log(&h.log, |unit| _ = kinds.insert(kind(&unit.input.sequenced().cmd)));
    assert_proved(&proved);
    for kind in ["access_custody_deposit", "credit", "reverse", "access_custody_replacement", "custody_finalised"] {
        assert!(kinds.contains(kind), "no {kind} unit proved from its witness: {kinds:?}");
    }
}

#[test]
fn every_unit_of_a_repayment_and_a_reorganisation_proves_from_its_witness() {
    let h = a_repayment_and_a_reorganisation();
    let mut kinds = BTreeSet::new();
    let proved = prove_log(&h.log, |unit| _ = kinds.insert(kind(&unit.input.sequenced().cmd)));
    assert_proved(&proved);
    for kind in ["reverse", "access_custody_deposit", "custody_reorganisation"] {
        assert!(kinds.contains(kind), "no {kind} unit proved from its witness: {kinds:?}");
    }
}

#[test]
fn every_unit_of_a_move_that_crosses_each_recorded_principal_proves_from_its_witness() {
    let h = a_crossing_move();
    let mut moves = 0;
    let proved =
        prove_log(&h.log, |unit| moves += u64::from(kind(&unit.input.sequenced().cmd) == "custody_reorganisation"));
    assert_proved(&proved);
    assert!(moves > 39, "a unit a principal crossed: {moves}");
}

#[test]
fn a_custody_witness_missing_any_member_it_gives_is_refused_or_reaches_the_same_claim() {
    quiet_missing();
    let (mut dropped, mut refused) = (0, 0);
    for h in [credits_and_a_frontier_advance(), a_repayment_and_a_reorganisation(), a_crossing_move()] {
        prove_log(&h.log, |unit| {
            if unit.outcome.report.phase != Phase::Dispatch || kind(&unit.input.sequenced().cmd) == "other" {
                return;
            }
            let (tried, kept) = omissions(unit);
            dropped += tried;
            refused += kept;
        });
    }
    assert!(dropped > 200 && refused * 10 > dropped * 9, "{refused} of {dropped} omissions refused");
}

#[test]
fn a_custody_witness_without_the_exit_terms_or_with_other_totals_is_refused() {
    let h = credits_and_a_frontier_advance();
    let mut forged = 0;
    prove_log(&h.log, |unit| {
        let without = unit.witness.with_terms(|terms| *terms = None).step(unit.input);
        assert!(matches!(without, Err(WitnessError::Malformed(_))), "{without:?}");
        let shifted = unit.witness.with_terms(|terms| {
            let terms = terms.as_mut().expect("the witness gives the exit terms");
            terms.pending += Fixed::from_int(1);
        });
        let shifted = shifted.step(unit.input);
        assert_eq!(shifted.err(), Some(WitnessError::LeafMismatch(exit_terms_key())));
        forged += 1;
    });
    assert!(forged > 100, "{forged} units forged");
}

#[test]
fn a_deposit_at_a_receipts_reference_proves_from_its_witness_and_needs_the_receipt() {
    quiet_missing();
    let mut h = crate::support::harness(ProtocolVersion::LATEST);
    let client = crate::Client::new(0x51);
    crate::common::close_spread::attest(&mut h, &client);
    // A receipt held for its missing payer, a receipt credited, and a receipt credited and then reversed.
    let held = receipt(0, 1_000, 0xa0, 0x10, client.account, "10");
    let deposit = receipt_access_deposit(&held, None);
    let evidence = crate::common::close_spread::evidence(&h, deposit_screening_hash(&deposit), deposit.account, None);
    h.cmd(Command::AccessCustodyDeposit { receipt: held.clone(), payer: None, evidence });
    let credited = receipt(1, 1_001, 0xa1, 0x11, client.account, "10");
    let reversed = receipt(2, 1_002, 0xa2, 0x12, client.account, "10");
    for receipt in [&credited, &reversed] {
        assert_eq!(rejected(&credit(&mut h, receipt, client.account)), None);
    }
    let observed_at_seq = revision(&h, &reversed);
    let reverse = DepositUpdate::Reverse { receipt: reversed.clone(), observed_at_seq };
    assert_eq!(rejected(&h.cmd(Command::CustodyDeposit(Box::new(reverse)))), None);
    // A payerless deposit at each receipt's reference holds a deposit there without reading the receipt, which sets
    // that deposit's leaf.
    for receipt in [&held, &credited, &reversed] {
        let chain_ref = receipt.reference();
        h.cmd(Command::Deposit { account: client.account, amount: Fixed::from_int(10), chain_ref });
    }
    let mut refusals = BTreeMap::new();
    let proved = prove_log(&h.log, |unit| {
        let Command::Deposit { chain_ref, .. } = &unit.input.sequenced().cmd else { return };
        if unit.outcome.report.phase != Phase::Dispatch {
            return;
        }
        let pruned = unit.witness.without(&["deposits", chain_ref]).expect("the witness gives the receipt");
        let refusal = match catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input))) {
            Ok(Err(WitnessError::Omitted(_))) => "omitted",
            Ok(Err(WitnessError::LeafMismatch(_))) => "mismatch",
            other => panic!("a witness without the receipt at {chain_ref}: {:?}", other.map(|step| step.err())),
        };
        refusals.insert(chain_ref.clone(), refusal);
    });
    assert_eq!(proved.custody, 0, "every custody unit proves from its witness: {proved:?}");
    // A deposit already held fails the leaf check; the step requires the receipt of a deposit it newly holds.
    let expected =
        [(held.reference(), "mismatch"), (credited.reference(), "omitted"), (reversed.reference(), "omitted")];
    assert_eq!(refusals, BTreeMap::from(expected));
}

#[test]
fn a_frontier_advance_the_horizon_refuses_returns_to_its_start_from_its_witness() {
    let (mut h, _) = populated(ProtocolVersion::LATEST, 30);
    let checkpoint = finalised_through(&mut h, FRONTIER_BLOCK + 15);
    let advance = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::CustodyFinalised(checkpoint) };
    // The guard falls due inside the advance's walk over the receipts, which its dispatch starts at unit 13.
    let engine = || {
        let mut engine = copy(&h.engine);
        engine.set_horizon(Horizon { units: 20 + TRACE_RESERVE, reserve: TRACE_RESERVE });
        engine.state_root();
        engine
    };
    let (mut lead, mut whole, mut proved) = (engine(), engine(), Proved::default());
    let mut returned = 0;
    let events = prove_command(&mut lead, &mut whole, &advance, false, &mut proved, &mut |unit| {
        returned += u64::from(unit.outcome.report.restored.is_some());
    });
    assert_eq!(returned, 1, "the advance returns to its start from its witness: {proved:?}");
    assert!(events.iter().any(|event| matches!(event, Event::TraceHorizonRefused { .. })), "{events:?}");
    assert_eq!(proved.custody, 0, "{proved:?}");
    assert_eq!(whole.custody_checkpoint(), h.engine.custody_checkpoint(), "the refused advance moves nothing");
}

/// Writes custody commands' guest inputs into `CUSTODY_GUEST_INPUTS`, for their cycles in SP1's executor
/// (`engine-guest execute`, `guest/README.md`). For each kind of custody command, it takes the command with the most
/// dispatch units. It writes that command's first dispatch unit, the one that reads the most entries and the last. Each
/// input sits beside its native statement, in a directory for its session and command.
#[test]
#[ignore = "writes guest inputs for SP1's executor"]
fn writes_each_custody_kinds_guest_inputs() {
    let out = PathBuf::from(std::env::var("CUSTODY_GUEST_INPUTS").expect("CUSTODY_GUEST_INPUTS names a directory"));
    let sessions = [
        ("credits", credits_and_a_frontier_advance()),
        ("moves", a_repayment_and_a_reorganisation()),
        ("crossing", a_crossing_move()),
    ];
    for (name, h) in sessions {
        let mut units: BTreeMap<(&str, u64), Vec<Stepped>> = BTreeMap::new();
        prove_log(&h.log, |unit| {
            let kind = kind(&unit.input.sequenced().cmd);
            if unit.outcome.report.phase == Phase::Dispatch && kind != "other" {
                let reads = unit.outcome.report.reads.reads.len();
                units.entry((kind, unit.input.sequenced().seq)).or_default().push((unit.continuation.units(), reads));
            }
        });
        // Each kind's command of the most dispatch units.
        let mut longest: BTreeMap<&str, (u64, &Vec<Stepped>)> = BTreeMap::new();
        for ((kind, seq), units) in &units {
            if longest.get(kind).is_none_or(|(_, held)| held.len() < units.len()) {
                longest.insert(kind, (*seq, units));
            }
        }
        let mut kinds: BTreeMap<u64, &str> = BTreeMap::new();
        let mut at = BTreeSet::new();
        for (kind, (seq, units)) in longest {
            kinds.insert(seq, kind);
            let widest = units.iter().max_by_key(|(_, reads)| *reads).expect("a unit");
            at.extend([units[0], *widest, units[units.len() - 1]].map(|(unit, _)| (seq, unit)));
        }
        let mut inputs = Inputs::new(Selection::At(at));
        for sequenced in &h.log {
            let input = CommandInput::new(sequenced.clone(), None);
            for step in inputs.command(&input, sequenced.seq % 2 == 1, Binding::default()).expect("the inputs") {
                let dir = out.join(name).join(kinds[&sequenced.seq]);
                std::fs::create_dir_all(&dir).expect("the inputs' directory");
                std::fs::write(dir.join(step.name()), &step.input).expect("an input");
                std::fs::write(dir.join(format!("{}.statement", step.name())), &step.statement).expect("a statement");
                println!("{name}/{}/{}", kinds[&sequenced.seq], step.name());
            }
        }
        inputs.finish().expect("every unit named");
    }
}

/// A dispatch unit, by its place in its command, with the reads it made.
type Stepped = (u64, usize);

/// Returns how many custody members of `unit`'s witness it left out, one at a time, and how many of those witnesses the
/// step rejected. A witness the step does not reject must reach the same claim.
fn omissions(unit: &Unit<'_>) -> (u64, u64) {
    let custody = [
        "custody_indexes",
        "deposits",
        "deposit_transactions",
        "legacy_deposits",
        "pending_deposits",
        "held_deposits",
        "reversed_deposits",
    ];
    let (mut tried, mut refused) = (0, 0);
    for path in unit.witness.members() {
        if !custody.contains(&path[0].as_str()) {
            continue;
        }
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        let Some(pruned) = unit.witness.without(&path) else { continue };
        tried += 1;
        match catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input))) {
            Ok(Ok(outcome)) => assert_eq!(outcome.claim, unit.outcome.claim, "without {path:?}"),
            Ok(Err(_)) | Err(_) => refused += 1,
        }
    }
    (tried, refused)
}

/// Holds a custody session's proof to every unit from its witness, some of which moved the exit terms.
fn assert_proved(proved: &Proved) {
    assert_eq!(proved.custody, 0, "every custody unit proves from its witness: {proved:?}");
    assert!(proved.sparse > 100 && proved.terms > 0, "{proved:?}");
}

/// Thirty receipts above the frontier, credited screened and not, some reversed and credited again; the receipt at
/// vault id 7 moved to the free id 6; and the frontier advanced over the first fifteen blocks.
fn credits_and_a_frontier_advance() -> Harness {
    let (mut h, client) = populated(ProtocolVersion::LATEST, 30);
    let orphan = receipt_at(&h, 7);
    let replacement = moved(&orphan, 6, 0xc1);
    let observed_at_seq = revision(&h, &orphan);
    assert_eq!(rejected(&replace(&mut h, &orphan, observed_at_seq, &replacement, client.account)), None);
    let checkpoint = finalised_through(&mut h, FRONTIER_BLOCK + 15);
    let events = h.cmd(Command::CustodyFinalised(checkpoint));
    assert!(events.is_empty(), "{events:?}");
    h
}

/// Two credited deposits, the second's account selling its long at a loss before its deposit is reversed and credited
/// again, which repays the write-off, then the first deposit moved to another vault id.
fn a_repayment_and_a_reorganisation() -> Harness {
    let (mut h, [first, second], [first_old, second_old]) = credited_deposits(ProtocolVersion::LATEST, true);
    let sold = trade(&mut h, &second, BTC, Side::Sell, "0.05", "97000");
    assert_eq!(fills(&sold).len(), 1, "{sold:?}");
    let observed_at_seq = revision(&h, &second_old);
    let reverse = DepositUpdate::Reverse { receipt: second_old.clone(), observed_at_seq };
    assert_eq!(rejected(&h.cmd(Command::CustodyDeposit(Box::new(reverse)))), None);
    let again = DepositReceipt { block: 9_020, block_hash: B256::repeat_byte(0xc5), ..second_old };
    let events = credit(&mut h, &again, second.account);
    assert!(events.iter().any(|event| matches!(event, Event::WriteOffRepaid { .. })), "{events:?}");
    let batch = moves(&h, [(&first_old, &moved(&first_old, 5, 0xc1), first.account)]);
    assert_eq!(rejected(&reorganise(&mut h, batch)), None);
    h
}

/// A client's deposits at vault ids 0 to 40, those between the first and the last reversed, each leaving its principal
/// recorded at its id, then the highest moved to the free id 1, which takes the highest live id past every principal.
fn a_crossing_move() -> Harness {
    let mut h = crate::support::harness(ProtocolVersion::LATEST);
    let client = crate::Client::new(0x51);
    crate::common::close_spread::attest(&mut h, &client);
    let receipts: Vec<_> =
        (0..=40).map(|id| receipt(id, 1_000 + id, 0xa0, 0x10 + id as u8, client.account, "10")).collect();
    for deposit in &receipts {
        assert_eq!(rejected(&credit(&mut h, deposit, client.account)), None);
    }
    for deposit in &receipts[1..40] {
        let observed_at_seq = revision(&h, deposit);
        let reverse = DepositUpdate::Reverse { receipt: deposit.clone(), observed_at_seq };
        assert_eq!(rejected(&h.cmd(Command::CustodyDeposit(Box::new(reverse)))), None);
    }
    let batch = moves(&h, [(&receipts[40], &moved(&receipts[40], 1, 0xc1), client.account)]);
    assert_eq!(rejected(&reorganise(&mut h, batch)), None);
    h
}

/// The unfinalised receipt at vault id `id`.
fn receipt_at(h: &Harness, id: u64) -> DepositReceipt {
    let records = h.engine.unfinalised_deposit_records(0, u64::MAX);
    records.into_iter().map(|record| record.receipt).find(|receipt| receipt.deposit_id == id).expect("a receipt")
}

/// The custody command a unit is of, or `other`.
fn kind(command: &Command) -> &'static str {
    match command {
        Command::AccessCustodyDeposit { .. } => "access_custody_deposit",
        Command::AccessCustodyReplacement { .. } => "access_custody_replacement",
        Command::CustodyFinalised(_) => "custody_finalised",
        Command::CustodyReorganisation { .. } => "custody_reorganisation",
        Command::CustodyDeposit(update) => match **update {
            DepositUpdate::Credit { .. } => "credit",
            DepositUpdate::Finalise { .. } => "finalise",
            DepositUpdate::Reverse { .. } => "reverse",
            DepositUpdate::Reinstate { .. } => "reinstate",
            DepositUpdate::Replace { .. } => "replace",
        },
        _ => "other",
    }
}
