//! These tests send deposits through `Engine::apply` on a log that records `RequireDepositReceipts`, which the node
//! sends under vault custody.
//!
//! Such a log accepts deposits only as custody receipts, from the record on. A `Deposit`, a `HouseCapital` and an
//! `AccessDeposit` carry a reference of their own, so each is rejected before it is screened. None of them is held,
//! left pending or credited. The exit's held and pending totals stay as they were. A retry of a pending deposit that no
//! recorded receipt backs is rejected too. The activation of `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` is rejected while
//! such a log has a held or pending deposit that no recorded receipt backs. A log that does not record
//! `RequireDepositReceipts`, as under mock custody, still holds, leaves pending and credits such deposits. On such a
//! log, the activation is rejected only while a held or pending deposit is under the reference of a recorded receipt
//! that does not back it. A retry of such a pending deposit is rejected too, in
//! `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later.
//!
//! Most tests compare the stored root with a freshly built tree's root after each command once their version applies.
//! The test that proves an activation's units makes no such comparison. Some tests also replay their logs unit by
//! unit, proving the units they can from their witnesses, or check that a log gives the same roots whole and unit by
//! unit.

#[allow(dead_code)]
#[path = "access/support.rs"]
mod access_support;
mod common;

use access_support::{attest, evidence, setup, setup_with_uncredited_genesis, sign_screening};
use common::close_spread::{ceilings, install_expect};
use common::{Client, Harness, f};
use engine_core::access::{
    AccessDeposit, AccessEvidence, AccessReject, SanctionsStatus, SourceFailure, receipt_access_deposit,
};
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::eip712::{self, B256};
use engine_core::event::{Event, Reject};
use engine_core::merkle::ExitTerms;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use engine_core::witness::WitnessError;
use engine_core::{Engine, Fixed};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The version just below `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`. A log that records the rule rejects deposits that
/// carry their own references from the record on, in this version too.
///
/// The activation of `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` checks whether a recorded receipt backs each held and
/// pending deposit of a log that records `RequireDepositReceipts`. On every log, the activation also checks whether the
/// receipt under a deposit's reference backs that deposit.
const BEFORE: ProtocolVersion = ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS;

/// The reason a house capital move is rejected on a log that accepts deposits only as custody receipts.
const HOUSE_REJECTED: &str = "house capital moves require exact custody receipts";

/// A payer other than the client.
const PAYER: AccountId = AccountId([0xab; 20]);

/// Builds a harness at `version` with the access policy set and a declared client. With `record`, the log records
/// `RequireDepositReceipts` before it activates `version`. The harness checks each later command's root against a tree
/// built afresh.
fn custody(version: ProtocolVersion, record: bool) -> (Harness, Client) {
    let (mut h, client) = setup();
    attest(&mut h, &client);
    install_expect(&mut h, ceilings());
    if record {
        h.admin(AdminCommand::RequireDepositReceipts);
    }
    h.admin(AdminCommand::ActivateProtocol { version });
    h.fresh_roots = true;
    (h, client)
}

/// Returns the receipt of the vault's deposit `id` of `amount` to `account`, or to the house with none.
fn receipt(id: u8, account: Option<AccountId>, amount: &str) -> DepositReceipt {
    DepositReceipt {
        block: 100 + u64::from(id),
        block_hash: B256::repeat_byte(id + 1),
        tx_hash: B256::repeat_byte(0x40 + id),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: u64::from(id),
        beneficiary: account.map_or(DepositBeneficiary::House, |account| DepositBeneficiary::Trader { account }),
        amount: f(amount),
        event: None,
    }
}

/// Returns fresh evidence for `deposit` that gives its payer the status `status`.
fn screened(h: &Harness, deposit: &AccessDeposit, status: SanctionsStatus) -> AccessEvidence {
    let mut evidence = evidence(h, eip712::deposit_screening_hash(deposit), deposit.account, deposit.payer);
    let AccessEvidence::Screened(screening) = &mut evidence else { unreachable!("evidence is screened") };
    screening.payer_status = status;
    sign_screening(h, screening);
    evidence
}

/// Sequences `receipt`, paid by `payer`, with fresh evidence that gives the payer the status `status`.
fn credit(h: &mut Harness, receipt: &DepositReceipt, payer: AccountId, status: SanctionsStatus) -> Vec<Event> {
    let evidence = screened(h, &receipt_access_deposit(receipt, Some(payer)), status);
    let events = h.cmd(Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(payer), evidence });
    assert!(!events.iter().any(|e| matches!(e, Event::CustodyDepositRejected { .. })), "{events:?}");
    events
}

/// Sequences three of `client`'s receipts: one credited, one held for its sanctioned payer and one left pending while
/// its payer is unclassified.
fn receipts(h: &mut Harness, client: &Client) {
    credit(h, &receipt(0, Some(client.account), "100"), client.account, SanctionsStatus::Clear);
    credit(h, &receipt(1, Some(client.account), "30"), PAYER, SanctionsStatus::Sanctioned);
    credit(h, &receipt(2, Some(client.account), "40"), PAYER, SanctionsStatus::Unknown);
    assert_eq!((h.engine.held_deposits().len(), h.engine.pending_deposits().len()), (1, 1));
}

/// Returns a deposit of 1,000,000 USDC to `account`, or to the house with none, paid by `PAYER` under `chain_ref`.
fn deposit(account: Option<AccountId>, chain_ref: &str) -> AccessDeposit {
    AccessDeposit { account, payer: Some(PAYER), amount: f("1000000"), chain_ref: chain_ref.into() }
}

/// Builds an `AccessDeposit` of `deposit` with clear evidence from the screening source.
fn cleared(h: &Harness, deposit: AccessDeposit) -> Command {
    let evidence = evidence(h, eip712::deposit_screening_hash(&deposit), deposit.account, deposit.payer);
    Command::AccessDeposit { deposit, evidence }
}

/// Builds an `AccessDeposit` of `deposit` with evidence that the screening source was unavailable. It carries no
/// signature.
fn unscreened(deposit: AccessDeposit) -> Command {
    Command::AccessDeposit { deposit, evidence: AccessEvidence::Failed { reason: SourceFailure::Unavailable } }
}

/// Returns the exit terms the stored root commits.
fn terms(h: &mut Harness) -> ExitTerms {
    h.engine.state_root();
    h.engine.exit_terms_proof().expect("exit terms under the latest version").terms
}

/// Returns the one event a deposit to `client` of 1,000,000 USDC under `chain_ref` gets on a log that requires custody
/// receipts.
fn rejected(client: &Client, chain_ref: &str) -> Vec<Event> {
    let (amount, chain_ref) = (f("1000000"), chain_ref.into());
    vec![Event::DepositRejected { account: client.account, amount, chain_ref, reason: Reject::CustodyReceiptRequired }]
}

#[test]
fn a_log_that_requires_receipts_rejects_every_deposit_that_carries_its_own_reference() {
    let (mut h, client) = custody(ProtocolVersion::LATEST, true);
    receipts(&mut h, &client);
    let before =
        (terms(&mut h), h.balance(client.account), h.engine.house_cash(), h.engine.withdrawable(client.account));
    let to_client = Some(client.account);
    let house = vec![Event::AdminRejected { reason: HOUSE_REJECTED.into() }];
    let cases = [
        (Command::Deposit { account: client.account, amount: f("1000000"), chain_ref: "free:hold".into() }, false),
        (Command::HouseCapital { amount: f("1000000"), chain_ref: "free:house".into() }, true),
        (Command::HouseCapital { amount: f("-1"), chain_ref: "free:house-out".into() }, true),
        (unscreened(deposit(to_client, "free:pending")), false),
        (cleared(&h, deposit(to_client, "free:credit")), false),
        (cleared(&h, deposit(None, "free:house-credit")), true),
    ];
    for (command, to_house) in cases {
        let chain_ref = match &command {
            Command::Deposit { chain_ref, .. } | Command::HouseCapital { chain_ref, .. } => chain_ref.clone(),
            Command::AccessDeposit { deposit, .. } => deposit.chain_ref.clone(),
            _ => unreachable!("a deposit"),
        };
        let expected = if to_house { house.clone() } else { rejected(&client, &chain_ref) };
        assert_eq!(h.cmd(command), expected, "{chain_ref}");
        assert!(!h.engine.is_credited(&chain_ref), "{chain_ref}");
    }
    // A retry with clear evidence finds nothing pending to credit.
    let retry = Command::RetryDepositScreening {
        chain_ref: "free:pending".into(),
        evidence: evidence(
            &h,
            eip712::deposit_screening_hash(&deposit(to_client, "free:pending")),
            to_client,
            Some(PAYER),
        ),
    };
    assert_eq!(h.cmd(retry), [Event::AdminRejected { reason: "deposit is not awaiting screening".into() }]);
    let after =
        (terms(&mut h), h.balance(client.account), h.engine.house_cash(), h.engine.withdrawable(client.account));
    assert_eq!(after, before);
    // The log replays unit by unit. Each unit in `V116` and later is also run from its witness, but for a unit that
    // changes custody state or builds what an activation lays out afresh, which a step rejects.
    let proved = common::witness::prove_log(&h.log, |_| {});
    assert!(proved.sparse > 0, "{proved:?}");
}

#[test]
fn a_log_that_requires_receipts_still_credits_holds_and_retries_receipts() {
    let (mut h, client) = custody(ProtocolVersion::LATEST, true);
    receipts(&mut h, &client);
    let held = terms(&mut h);
    assert_eq!((held.held, held.pending), (f("30"), f("40")));
    assert_eq!(h.balance(client.account), f("100"));
    let pending = receipt(2, Some(client.account), "40");
    let retry_evidence = screened(&h, &receipt_access_deposit(&pending, Some(PAYER)), SanctionsStatus::Clear);
    let events = h.cmd(Command::RetryDepositScreening { chain_ref: pending.reference(), evidence: retry_evidence });
    assert!(events.iter().any(|e| matches!(e, Event::CustodyDepositChanged { .. })), "{events:?}");
    assert_eq!(h.balance(client.account), f("140"));
    assert_eq!(terms(&mut h).pending, Fixed::ZERO);
}

#[test]
fn the_genesis_house_capital_of_zero_is_accepted_and_no_other() {
    let (mut h, _) = setup_with_uncredited_genesis();
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::RequireDepositReceipts);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    h.fresh_roots = true;
    let house = [Event::AdminRejected { reason: HOUSE_REJECTED.into() }];
    assert_eq!(h.cmd(Command::HouseCapital { amount: f("5"), chain_ref: "genesis".into() }), house);
    let events = h.cmd(Command::HouseCapital { amount: Fixed::ZERO, chain_ref: "genesis".into() });
    assert!(matches!(&events[..], [Event::HouseCapitalMoved { amount, .. }] if amount.is_zero()), "{events:?}");
    assert_eq!(h.engine.house_cash(), Fixed::ZERO);
}

#[test]
fn a_log_that_does_not_record_it_holds_and_credits_as_before() {
    let (mut h, client) = custody(ProtocolVersion::LATEST, false);
    let events = h.cmd(Command::Deposit { account: client.account, amount: f("7"), chain_ref: "free:hold".into() });
    assert!(events.iter().any(|e| matches!(e, Event::DepositHeld { reason: AccessReject::PayerMissing, .. })));
    let credited = h.cmd(cleared(&h, deposit(Some(client.account), "free:credit")));
    assert_eq!(credited, [Event::Deposited { account: client.account, amount: f("1000000") }]);
}

#[test]
fn a_log_that_records_it_below_the_version_rejects_such_deposits_already() {
    let (mut h, client) = custody(BEFORE, true);
    assert!(!BEFORE.checks_deposit_receipts() && ProtocolVersion::LATEST.checks_deposit_receipts());
    let chain_ref = "free:hold";
    let events = h.cmd(Command::Deposit { account: client.account, amount: f("1000000"), chain_ref: chain_ref.into() });
    assert_eq!(events, rejected(&client, chain_ref));
    assert!(h.engine.held_deposits().is_empty());
}

#[test]
fn once_the_log_records_it_a_retry_of_a_pending_deposit_that_no_receipt_backs_is_rejected() {
    // The deposit went pending before the record, as on a log that held it before the node's upgrade. A passed vote's
    // activation that the deposit makes fail leaves the record in place, and the retry then credits nothing.
    let (mut h, client) = custody(BEFORE, false);
    receipts(&mut h, &client);
    let pending = deposit(Some(client.account), "free:pending");
    h.cmd(unscreened(pending.clone()));
    h.admin(AdminCommand::RequireDepositReceipts);
    let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    assert!(events.iter().any(|e| matches!(e, Event::AdminRejected { .. })), "{events:?}");
    let balance = h.balance(client.account);
    let screening = evidence(&h, eip712::deposit_screening_hash(&pending), pending.account, pending.payer);
    let retry = Command::RetryDepositScreening { chain_ref: pending.chain_ref.clone(), evidence: screening };
    let reason = "no custody receipt backs this pending deposit, and the log requires one";
    assert_eq!(h.cmd(retry), [Event::AdminRejected { reason: reason.into() }]);
    assert_eq!(h.balance(client.account), balance);
    assert!(h.engine.pending_deposits().contains_key(&pending.chain_ref));
}

#[test]
fn a_log_records_it_once_and_only_before_the_version_that_reads_it() {
    let (mut h, _) = custody(BEFORE, true);
    let again = h.cmd(Command::Admin(AdminCommand::RequireDepositReceipts));
    assert_eq!(
        again,
        [Event::AdminRejected { reason: "the log already requires custody receipts for deposits".into() }]
    );
    let (mut h, _) = custody(ProtocolVersion::LATEST, false);
    let late = h.cmd(Command::Admin(AdminCommand::RequireDepositReceipts));
    let from = ProtocolVersion::DEPOSIT_RECEIPTS_FROM;
    let reason = format!("a log starts to require custody receipts for deposits only before {from:?} applies");
    assert_eq!(late, [Event::AdminRejected { reason }]);
    assert!(!h.engine.records_deposit_receipts_required());
    assert!(!AdminCommand::RequireDepositReceipts.is_operator_command(), "the node alone sends it");
}

#[test]
fn an_activation_over_a_held_deposit_that_no_receipt_backs_is_rejected() {
    let (mut h, client) = custody(BEFORE, false);
    receipts(&mut h, &client);
    // A free reference sorts after a receipt's, so the walk reads the receipt-backed deposit first.
    let events = h.cmd(Command::Deposit { account: client.account, amount: f("7"), chain_ref: "free:hold".into() });
    assert!(events.iter().any(|e| matches!(e, Event::DepositHeld { .. })), "{events:?}");
    h.admin(AdminCommand::RequireDepositReceipts);
    let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    let reason = "no custody receipt backs a held deposit, and the log requires one";
    assert!(events.contains(&Event::AdminRejected { reason: reason.into() }), "{events:?}");
    assert_eq!(h.engine.protocol_version(), BEFORE);
}

#[test]
fn an_activation_over_a_pending_deposit_that_no_receipt_backs_is_rejected() {
    let (mut h, client) = custody(BEFORE, false);
    receipts(&mut h, &client);
    let events = h.cmd(unscreened(deposit(Some(client.account), "free:pending")));
    assert!(events.iter().any(|e| matches!(e, Event::DepositPending { .. })), "{events:?}");
    h.admin(AdminCommand::RequireDepositReceipts);
    let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    let reason = "no custody receipt backs a pending deposit, and the log requires one";
    assert!(events.contains(&Event::AdminRejected { reason: reason.into() }), "{events:?}");
    assert_eq!(h.engine.protocol_version(), BEFORE);
}

#[test]
fn an_activation_over_receipts_alone_applies_each_unit_from_its_witness() {
    let (mut h, client) = custody(BEFORE, true);
    receipts(&mut h, &client);
    h.fresh_roots = false;
    common::reads::prove_units();
    let events = common::reads::measured(|| {
        h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }))
    });
    let proved = common::reads::proved_units();
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::LATEST);
    let all = (proved.units, proved.activation, proved.custody);
    assert_eq!((proved.sparse, 0, 0), all, "every unit proves from its witness");
}

#[test]
fn an_activation_on_a_log_that_does_not_record_it_applies_over_deposits_that_carry_their_own_references() {
    let (mut h, client) = custody(BEFORE, false);
    h.cmd(Command::Deposit { account: client.account, amount: f("7"), chain_ref: "free:hold".into() });
    h.cmd(unscreened(deposit(Some(client.account), "free:pending")));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::LATEST);
    assert_eq!((h.engine.held_deposits().len(), h.engine.pending_deposits().len()), (1, 1));
}

#[test]
fn an_activation_over_a_deposit_that_reuses_a_receipts_reference_is_rejected() {
    // A payerless deposit under a credited receipt's reference is held, and a deposit with failed evidence under a
    // reversed receipt's reference is left pending. Each carries a receipt's reference, but no receipt backs either.
    for pending in [false, true] {
        let (mut h, client) = custody(BEFORE, false);
        receipts(&mut h, &client);
        let reused =
            if pending { reversed(&mut h, &client) } else { receipt(0, Some(client.account), "100").reference() };
        let events = if pending {
            h.cmd(unscreened(deposit(Some(client.account), &reused)))
        } else {
            h.cmd(Command::Deposit { account: client.account, amount: f("7"), chain_ref: reused })
        };
        let recorded = |e: &Event| matches!(e, Event::DepositHeld { .. } | Event::DepositPending { .. });
        assert!(events.iter().any(recorded), "{events:?}");
        h.admin(AdminCommand::RequireDepositReceipts);
        let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
        let kind = if pending { "pending" } else { "held" };
        let reason = format!("no custody receipt backs a {kind} deposit, and the log requires one");
        assert!(events.contains(&Event::AdminRejected { reason }), "{events:?}");
        assert_eq!(h.engine.protocol_version(), BEFORE);
    }
}

#[test]
fn unbacked_pending_reports_exactly_the_pending_deposits_that_no_receipt_backs() {
    let (mut h, client) = custody(BEFORE, false);
    receipts(&mut h, &client);
    let reused = reversed(&mut h, &client);
    for chain_ref in ["free:pending", reused.as_str()] {
        let events = h.cmd(unscreened(deposit(Some(client.account), chain_ref)));
        assert!(events.iter().any(|e| matches!(e, Event::DepositPending { .. })), "{events:?}");
    }
    let backed = receipt(2, Some(client.account), "40").reference();
    let held = receipt(1, Some(client.account), "30").reference();
    // The answer does not depend on the record, which the node's retry worker does not wait for.
    for record in [false, true] {
        if record {
            h.admin(AdminCommand::RequireDepositReceipts);
        }
        assert!(!h.engine.unbacked_pending(&backed), "record: {record}");
        assert!(!h.engine.unbacked_pending(&held), "a held deposit is not pending, record: {record}");
        for chain_ref in ["free:pending", reused.as_str()] {
            assert!(h.engine.unbacked_pending(chain_ref), "{chain_ref}, record: {record}");
        }
    }
}

#[test]
fn a_receipt_recorded_under_a_deposits_reference_rewrites_the_deposits_leaf() {
    // On a log that does not record the rule, a deposit with a receipt's own fields is left pending, or held for its
    // sanctioned payer, before the receipt is recorded. The receipt is then held, or left pending, under the same
    // reference, and the root writes the deposit's leaf again, since the leaf reads the receipt recorded there. The
    // harness checks each root against a tree built afresh, and the log proves unit by unit from its witnesses. A
    // witness that leaves out the deposit at the receipt's reference is rejected, since the step writes its leaf.
    for pending in [true, false] {
        let (mut h, client) = custody(ProtocolVersion::LATEST, false);
        receipts(&mut h, &client);
        let later = receipt(4, Some(client.account), "25");
        let same = receipt_access_deposit(&later, Some(PAYER));
        let (first, receipt_status) = if pending {
            (AccessEvidence::Failed { reason: SourceFailure::Unavailable }, SanctionsStatus::Sanctioned)
        } else {
            (screened(&h, &same, SanctionsStatus::Sanctioned), SanctionsStatus::Unknown)
        };
        let events = h.cmd(Command::AccessDeposit { deposit: same.clone(), evidence: first });
        let recorded = |e: &Event| matches!(e, Event::DepositHeld { .. } | Event::DepositPending { .. });
        assert!(events.iter().any(recorded), "{events:?}");
        credit(&mut h, &later, PAYER, receipt_status);
        let both = (h.engine.held_deposits().get(&same.chain_ref), h.engine.pending_deposits().get(&same.chain_ref));
        assert!(matches!(both, (Some(_), Some(_))), "a held and a pending entry share the reference");
        let (entries, mut omitted) = (if pending { "pending_deposits" } else { "held_deposits" }, 0);
        let proved = common::witness::prove_log(&h.log, |unit| {
            let Command::AccessCustodyDeposit { receipt, .. } = &unit.input.sequenced().cmd else { return };
            let Some(pruned) = unit.witness.without(&[entries, &same.chain_ref]).filter(|_| *receipt == later) else {
                return;
            };
            match catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input))) {
                Ok(Err(WitnessError::Omitted(_))) => omitted += 1,
                Ok(Ok(outcome)) => assert_eq!(outcome.claim, unit.outcome.claim, "a unit that writes no deposit leaf"),
                other => panic!("a witness without the deposit: {:?}", other.map(|step| step.err())),
            }
        });
        assert!(proved.sparse > 0, "{proved:?}");
        assert!(omitted > 0, "a witness without the deposit at the receipt's reference is rejected");
    }
}

/// Builds a harness in `BEFORE_DEPOSIT_RECEIPTS` whose log does not record the rule, with `receipts` sequenced. Then a
/// deposit with a later receipt's own fields is recorded, and the receipt is recorded under the same reference. With
/// `pending`, the deposit is left pending and the receipt is held. Without it, the deposit is held and the receipt is
/// left pending. Returns the harness and the receipt.
fn deposit_then_receipt(pending: bool) -> (Harness, DepositReceipt) {
    let (mut h, client) = setup();
    attest(&mut h, &client);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version: BEFORE });
    receipts(&mut h, &client);
    let later = receipt(4, Some(client.account), "25");
    let same = receipt_access_deposit(&later, Some(PAYER));
    let (first, receipt_status) = if pending {
        (unscreened(same.clone()), SanctionsStatus::Sanctioned)
    } else {
        let evidence = screened(&h, &same, SanctionsStatus::Sanctioned);
        (Command::AccessDeposit { deposit: same.clone(), evidence }, SanctionsStatus::Unknown)
    };
    let events = h.cmd(first);
    let recorded = |e: &Event| matches!(e, Event::DepositHeld { .. } | Event::DepositPending { .. });
    assert!(events.iter().any(recorded), "{events:?}");
    credit(&mut h, &later, PAYER, receipt_status);
    let both = (h.engine.held_deposits().get(&same.chain_ref), h.engine.pending_deposits().get(&same.chain_ref));
    assert!(matches!(both, (Some(_), Some(_))), "a held and a pending entry share the reference");
    (h, later)
}

#[test]
fn an_activation_over_a_deposit_that_a_receipt_under_its_reference_does_not_back_is_rejected_without_the_record() {
    // The log does not record the rule. The pending or held deposit carries a receipt's reference. Screening holds the
    // receipt while the deposit is pending, or the reverse, so the receipt does not back the deposit. The activation is
    // therefore rejected, and the log gives the same roots whole and unit by unit.
    for pending in [true, false] {
        let (mut h, _) = deposit_then_receipt(pending);
        let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
        let kind = if pending { "pending" } else { "held" };
        let reason = format!("a {kind} deposit carries the reference of a custody receipt that does not back it");
        assert!(events.contains(&Event::AdminRejected { reason }), "{events:?}");
        assert_eq!(h.engine.protocol_version(), BEFORE);
        common::micro::replay_both_ways_rebuilding(&h.log, false);
    }
}

#[test]
fn a_repeated_receipt_proves_from_its_witness_in_the_version_below_the_rule() {
    // In `BEFORE_DEPOSIT_RECEIPTS`, the held receipt is sent again after a deposit was left pending under its
    // reference. Each unit of the log proves from its witness.
    let (mut h, later) = deposit_then_receipt(true);
    let evidence = screened(&h, &receipt_access_deposit(&later, Some(PAYER)), SanctionsStatus::Sanctioned);
    h.cmd(Command::AccessCustodyDeposit { receipt: later, payer: Some(PAYER), evidence });
    let proved = common::witness::prove_log(&h.log, |_| {});
    assert!(proved.sparse > 0, "{proved:?}");
}

#[test]
fn a_retry_against_a_receipt_that_does_not_back_the_pending_deposit_is_rejected_without_the_record() {
    // On a log that does not record the rule, a deposit with a receipt's own fields is left pending, and the receipt is
    // then credited, or held, under the same reference. A retry of the pending deposit is rejected, and nothing moves.
    for credited in [true, false] {
        let (mut h, client) = custody(ProtocolVersion::LATEST, false);
        let later = receipt(4, Some(client.account), "25");
        let same = receipt_access_deposit(&later, Some(PAYER));
        h.cmd(unscreened(same.clone()));
        let status = if credited { SanctionsStatus::Clear } else { SanctionsStatus::Sanctioned };
        credit(&mut h, &later, PAYER, status);
        // A held receipt credits nothing, so the client may have no account yet.
        let cash = |h: &Harness| h.engine.accounts().get(&client.account).map(|account| account.balance);
        let before = (cash(&h), terms(&mut h));
        let evidence = screened(&h, &same, SanctionsStatus::Clear);
        let retry = Command::RetryDepositScreening { chain_ref: same.chain_ref.clone(), evidence };
        let reason = "the custody receipt under this pending deposit's reference does not back it";
        assert_eq!(h.cmd(retry), [Event::AdminRejected { reason: reason.into() }], "credited: {credited}");
        assert_eq!((cash(&h), terms(&mut h)), before, "credited: {credited}");
    }
}

#[test]
fn the_root_binds_the_record() {
    let (mut h, _) = custody(ProtocolVersion::LATEST, true);
    let recorded = h.engine.state_root();
    let mut encoding = serde_json::to_value(&h.engine).expect("the engine encodes");
    encoding.as_object_mut().expect("an object").remove("deposit_receipts_required").expect("the record is encoded");
    let mut without: Engine = serde_json::from_value(encoding).expect("and decodes");
    assert!(!without.records_deposit_receipts_required());
    assert_ne!(without.state_root(), recorded);
}

/// Sequences a receipt of 25 USDC to `client` that screening leaves pending, reverses it, and returns its reference.
fn reversed(h: &mut Harness, client: &Client) -> String {
    let pending = receipt(3, Some(client.account), "25");
    credit(h, &pending, PAYER, SanctionsStatus::Unknown);
    let observed_at_seq = h.engine.recorded_deposit(&pending.reference()).expect("recorded").updated_at_seq;
    let reverse = DepositUpdate::Reverse { receipt: pending.clone(), observed_at_seq };
    let events = h.cmd(Command::CustodyDeposit(Box::new(reverse)));
    assert!(!events.iter().any(|e| matches!(e, Event::CustodyDepositRejected { .. })), "{events:?}");
    assert!(!h.engine.pending_deposits().contains_key(&pending.reference()));
    pending.reference()
}
