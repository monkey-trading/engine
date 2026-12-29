//! The session's `V119` part: the committed custody indexes. A vote activates the version, and its command builds the
//! indexes from the session's receipts and queued withdrawals one a unit, to the coverage the derived indexes gave. A
//! client's deposit is then credited above the frontier, reversed, included again in a later block and credited there,
//! and moved by a replacement to a block after that; every receipt still awaiting finality is finalised, a frontier
//! advance covers them all, and the client's withdrawal is approved through the queue's committed head. Two more of the
//! client's deposits are credited above the frontier and the first reversed, leaving a gap below the exit's cursor.
//! The session then rests a one-cancels-other pair and ends as the `V118` part's does, so the latest version's states
//! hold every record the root binds (`tests/root_coverage.rs`).

use alloy_primitives::B256;
use engine_core::access::receipt_access_deposit;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositStatus, DepositUpdate};
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, evidence};
use crate::common::oco::{accepted, limit, oco, stop};
use crate::common::weekend::withdraw;
use crate::common::{BTC, Client, Harness, f};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{client, resume};

/// This part's proposal id.
const PROPOSAL: u64 = 1_190;
/// The seed of the key this part deposits through.
const CLIENT_SEED: u8 = 0xc4;
/// The vault deposit id of this part's deposit, past every earlier part's.
const DEPOSIT_ID: u64 = 11_900_000;

/// Activates `V119` by vote; then the deposit's lifecycle, the frontier and the withdrawal above.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V119 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    let coverage = h.engine.custody_deposit_coverage();
    let pending = h.engine.unfinalised_deposits(0, u64::MAX);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V119);
    assert_eq!(h.engine.custody_deposit_coverage(), coverage, "the build covers what the derived indexes did");
    assert_eq!(h.engine.unfinalised_deposits(0, u64::MAX), pending);
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    let depositor = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &depositor);
    let moved = lifecycle(h, &depositor);
    cover(h, &moved);
    let events = withdraw(h, &depositor, "100");
    assert!(events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. })), "{events:?}");
    gap(h, &depositor, &moved);

    // The session ends holding a resting pair, whose links the root binds, as the `V99` part's does, then contracts of
    // the next binary ladders and the window of a rollback, as the `V118` part's does.
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    let away = |bps: i64| (start + start.mul_bps(bps)).to_string();
    let resting =
        [stop(1_190, BTC, Side::Buy, "0.001", &away(100)), limit(1_191, BTC, Side::Buy, "0.001", &away(-300))];
    assert_eq!(accepted(&oco(h, &client(h), resting)).len(), 2);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// Credits the client's deposit above the frontier, reverses it, credits it again in a later block and moves it by a
/// replacement to a block after that. Returns the receipt the deposit stands at.
fn lifecycle(h: &mut Harness, depositor: &Client) -> DepositReceipt {
    let frontier = h.engine.custody_checkpoint().expect("the `V20` part recorded a frontier");
    let first = DepositReceipt {
        block: frontier.block + DEPOSIT_ID,
        block_hash: B256::repeat_byte(0xc1),
        tx_hash: B256::repeat_byte(0xc0),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: DEPOSIT_ID,
        beneficiary: DepositBeneficiary::Trader { account: depositor.account },
        amount: f("1000"),
        event: None,
    };
    changed(&h.cmd(credit(h, &first, depositor)), DepositStatus::Unfinalised);
    let observed_at_seq = revision(h, &first);
    let reverse = DepositUpdate::Reverse { receipt: first.clone(), observed_at_seq };
    changed(&h.cmd(Command::CustodyDeposit(Box::new(reverse))), DepositStatus::Reversed);
    let again = DepositReceipt { block: first.block + 10, block_hash: B256::repeat_byte(0xc2), ..first };
    changed(&h.cmd(credit(h, &again, depositor)), DepositStatus::Unfinalised);
    let moved = DepositReceipt { block: again.block + 10, block_hash: B256::repeat_byte(0xc3), ..again.clone() };
    let deposit = receipt_access_deposit(&moved, Some(depositor.account));
    let evidence = evidence(h, eip712::deposit_screening_hash(&deposit), deposit.account, deposit.payer);
    let update = DepositUpdate::Replace {
        receipt: again.clone(),
        observed_at_seq: revision(h, &again),
        replacement: moved.clone(),
        replacement_reversed_at_seq: None,
    };
    let events =
        h.cmd(Command::AccessCustodyReplacement { update: Box::new(update), payer: Some(depositor.account), evidence });
    changed(&events, DepositStatus::Unfinalised);
    assert_eq!(h.balance(depositor.account), f("1000"));
    moved
}

/// Finalises every receipt still awaiting finality and advances the frontier past them all, through `moved`'s block,
/// counting every id to its.
fn cover(h: &mut Harness, moved: &DepositReceipt) {
    for recorded in h.engine.unfinalised_deposit_records(0, u64::MAX) {
        let finalise = DepositUpdate::Finalise { receipt: recorded.receipt, observed_at_seq: recorded.updated_at_seq };
        changed(&h.cmd(Command::CustodyDeposit(Box::new(finalise))), DepositStatus::Finalised);
    }
    let old = h.engine.custody_checkpoint().expect("the `V20` part recorded a frontier");
    let frontier = CustodyCheckpoint {
        block: moved.block,
        block_hash: moved.block_hash,
        deposit_count: old.deposit_count.max(moved.deposit_id + 1),
    };
    let events = h.cmd(Command::CustodyFinalised(frontier));
    assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    assert_eq!(h.engine.custody_checkpoint(), Some(frontier));
    assert!(h.engine.unfinalised_deposits(0, u64::MAX).is_empty());
}

/// Credits two more of the client's deposits above the frontier, at the next two ids, and reverses the first, so the
/// session ends with an id below the exit's cursor that no receipt holds, at its recorded principal.
fn gap(h: &mut Harness, depositor: &Client, moved: &DepositReceipt) {
    let at = |offset: u64, tx: u8| DepositReceipt {
        block: moved.block + 10 * offset,
        block_hash: B256::repeat_byte(0xc4 + offset as u8),
        tx_hash: B256::repeat_byte(tx),
        deposit_id: moved.deposit_id + offset,
        amount: f("50"),
        ..moved.clone()
    };
    let (dropped, kept) = (at(1, 0xc6), at(2, 0xc7));
    for receipt in [&dropped, &kept] {
        changed(&h.cmd(credit(h, receipt, depositor)), DepositStatus::Unfinalised);
    }
    let reverse = DepositUpdate::Reverse { receipt: dropped.clone(), observed_at_seq: revision(h, &dropped) };
    changed(&h.cmd(Command::CustodyDeposit(Box::new(reverse))), DepositStatus::Reversed);
}

/// The watcher's screened credit of `receipt`, funded by the client.
pub(crate) fn credit(h: &Harness, receipt: &DepositReceipt, depositor: &Client) -> Command {
    let deposit = receipt_access_deposit(receipt, Some(depositor.account));
    let evidence = evidence(h, eip712::deposit_screening_hash(&deposit), deposit.account, deposit.payer);
    Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(depositor.account), evidence }
}

/// The revision `receipt` was last changed at.
pub(crate) fn revision(h: &Harness, receipt: &DepositReceipt) -> u64 {
    h.engine.recorded_deposit(&receipt.reference()).expect("recorded").updated_at_seq
}

/// Asserts `events` change a receipt to `status`.
pub(crate) fn changed(events: &[Event], status: DepositStatus) {
    let to =
        |event: &Event| matches!(event, Event::CustodyDepositChanged { status: changed, .. } if *changed == status);
    assert!(events.iter().any(to), "{events:?}");
}
