//! This module runs the session's part for `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`, which covers the record that a log
//! accepts deposits only as custody receipts. A vote activates the version. The session's log runs in the same way as a
//! log under mock custody. It never records `RequireDepositReceipts`, and it has deposits from earlier parts that carry
//! their own references. In `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later versions, the record is rejected. Only
//! the activation of that version checks such deposits. A payerless deposit under a reference of its own is still held,
//! as in earlier versions. At the session's end, the client holds contracts of the next binary ladders, and BTC is in
//! the window of a rollback. The latest version's states then hold every record the root binds
//! (`tests/root_coverage.rs`), but for the record that deposits need custody receipts, which this session never writes.
//! `tests/deposit_receipts.rs` checks that the root binds that record.
//!
//! The module also builds the vault log, a fresh log under vault custody (`vault`). That log records
//! `RequireDepositReceipts` right before it activates `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` or a later version over
//! custody receipts. Each deposit that carries its own reference is then rejected.

use engine_core::access::{
    AccessDeposit, AccessEvidence, AccessPolicy, AccessReject, SanctionsStatus, SourceFailure, receipt_access_deposit,
};
use engine_core::auth::ClientAuth;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt};
use engine_core::eip712::{self, B256};
use engine_core::event::{Event, Reject};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::common::close_spread::{attest, ceilings, evidence, install_expect, source, source_key};
use crate::common::{BTC, Client, Harness, f};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v122::scheduled;

/// This part's proposal id.
const PROPOSAL: u64 = 1_250;

/// Activates `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` by vote, then sends the rejected record and the held deposit
/// above.
pub(crate) fn session(h: &mut Harness) {
    // The part before ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::DEPOSIT_RECEIPTS_FROM };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::DEPOSIT_RECEIPTS_FROM);

    let events = h.cmd(Command::Admin(AdminCommand::RequireDepositReceipts));
    let from = ProtocolVersion::DEPOSIT_RECEIPTS_FROM;
    let reason = format!("a log starts to require custody receipts for deposits only before {from:?} applies");
    assert_eq!(events, [Event::AdminRejected { reason }]);
    assert!(!h.engine.records_deposit_receipts_required());
    let depositor = client(h);
    let chain_ref = "0xref:0124".to_string();
    let events = h.cmd(Command::Deposit { account: depositor.account, amount: f("7"), chain_ref });
    let held = |event: &Event| matches!(event, Event::DepositHeld { reason: AccessReject::PayerMissing, .. });
    assert!(events.iter().any(held), "{events:?}");

    let start = mark(h, BTC);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// The payer of the vault log's held and pending receipts, which is not its client.
const PAYER: AccountId = AccountId([0xab; 20]);

/// Builds the vault log, a fresh log under vault custody. The log records `RequireDepositReceipts` right before it
/// activates `version`, which is `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` or later.
///
/// The log reaches `ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS` and sequences three custody receipts to one client.
/// Screening credits the first, holds the second for its sanctioned payer and leaves the third pending while its payer
/// is unclassified. The activation then reads the held and the pending receipt, one in each unit. After it, a
/// `Deposit`, a `HouseCapital` and each kind of `AccessDeposit` are rejected, because each carries a reference of its
/// own. In protocol version `request_limits::LOGGED_REFUSALS` and later, the log then records the client's compact
/// record of an order (`v126::vault_refusal`). The record's nonce is one past the client's next nonce. The engine
/// rejects it with `Reject::InvalidNonce`. In protocol version `request_limits::LOGGED_REISSUES` and later, the log
/// then records the client's compact record of a payout reissue (`v128::vault_reissue`). The log holds no approval
/// under the record's payout nonce, so the engine rejects it with `Reject::UnknownPayout`. A retry with clear evidence
/// still credits the pending receipt.
///
/// In protocol version `ProtocolVersion::NOTICE_LEAVES` and later, the log also leaves a notice of BTC's markup pending
/// before the activation (`v127::vault_notice`). The activation moves the notice into a leaf of its own. Once the
/// notice is due, the log relists BTC at the noticed markup, and the relisting spends the notice
/// (`v127::vault_relisting`).
pub(crate) fn vault(version: ProtocolVersion) -> Vec<Sequenced> {
    assert!(version.checks_deposit_receipts(), "{version:?} reads the record");
    let mut h = Harness::v8(ClientAuth::Unsigned);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V18 });
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 1_000 }));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V24 });
    h.price(BTC, "100");
    let client = Client::new(1);
    attest(&mut h, &client);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS });
    let to_client = Some(client.account);
    credit(&mut h, &receipt(0, to_client, "100"), client.account, SanctionsStatus::Clear);
    credit(&mut h, &receipt(1, to_client, "30"), PAYER, SanctionsStatus::Sanctioned);
    let pending = receipt(2, to_client, "40");
    credit(&mut h, &pending, PAYER, SanctionsStatus::Unknown);
    assert_eq!((h.engine.held_deposits().len(), h.engine.pending_deposits().len()), (1, 1));

    if version >= ProtocolVersion::NOTICE_LEAVES {
        crate::v127::vault_notice(&mut h);
    }
    h.admin(AdminCommand::RequireDepositReceipts);
    h.admin(AdminCommand::ActivateProtocol { version });
    assert_eq!(h.engine.protocol_version(), version);
    let amount = f("1000000");
    let deposit = |account: Option<AccountId>, chain_ref: &str| AccessDeposit {
        account,
        payer: Some(PAYER),
        amount,
        chain_ref: chain_ref.into(),
    };
    let unscreened = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let cleared = |h: &Harness, deposit: AccessDeposit| {
        let evidence = evidence(h, eip712::deposit_screening_hash(&deposit), deposit.account, deposit.payer);
        Command::AccessDeposit { deposit, evidence }
    };
    let to_house = [
        Command::HouseCapital { amount, chain_ref: "vault:house".into() },
        cleared(&h, deposit(None, "vault:house-credit")),
    ];
    for command in to_house {
        assert_eq!(h.cmd(command), [Event::AdminRejected { reason: HOUSE_REJECTED.into() }]);
    }
    let to_account = [
        Command::Deposit { account: client.account, amount, chain_ref: "vault:hold".into() },
        Command::AccessDeposit { deposit: deposit(to_client, "vault:pending"), evidence: unscreened },
        cleared(&h, deposit(to_client, "vault:credit")),
    ];
    for command in to_account {
        let events = h.cmd(command);
        let rejected = |e: &Event| matches!(e, Event::DepositRejected { reason: Reject::CustodyReceiptRequired, .. });
        assert!(matches!(&events[..], [event] if rejected(event)), "{events:?}");
    }

    if version >= engine_core::request_limits::LOGGED_REFUSALS {
        crate::v126::vault_refusal(&mut h, &client);
    }
    if version >= engine_core::request_limits::LOGGED_REISSUES {
        crate::v128::vault_reissue(&mut h, &client);
    }
    let retried = receipt_access_deposit(&pending, Some(PAYER));
    let evidence = screened(&h, &retried, SanctionsStatus::Clear);
    let events = h.cmd(Command::RetryDepositScreening { chain_ref: pending.reference(), evidence });
    assert!(events.iter().any(|e| matches!(e, Event::CustodyDepositChanged { .. })), "{events:?}");
    assert_eq!(h.balance(client.account), f("140"));
    if version >= ProtocolVersion::NOTICE_LEAVES {
        crate::v127::vault_relisting(&mut h);
    }
    h.log
}

/// The reason a house capital move is rejected on a log that accepts deposits only as custody receipts.
const HOUSE_REJECTED: &str = "house capital moves require exact custody receipts";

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

/// Sequences `receipt`, paid by `payer`, with fresh evidence that gives the payer the status `status`.
fn credit(h: &mut Harness, receipt: &DepositReceipt, payer: AccountId, status: SanctionsStatus) {
    let evidence = screened(h, &receipt_access_deposit(receipt, Some(payer)), status);
    let events = h.cmd(Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(payer), evidence });
    assert!(!events.iter().any(|e| matches!(e, Event::CustodyDepositRejected { .. })), "{events:?}");
}

/// Returns fresh evidence for `deposit` that gives its payer the status `status`.
fn screened(h: &Harness, deposit: &AccessDeposit, status: SanctionsStatus) -> AccessEvidence {
    let mut evidence = evidence(h, eip712::deposit_screening_hash(deposit), deposit.account, deposit.payer);
    let AccessEvidence::Screened(screening) = &mut evidence else { unreachable!("the evidence is screened") };
    screening.payer_status = status;
    let domain = h.engine.access_domain().expect("the log records its domain");
    screening.signature = eip712::sign(&source(), &eip712::screening_hash(&domain, screening));
    evidence
}
