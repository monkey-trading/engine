//! A reorganisation checks each move, refuses a replacement a staying receipt's id holds, plans each pending move,
//! moves cash where a move changes its deposit's credit, reverses each orphan, records each replacement and settles
//! each deposit whose credit changed, one a unit, atomic across id swaps.

use engine_core::access::{AccessEvidence, SourceFailure};
use engine_core::command::Command;
use engine_core::deposits::DepositUpdate;
use engine_core::deposits::{DepositReject, ReceiptMove};
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::protocol::ProtocolVersion;

use crate::common::micro::apply_both_ways;
use crate::reorg::{credit, credited_deposits, moved, moves, receipt, rejected, reversed, revision, total_cash};

#[test]
fn a_reorganisation_swapping_two_ids_moves_each_receipt_a_unit() {
    let (mut h, [first, second], [first_old, second_old]) = credited_deposits(ProtocolVersion::LATEST, false);
    let (first_new, second_new) = (moved(&first_old, 1, 0xc1), moved(&second_old, 0, 0xc2));
    let batch = moves(&h, [(&first_old, &first_new, first.account), (&second_old, &second_new, second.account)]);
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyReorganisation { moves: batch }, true);
    assert_eq!(rejected(&events), None, "{events:?}");
    assert_eq!(reversed(&events), [first_old.reference(), second_old.reference()], "every orphan leaves first");
    // Each move checked, refused or not, planned, cashed, reversed, recorded and settled, each stage's end a unit.
    assert!(units.units_in(Phase::Dispatch) >= 2 * 7, "{:?}", units.phases);
}

#[test]
fn a_refused_reorganisation_changes_nothing_unit_by_unit() {
    let (mut h, [first, _], [first_old, _]) = credited_deposits(ProtocolVersion::LATEST, false);
    let first_new = moved(&first_old, 5, 0xc1);
    let twice = moves(&h, [(&first_old, &first_new, first.account), (&first_old, &first_new, first.account)]);
    let (recorded, cash) = (h.engine.recorded_deposit(&first_old.reference()).cloned(), total_cash(&h));
    let (events, _) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyReorganisation { moves: twice }, true);
    assert_eq!(rejected(&events), Some(DepositReject::InvalidReceipt), "{events:?}");
    assert_eq!(h.engine.recorded_deposit(&first_old.reference()).cloned(), recorded, "the orphan stays live");
    assert_eq!(total_cash(&h), cash);
}

#[test]
fn moves_that_lose_their_credit_take_their_cash_and_close_out_each_account_a_unit() {
    let (mut h, [_, second], [first_old, second_old]) = credited_deposits(ProtocolVersion::LATEST, true);
    let (first_new, second_new) = (moved(&first_old, 7, 0xc1), moved(&second_old, 8, 0xc2));
    let payer = engine_core::types::AccountId([0x5a; 20]);
    let unavailable = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let batch: Vec<ReceiptMove> = moves(&h, [(&first_old, &first_new, payer), (&second_old, &second_new, payer)])
        .into_iter()
        .map(|move_| ReceiptMove { evidence: Some(unavailable.clone()), ..move_ })
        .collect();
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyReorganisation { moves: batch }, true);
    assert_eq!(rejected(&events), None, "{events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::DepositPending { .. })), "{events:?}");
    assert!(h.engine.accounts()[&second.account].positions.is_empty(), "the second's long is closed out");
    assert!(units.units_in(Phase::Dispatch) >= 2 * 7, "{:?}", units.phases);
}

#[test]
fn moving_the_highest_receipt_to_a_low_id_crosses_each_recorded_principal_a_unit() {
    // A client's deposits at vault ids 0 to 40, those between the first and the last reversed, each leaving its
    // principal recorded at its id, missing.
    let mut h = crate::support::harness(ProtocolVersion::LATEST);
    let client = crate::common::Client::new(0x51);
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
    // The highest receipt moves to the free id 1: the highest live id falls from 40 to 1, past every principal.
    let moved_low = moved(&receipts[40], 1, 0xc1);
    let batch = moves(&h, [(&receipts[40], &moved_low, client.account)]);
    let markets = h.engine.markets().len() as u64;
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyReorganisation { moves: batch }, true);
    assert_eq!(rejected(&events), None, "{events:?}");
    assert!(units.units_in(Phase::Dispatch) > 39, "a unit a principal crossed: {:?}", units.phases);
    assert!(units.largest_read_in[&Phase::Dispatch] <= markets + 64, "{:?}", units.largest_read_in);
}
