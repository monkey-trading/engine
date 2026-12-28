//! `V38`'s activation over the live receipts a log recorded before it at one vault deposit id: at each id the earliest
//! recorded receipt keeps it and each other reverses, one reversal a unit, whole and unit by unit to the same events,
//! root and entry digest. A duplicate that cannot be reversed, as a finalised one cannot, refuses the activation where
//! the walk reaches it, keeping the reversals before it.

use alloy_primitives::B256;
use engine_core::Engine;
use engine_core::access::SanctionsStatus;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt, DepositStatus, DepositUpdate};
use engine_core::event::Event;
use engine_core::machine::MigrationStep;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::access_support::{attest, setup};
use crate::common::micro::{entry_digest, step_through};
use crate::common::{Harness, f};
use crate::custody::credit;

/// The vault deposit id each receipt claims, in the order the log records them: three at id 5 and two at id 7.
const CLAIMS: [u64; 5] = [5, 7, 5, 7, 5];

#[test]
fn the_activation_reverses_each_duplicate_one_a_unit() {
    let (h, receipts) = duplicates(false);
    let (events, units, whole) = activate(&h);
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    let reversed: Vec<_> = receipts.iter().map(|r| status(&whole, r) == DepositStatus::Reversed).collect();
    // The first receipt at each id keeps it; the two later at id 5 and the later at id 7 reverse.
    assert_eq!(reversed, [false, false, true, true, true]);
    assert_eq!(reversals(&events), 3);
    // A unit for each reversal and for each id left with one receipt.
    assert_eq!(units.migration_units.get(&MigrationStep::DuplicateReceipts).copied(), Some(5));
}

#[test]
fn a_duplicate_that_cannot_reverse_refuses_the_activation_after_the_reversals_before_it() {
    let (h, receipts) = duplicates(true);
    let (events, _, whole) = activate(&h);
    assert!(
        matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("duplicate a deposit id"))
    );
    assert_eq!(whole.protocol_version(), ProtocolVersion::V37);
    // Id 5's two duplicates reverse before the walk reaches id 7, whose finalised duplicate refuses it.
    let statuses: Vec<_> = receipts.iter().map(|receipt| status(&whole, receipt)).collect();
    use DepositStatus::{Finalised, Reversed, Unfinalised};
    assert_eq!(statuses, [Unfinalised, Unfinalised, Reversed, Finalised, Reversed]);
    assert_eq!(reversals(&events), 2);
}

// ── Helpers ──

/// A client's receipts under `V37` at the ids `CLAIMS` names, each from a transaction of its own, the later one at
/// id 7 finalised when `finalise` is set.
fn duplicates(finalise: bool) -> (Harness, Vec<DepositReceipt>) {
    let (mut h, client) = setup();
    attest(&mut h, &client);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V37 });
    let receipts: Vec<DepositReceipt> =
        CLAIMS.iter().enumerate().map(|(at, id)| receipt(*id, at as u8, client.account)).collect();
    for receipt in &receipts {
        let events = credit(&mut h, receipt, Some(client.account), SanctionsStatus::Clear);
        assert!(events.iter().any(|event| matches!(event, Event::CustodyDepositChanged { .. })), "{events:?}");
    }
    if finalise {
        let receipt = receipts[3].clone();
        let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).expect("recorded").updated_at_seq;
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt, observed_at_seq })));
    }
    (h, receipts)
}

/// Activates `V38` after `h`'s log, whole and unit by unit on fresh replays, checking both reach the same events, root
/// and entry digest; the events, the units and the engine activated whole.
fn activate(h: &Harness) -> (Vec<Event>, crate::common::micro::Stepped, Engine) {
    let activation = Sequenced {
        seq: h.log.len() as u64,
        ts: h.ts,
        cmd: Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V38 }),
    };
    let (mut whole, mut stepped) = (replayed(&h.log), replayed(&h.log));
    let events = whole.apply(&activation).expect("in sequence");
    let units = step_through(&mut stepped, &activation, None, true, true);
    assert_eq!(units.events, events);
    assert_eq!(stepped.state_root(), whole.state_root());
    assert_eq!(units.digest, entry_digest(&activation, &events, None, true));
    (events, units, whole)
}

/// The receipt at vault deposit id `id` from the transaction `tx`, of 10 for `account`.
fn receipt(id: u64, tx: u8, account: AccountId) -> DepositReceipt {
    DepositReceipt {
        block: 200 + u64::from(tx),
        block_hash: B256::repeat_byte(0x10 + tx),
        tx_hash: B256::repeat_byte(0x60 + tx),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account },
        amount: f("10"),
        event: None,
    }
}

/// `receipt`'s status in `engine`.
fn status(engine: &Engine, receipt: &DepositReceipt) -> DepositStatus {
    engine.recorded_deposit(&receipt.reference()).expect("recorded").status.clone()
}

/// The receipts `events` reverse.
fn reversals(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::CustodyDepositChanged { status: DepositStatus::Reversed, .. }))
        .count()
}

/// A fresh engine with `log` applied.
fn replayed(log: &[Sequenced]) -> Engine {
    let mut engine = Engine::new();
    log.iter().for_each(|sequenced| drop(engine.apply(sequenced).expect("in sequence")));
    engine
}
