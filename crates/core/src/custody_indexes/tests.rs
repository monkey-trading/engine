//! The committed build against the derived rebuild: one item a unit, to the same coverage and exit terms.

use super::*;

use std::collections::BTreeMap;

use alloy_primitives::B256;

use crate::Fixed;
use crate::access::{AccessReject, UncreditedReceipt};
use crate::deposits::{
    CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositStatus, LegacyDeposit, RecordedDeposit,
};
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;
use crate::withdrawal::QueuedWithdrawal;

#[test]
fn the_build_takes_one_item_a_unit_to_the_coverage_a_rebuild_gives() {
    let state = receipts();
    let mut derived = decoded(&state);
    derived.ensure_hot_indexes();
    let base = derived.custody_checkpoint.map(|checkpoint| checkpoint.deposit_count).unwrap_or_default();
    let mut committed = decoded(&state);
    committed.protocol_version = ProtocolVersion::V119;
    committed.start_custody_indexes(ProtocolVersion::V118);
    let mut units = 0;
    while committed.custody_build_next() == Some(true) {
        units += 1;
    }
    assert!(!committed.custody_build_pending());
    let (built, rebuilt) =
        (&committed.custody_indexes.as_ref().unwrap().coverage, &derived.hot_indexes.unwrap().coverage);
    assert_eq!(*built.pending, *rebuilt.pending);
    assert_eq!(*built.holds, *rebuilt.holds);
    assert_eq!(*built.above, *rebuilt.above);
    assert_eq!(*built.by_id, *rebuilt.by_id);
    assert_eq!(*built.missing, *rebuilt.missing);
    assert_eq!(*built.unheld, *rebuilt.unheld);
    assert_eq!(built.totals, rebuilt.totals);
    assert_eq!(built.unheld[&7].amount, Fixed::from_int(71), "the latest reversal at an id gives its principal");
    let mut rebuilt = derived_coverage(&state);
    let terms = committed.custody_indexes.as_ref().unwrap().terms.clone();
    assert_eq!(terms, rebuilt.frontier(base, ProtocolVersion::V119));
    assert_eq!((terms.cursor, terms.gaps.clone()), (13, vec![5, 6, 7, 10, 11]), "{terms:?}");
    // Every receipt twice, then each gap, and the unit that finds none left sets the terms and returns `false`.
    assert_eq!(units, 2 * state.deposits.len() + terms.gaps.len());
}

#[test]
fn an_activation_from_before_v23_builds_at_once() {
    let mut engine = decoded(&receipts());
    engine.protocol_version = ProtocolVersion::V119;
    engine.start_custody_indexes(ProtocolVersion::V22);
    assert!(!engine.custody_build_pending());
    assert_eq!(engine.custody_indexes.as_ref().unwrap().coverage.above.len(), 4);
}

#[test]
fn the_build_counts_legacy_credits_by_transaction_and_queued_withdrawals_by_ticket() {
    let mut engine = Engine::new();
    let (first, second) = (B256::repeat_byte(0xa1), B256::repeat_byte(0xa2));
    for (transaction, index) in [(first, 0), (first, 3), (second, 1)] {
        let chain_ref = format!("{transaction}:{index}");
        let deposit =
            LegacyDeposit { chain_ref: chain_ref.clone(), beneficiary: DepositBeneficiary::House, amount: Fixed::ONE };
        engine.legacy_deposits.insert(chain_ref, deposit);
    }
    let account = AccountId([7; 20]);
    for (seq, ticket) in [(40, 5), (52, 6)] {
        let amount = Fixed::from_int(20);
        let queued = QueuedWithdrawal { account, amount, remaining: amount, requested_seq: seq, ticket };
        engine.withdrawal_queue.insert(seq, queued);
    }
    engine.withdrawal_next_ticket = 7;
    engine.protocol_version = ProtocolVersion::V119;
    engine.start_custody_indexes(ProtocolVersion::V118);
    while engine.custody_build_next() == Some(true) {}
    let custody = engine.custody_indexes.as_ref().unwrap();
    assert_eq!(*custody.legacy, BTreeMap::from([(first, 2), (second, 1)]));
    assert_eq!(*custody.tickets, BTreeMap::from([(5, 40), (6, 52)]));
    assert_eq!(custody.withdrawal_head, 5);
    assert!(engine.has_legacy_in(first) && !engine.has_legacy_in(B256::repeat_byte(0xa3)));
    engine.count_legacy(first, false);
    engine.count_legacy(first, false);
    assert!(!engine.has_legacy_in(first), "a transaction with no legacy credit left has no count");
    assert_eq!(engine.withdrawal_queue_position(52), Some(2));
}

#[test]
fn every_committed_index_moves_the_root() {
    let mut engine = receipts();
    let transaction = B256::repeat_byte(0xa1);
    let chain_ref = format!("{transaction}:0");
    let legacy =
        LegacyDeposit { chain_ref: chain_ref.clone(), beneficiary: DepositBeneficiary::House, amount: Fixed::ONE };
    engine.legacy_deposits.insert(chain_ref, legacy);
    let amount = Fixed::from_int(20);
    let queued =
        QueuedWithdrawal { account: AccountId([7; 20]), amount, remaining: amount, requested_seq: 40, ticket: 0 };
    engine.withdrawal_queue.insert(40, queued);
    engine.withdrawal_next_ticket = 1;
    (engine.protocol_version, engine.last_seq) = (ProtocolVersion::V119, Some(1));
    engine.start_custody_indexes(ProtocolVersion::V118);
    while engine.custody_build_next() == Some(true) {}
    let root = decoded(&engine).state_root();
    let held = UncreditedReceipt { payer: None, reason: AccessReject::PayerMissing };
    let changes: [(&str, Change); 10] = [
        ("a live receipt's principal", |custody, _| {
            let (reference, (id, amount)) =
                custody.coverage.above.first_key_value().map(|(r, v)| (r.clone(), *v)).unwrap();
            custody.coverage.above.insert(reference, (id, amount + Fixed::ONE));
        }),
        ("the receipts at an id", |custody, _| {
            custody.coverage.by_id.get_mut(&4).unwrap().insert("another".into());
        }),
        ("a pending receipt", |custody, _| {
            custody.coverage.pending.insert("another".into());
        }),
        ("a terminal hold", |custody, held| {
            custody.coverage.holds.insert("another:0".into(), held);
        }),
        ("a missing run", |custody, _| {
            custody.coverage.missing.insert(5, 6);
        }),
        ("an unheld principal", |custody, _| custody.coverage.unheld.get_mut(&7).unwrap().amount += Fixed::ONE),
        ("a legacy count", |custody, _| *custody.legacy.get_mut(&B256::repeat_byte(0xa1)).unwrap() += 1),
        ("a ticket", |custody, _| {
            custody.tickets.insert(0, 41);
        }),
        ("the coverage's running values", |custody, _| custody.coverage.totals.hwm += 1),
        ("the exit terms", |custody, _| custody.terms.gaps.push(99)),
    ];
    for (name, change) in changes {
        let mut changed = decoded(&engine);
        change(changed.custody_indexes.as_mut().unwrap(), held);
        assert_ne!(changed.state_root(), root, "{name}");
    }
}

#[test]
fn the_builds_naming_state_moves_the_root() {
    let mut engine = receipts();
    (engine.protocol_version, engine.last_seq) = (ProtocolVersion::V119, Some(1));
    engine.start_custody_indexes(ProtocolVersion::V118);
    let naming =
        |engine: &Engine| engine.custody_indexes.as_ref().unwrap().build.as_ref().and_then(|b| b.naming.clone());
    while naming(&engine).is_none() {
        assert_eq!(engine.custody_build_next(), Some(true));
    }
    // The roots between the naming units bind the gaps named so far and their principal.
    let started = decoded(&engine).state_root();
    assert_eq!(engine.custody_build_next(), Some(true));
    let named = decoded(&engine).state_root();
    assert_ne!(named, started, "a gap named moves the root");
    let mut unbuilt = decoded(&engine);
    unbuilt.custody_indexes.as_mut().unwrap().build = None;
    assert_ne!(unbuilt.state_root(), named, "the build's place moves the root");
}

// ── Helpers ──

/// A change to one committed index.
type Change = fn(&mut CustodyIndexes, UncreditedReceipt);

/// A state whose receipts cover every way the build reads one: finalised below the frontier, live and pending above
/// it, a terminal hold, a reversal at an id a live receipt holds and two reversals at one id no receipt holds, a span
/// a higher id passed over, and a reversal below the base.
fn receipts() -> Engine {
    let mut engine = Engine::new();
    engine.custody_checkpoint =
        Some(CustodyCheckpoint { block: 100, block_hash: B256::repeat_byte(9), deposit_count: 4 });
    let held = UncreditedReceipt { payer: None, reason: AccessReject::PayerMissing };
    let recorded = [
        receipt(2, 90, 0, DepositStatus::Finalised, 1, None),
        receipt(3, 200, 0, DepositStatus::Reversed, 3, None),
        receipt(4, 201, 0, DepositStatus::Unfinalised, 2, None),
        receipt(4, 202, 1, DepositStatus::Reversed, 4, None),
        receipt(7, 203, 0, DepositStatus::Reversed, 5, None),
        receipt(7, 204, 1, DepositStatus::Reversed, 9, None),
        receipt(7, 205, 2, DepositStatus::Reversed, 6, None),
        receipt(8, 206, 0, DepositStatus::Unfinalised, 7, Some(held)),
        receipt(9, 207, 0, DepositStatus::Finalised, 8, None),
        receipt(12, 208, 0, DepositStatus::Unfinalised, 10, None),
    ];
    for deposit in recorded {
        engine.deposits.insert(deposit.receipt.reference(), deposit);
    }
    engine
}

/// The derived coverage `engine`'s receipts rebuild.
fn derived_coverage(engine: &Engine) -> ReceiptCoverage {
    let mut derived = decoded(engine);
    derived.ensure_hot_indexes();
    *derived.hot_indexes.take().unwrap().coverage
}

/// `engine` decoded from its encoding, with none of its derived state.
fn decoded(engine: &Engine) -> Engine {
    serde_json::from_slice(&serde_json::to_vec(engine).unwrap()).unwrap()
}

/// A house receipt at vault id `id` in `block`, the `variant`th of its transaction's, at `status` since `seq`, its
/// principal `id` USDC times ten plus its variant.
fn receipt(
    id: u64,
    block: u64,
    variant: u64,
    status: DepositStatus,
    seq: u64,
    uncredited: Option<UncreditedReceipt>,
) -> RecordedDeposit {
    let mut hash = [0u8; 32];
    hash[..8].copy_from_slice(&block.to_be_bytes());
    RecordedDeposit {
        receipt: DepositReceipt {
            block,
            block_hash: hash.into(),
            tx_hash: B256::repeat_byte(0x40 + id as u8),
            log_index: variant,
            transaction_deposit_index: 0,
            deposit_id: id,
            beneficiary: DepositBeneficiary::Trader { account: AccountId([id as u8; 20]) },
            amount: Fixed::from_int(10 * id as i64 + variant as i64),
            event: None,
        },
        status,
        updated_at_seq: seq,
        uncredited,
        payer: None,
    }
}
