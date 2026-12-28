//! The vault's counter: each finalised custody frontier extends it over the deposit ids it passes, in id order, from
//! the event each live receipt carries, and while the vault is counted no receipt becomes live without one.

use alloy_primitives::B256;
use engine_core::Fixed;
use engine_core::command::Command;
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositReject, DepositUpdate};
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputSource, ReceiptEvent, vault_record};
use engine_core::types::AccountId;

use crate::common::micro::replay_both_ways;
use crate::common::{Harness, acct, f};
use crate::support::{EVENT_TIME, counted_harness, counter};

/// The funding caller of the fixture's deposits.
pub const PAYER: AccountId = AccountId([0x0f; 20]);

/// A trader's deposit of 100 USDC at vault id `id`, in block `100 + id`, carrying `event`.
pub fn receipt(id: u64, event: Option<ReceiptEvent>) -> DepositReceipt {
    DepositReceipt {
        block: 100 + id,
        block_hash: B256::repeat_byte(0x40 + id as u8),
        tx_hash: B256::repeat_byte(0x60 + id as u8),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account: acct(1) },
        amount: f("100"),
        event,
    }
}

/// The vault's event of a deposit funded by `from`, emitted at the fixture's time plus `id` seconds.
pub fn event(id: u64, from: Option<AccountId>) -> Option<ReceiptEvent> {
    Some(ReceiptEvent { time: EVENT_TIME + id, from })
}

/// Credits `receipt`, which must record.
pub fn credit(h: &mut Harness, receipt: &DepositReceipt) {
    let events = h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() })));
    assert!(events.iter().any(|event| matches!(event, Event::CustodyDepositChanged { .. })), "{events:?}");
}

/// Finalises `receipt` at its recorded revision.
pub fn finalise(h: &mut Harness, receipt: &DepositReceipt) {
    let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).expect("credited").updated_at_seq;
    let update = DepositUpdate::Finalise { receipt: receipt.clone(), observed_at_seq };
    let events = h.cmd(Command::CustodyDeposit(Box::new(update)));
    assert!(events.iter().any(|event| matches!(event, Event::CustodyDepositChanged { .. })), "{events:?}");
}

/// The finalised frontier at `block`, with `count` deposits.
pub fn frontier(block: u64, count: u64) -> Command {
    Command::CustodyFinalised(CustodyCheckpoint {
        block,
        block_hash: B256::repeat_byte(block as u8),
        deposit_count: count,
    })
}

/// The refusal of a custody transition among `events`.
fn refusal(events: &[Event]) -> &DepositReject {
    match events {
        [Event::CustodyDepositRejected { reason, .. }] => reason,
        _ => panic!("{events:?}"),
    }
}

/// The vault's counter after `receipts`, from zero.
pub fn chained(receipts: &[&DepositReceipt]) -> InputCounter {
    receipts.iter().fold(InputCounter::default(), |counter, receipt| {
        counter.chain(&vault_record(receipt).expect("a recorded receipt").as_record()).expect("a count that advances")
    })
}

#[test]
fn a_frontier_counts_each_deposit_id_it_passes_in_id_order() {
    let mut h = counted_harness();
    let trader = receipt(0, event(0, Some(PAYER)));
    let house =
        DepositReceipt { beneficiary: DepositBeneficiary::House, amount: f("50"), ..receipt(1, event(1, Some(PAYER))) };
    let surplus =
        DepositReceipt { beneficiary: DepositBeneficiary::House, amount: f("0.000025"), ..receipt(2, event(2, None)) };
    for receipt in [&trader, &house, &surplus] {
        credit(&mut h, receipt);
    }
    assert_eq!(counter(&h, InputSource::Vault), InputCounter::default(), "a credit above the frontier counts nothing");
    finalise(&mut h, &trader);
    assert!(h.cmd(frontier(100, 1)).is_empty());
    assert_eq!(counter(&h, InputSource::Vault), chained(&[&trader]));
    finalise(&mut h, &house);
    finalise(&mut h, &surplus);
    assert!(h.cmd(frontier(102, 3)).is_empty());
    assert_eq!(counter(&h, InputSource::Vault), chained(&[&trader, &house, &surplus]));
    assert!(h.cmd(frontier(102, 3)).is_empty(), "the same frontier again passes no id");
    assert_eq!(counter(&h, InputSource::Vault).count, 3);
    replay_both_ways(&h.log);
}

#[test]
fn while_the_vault_is_counted_no_receipt_becomes_live_without_its_event() {
    let mut h = counted_harness();
    let credit_of = |receipt: DepositReceipt| Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt }));
    let unrecorded = receipt(0, None);
    assert_eq!(refusal(&h.cmd(credit_of(unrecorded.clone()))), &DepositReject::InvalidReceiptEvent);
    let unfunded = receipt(0, event(0, None));
    assert_eq!(refusal(&h.cmd(credit_of(unfunded))), &DepositReject::InvalidReceiptEvent);
    let fractional = DepositReceipt { amount: Fixed::from_raw(100_000_000_001), ..receipt(0, event(0, Some(PAYER))) };
    assert_eq!(refusal(&h.cmd(credit_of(fractional))), &DepositReject::InvalidReceiptEvent);
    assert!(h.engine.recorded_deposit(&unrecorded.reference()).is_none());

    let live = receipt(0, event(0, Some(PAYER)));
    credit(&mut h, &live);
    let observed_at_seq = h.engine.recorded_deposit(&live.reference()).expect("credited").updated_at_seq;
    let moved = DepositReceipt { block: 110, block_hash: B256::repeat_byte(0x4f), event: None, ..live.clone() };
    let replace = |replacement: DepositReceipt| DepositUpdate::Replace {
        receipt: live.clone(),
        observed_at_seq,
        replacement,
        replacement_reversed_at_seq: None,
    };
    let events = h.cmd(Command::CustodyDeposit(Box::new(replace(moved.clone()))));
    assert_eq!(refusal(&events), &DepositReject::InvalidReceiptEvent);
    let moved = DepositReceipt { event: event(10, Some(PAYER)), ..moved };
    let events = h.cmd(Command::CustodyDeposit(Box::new(replace(moved))));
    assert!(!events.iter().any(|event| matches!(event, Event::CustodyDepositRejected { .. })), "{events:?}");
}

#[test]
fn a_frontier_past_an_id_no_live_receipt_holds_is_refused() {
    let mut h = counted_harness();
    let (first, third) = (receipt(0, event(0, Some(PAYER))), receipt(2, event(2, Some(PAYER))));
    for receipt in [&first, &third] {
        credit(&mut h, receipt);
        finalise(&mut h, receipt);
    }
    let events = h.cmd(frontier(102, 3));
    let reason = "no single live receipt holds deposit id 1 the frontier passes";
    assert_eq!(events, [Event::AdminRejected { reason: reason.into() }]);
    assert_eq!(h.engine.custody_checkpoint(), None, "the refused frontier moved nothing");
    assert_eq!(counter(&h, InputSource::Vault), InputCounter::default());

    // A frontier whose block the receipt at an id it passes is past.
    let events = h.cmd(frontier(101, 3));
    assert_eq!(events, [Event::AdminRejected { reason: reason.into() }]);
    let events = h.cmd(frontier(101, 1));
    assert!(events.is_empty(), "{events:?}");
    let second = receipt(1, event(1, Some(PAYER)));
    let late = DepositReceipt { block: 103, ..second };
    credit(&mut h, &late);
    finalise(&mut h, &late);
    let events = h.cmd(frontier(102, 3));
    let reason = "deposit id 1's receipt is in block 103, past the frontier's";
    assert_eq!(events, [Event::AdminRejected { reason: reason.into() }]);
    assert_eq!(counter(&h, InputSource::Vault), chained(&[&first]));
}
