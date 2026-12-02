//! Sub-accounts from `V94`: opening them at their derived addresses, the owner's signature on each one's
//! nonce sequence, screening through the owner, transfers, refused withdrawals and isolated close-outs; and
//! from `V98` the owner's standing (`standing`).

#[path = "sub_accounts/auth.rs"]
mod auth;
mod common;
#[path = "sub_accounts/standing.rs"]
mod standing;
#[path = "sub_accounts/standing/closeout.rs"]
mod standing_closeout;
#[path = "sub_accounts/standing/emissions.rs"]
mod standing_emissions;
#[path = "sub_accounts/standing/toxicity.rs"]
mod standing_toxicity;
#[path = "sub_accounts/transfers.rs"]
mod transfers;

use common::close_spread::{attest, evidence};
use common::sub_accounts::{factory, harness, open, open_as, sub, trade, transfer, withdraw_as};
use common::{BTC, Client, Harness, f};
use engine_core::Engine;
use engine_core::access::{AccessDeposit, AccessReject};
use engine_core::command::{AdminCommand, Command};
use engine_core::eip712;
use engine_core::event::{Event, Reject};
use engine_core::protocol::ProtocolVersion;
use engine_core::sub_accounts::{MAX_SUB_ACCOUNTS, SubAccount, SubAccountOpened, SubAccountRejected, TransferRejected};
use engine_core::types::Side;
use serde_json::{Value, json};

/// A change of the engine's encoding, and what it changes.
type Change<'a> = (&'a str, &'a dyn Fn(&mut Value));

/// The rejection `events` hold for an open request, its reason.
fn open_refusal(events: &[Event]) -> Reject {
    match events {
        [Event::SubAccountRejected(SubAccountRejected { reason, .. })] => reason.clone(),
        other => panic!("one open refusal: {other:?}"),
    }
}

#[test]
fn an_owner_opens_its_sub_accounts_in_order_at_their_derived_addresses() {
    let (mut h, owner, _) = harness();
    for index in 0..MAX_SUB_ACCOUNTS {
        let events = open(&mut h, &owner, index);
        let opened = SubAccountOpened { account: owner.account, sub_account: sub(&owner, index), index };
        assert_eq!(events, [Event::SubAccountOpened(opened)]);
        assert_eq!(h.engine.sub_account(sub(&owner, index)), Some(SubAccount { owner: owner.account, index }));
    }
    let listed: Vec<_> = (0..MAX_SUB_ACCOUNTS).map(|index| (index, sub(&owner, index))).collect();
    assert_eq!(h.engine.sub_accounts_of(owner.account), listed);
    assert_eq!(h.engine.standing_account(sub(&owner, 3)), owner.account);
    assert_eq!(h.engine.standing_account(owner.account), owner.account);
    // The eleventh is refused, spending the request's nonce.
    let nonce = h.engine.next_request_nonce(owner.account);
    assert_eq!(
        open_refusal(&open(&mut h, &owner, MAX_SUB_ACCOUNTS)),
        Reject::TooManySubAccounts { max: MAX_SUB_ACCOUNTS }
    );
    assert_eq!(h.engine.next_request_nonce(owner.account), nonce + 1);
}

/// The state root binds each sub-account's owner and index and the factory: an engine decoded from an encoding
/// that differs in one of them alone has another root.
#[test]
fn the_root_binds_each_link_and_the_factory() {
    let (mut h, owner, other) = harness();
    open(&mut h, &owner, 0);
    let root = h.engine.state_root();
    let encoded = serde_json::to_value(&h.engine).expect("the engine encodes");
    let rooted = |change: &dyn Fn(&mut Value)| {
        let mut changed = encoded.clone();
        change(&mut changed);
        serde_json::from_value::<Engine>(changed).expect("the engine decodes").state_root()
    };
    let link = sub(&owner, 0).to_string();
    assert_eq!(rooted(&|_| {}), root, "an unchanged encoding has the same root");
    let changes: [Change; 4] = [
        ("owner", &|e| e["sub_accounts"][&link]["owner"] = json!(other.account)),
        ("index", &|e| e["sub_accounts"][&link]["index"] = json!(1)),
        ("factory", &|e| e["sub_account_factory"]["factory"] = json!(other.account)),
        ("init-code hash", &|e| e["sub_account_factory"]["init_code_hash"] = json!(format!("0x{}", "11".repeat(32)))),
    ];
    for (what, change) in changes {
        assert_ne!(rooted(change), root, "the root binds the {what}");
    }
}

#[test]
fn an_open_request_naming_another_index_than_the_next_is_refused() {
    let (mut h, owner, _) = harness();
    assert_eq!(open_refusal(&open(&mut h, &owner, 1)), Reject::SubAccountIndex { expected: 0 });
    open(&mut h, &owner, 0);
    assert_eq!(open_refusal(&open(&mut h, &owner, 0)), Reject::SubAccountIndex { expected: 1 });
    assert_eq!(h.engine.sub_accounts_of(owner.account).len(), 1);
}

#[test]
fn an_open_request_is_refused_with_no_factory_from_an_unready_owner_and_from_a_sub_account() {
    // No factory recorded: refused after the signature, which spends the nonce.
    let (mut h, owner, other) = common::session_keys::funded_at(ProtocolVersion::V94);
    let nonce = h.engine.next_request_nonce(owner.account);
    assert_eq!(open_refusal(&open(&mut h, &owner, 0)), Reject::SubAccountsUnavailable);
    assert_eq!(h.engine.next_request_nonce(owner.account), nonce + 1);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    // An owner that has not declared is refused by screening; one that declared but was never credited is
    // refused as such.
    assert_eq!(open_refusal(&open(&mut h, &other, 0)), Reject::Access { reason: AccessReject::EligibilityRequired });
    attest(&mut h, &other);
    assert_eq!(open_refusal(&open(&mut h, &other, 0)), Reject::NotCredited);
    // A sub-account cannot open one, though its owner signs for it.
    open(&mut h, &owner, 0);
    let refused = open_as(&mut h, &owner, sub(&owner, 0), 0, owner.account);
    assert_eq!(open_refusal(&refused), Reject::SubAccountRefused);
    assert!(h.engine.sub_accounts_of(sub(&owner, 0)).is_empty());
}

#[test]
fn an_open_request_before_v94_spends_no_nonce() {
    let (mut h, owner, _) = common::session_keys::funded_at(ProtocolVersion::V93);
    let nonce = h.engine.next_request_nonce(owner.account);
    assert_eq!(open_refusal(&open(&mut h, &owner, 0)), Reject::SubAccountsUnavailable);
    assert_eq!(h.engine.next_request_nonce(owner.account), nonce);
}

#[test]
fn the_factory_is_recorded_once_by_the_node_from_v94() {
    let (mut h, _, _) = common::session_keys::funded_at(ProtocolVersion::V93);
    let refused = h.cmd(Command::Admin(AdminCommand::SetSubAccountFactory(factory())));
    assert!(matches!(&refused[..], [Event::AdminRejected { reason }] if reason.contains("V94")), "{refused:?}");
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V94 });
    let zero = engine_core::sub_accounts::SubAccountFactory { init_code_hash: eip712::B256::ZERO, ..factory() };
    assert!(matches!(
        &h.cmd(Command::Admin(AdminCommand::SetSubAccountFactory(zero)))[..],
        [Event::AdminRejected { .. }]
    ));
    // The operator may not send it: only the node records it, from its config.
    let signed = h.operate(AdminCommand::SetSubAccountFactory(factory()));
    assert!(matches!(&signed[..], [Event::AdminRejected { reason }] if reason.contains("may not")), "{signed:?}");
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    assert_eq!(h.engine.sub_account_factory(), Some(factory()));
    let again = h.cmd(Command::Admin(AdminCommand::SetSubAccountFactory(factory())));
    assert!(matches!(&again[..], [Event::AdminRejected { reason }] if reason.contains("already")), "{again:?}");
}

#[test]
fn a_sub_account_withdrawal_is_refused_and_its_cash_leaves_through_the_main_account() {
    let (mut h, owner, _) = harness();
    open(&mut h, &owner, 0);
    let account = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, account, "500");
    let nonce = h.engine.next_request_nonce(account);
    let events = withdraw_as(&mut h, &owner, account, "100", owner.account);
    assert_eq!(events, [Event::WithdrawalRejected { account, amount: f("100"), reason: Reject::SubAccountRefused }]);
    assert_eq!(h.engine.next_request_nonce(account), nonce + 1, "the refusal spends the sub-account's nonce");
    assert_eq!(h.balance(account), f("500"));
    transfer(&mut h, &owner, account, owner.account, "500");
    let events = withdraw_as(&mut h, &owner, owner.account, "100", owner.account);
    assert!(
        events.iter().any(|event| matches!(event, Event::WithdrawalQueued { .. } | Event::WithdrawalApproved { .. })),
        "{events:?}"
    );
}

#[test]
fn a_sub_account_is_closed_out_alone() {
    let (mut h, owner, _) = harness();
    open(&mut h, &owner, 0);
    open(&mut h, &owner, 1);
    let (risky, safe) = (sub(&owner, 0), sub(&owner, 1));
    transfer(&mut h, &owner, owner.account, risky, "1100");
    transfer(&mut h, &owner, owner.account, safe, "5000");
    // Each buys 0.1 BTC at 100000: the risky one at about 9x, the safe one at 2x.
    for account in [risky, safe] {
        let events = trade(&mut h, &owner, account, Side::Buy, "0.1", "100000");
        assert!(events.iter().any(|event| matches!(event, Event::Fill(fill) if fill.account == account)), "{events:?}");
    }
    let (safe_balance, main_balance) = (h.balance(safe), h.balance(owner.account));
    let events = h.price(BTC, "91000");
    let closed: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::CloseOut { account, .. } => Some(*account),
            _ => None,
        })
        .collect();
    assert_eq!(closed, [risky], "{events:?}");
    let held = |h: &Harness, account| h.engine.accounts()[&account].position(BTC).qty;
    assert!(held(&h, risky).is_zero());
    assert_eq!(held(&h, safe), f("0.1"));
    assert_eq!((h.balance(safe), h.balance(owner.account)), (safe_balance, main_balance));
}

#[test]
fn a_deposit_to_a_sub_account_is_screened_as_its_owner_and_waits_for_the_opening() {
    let (mut h, owner, _) = harness();
    let account = sub(&owner, 0);
    let deposit = |reference: &str| AccessDeposit {
        account: Some(account),
        payer: Some(owner.account),
        amount: f("250"),
        chain_ref: reference.into(),
    };
    // Before the opening the address stands alone and has not declared, so the deposit waits.
    let early = deposit("0xearly");
    let ev = evidence(&h, eip712::deposit_screening_hash(&early), Some(account), Some(owner.account));
    let events = h.cmd(Command::AccessDeposit { deposit: early.clone(), evidence: ev });
    assert!(
        matches!(&events[..], [Event::DepositPending { reason: AccessReject::EligibilityRequired, .. }]),
        "{events:?}"
    );
    open(&mut h, &owner, 0);
    assert!(h.engine.retryable_pending("", 10).iter().any(|(reference, _)| reference == "0xearly"));
    // Evidence naming the sub-account itself no longer matches: the owner's screening stands for it.
    let ev = evidence(&h, eip712::deposit_screening_hash(&early), Some(account), Some(owner.account));
    let events = h.cmd(Command::RetryDepositScreening { chain_ref: "0xearly".into(), evidence: ev });
    assert!(
        matches!(&events[..], [Event::DepositPending { reason: AccessReject::EvidenceMismatch, .. }]),
        "{events:?}"
    );
    let ev = evidence(&h, eip712::deposit_screening_hash(&early), Some(owner.account), Some(owner.account));
    let events = h.cmd(Command::RetryDepositScreening { chain_ref: "0xearly".into(), evidence: ev });
    assert_eq!(events, [Event::Deposited { account, amount: f("250") }]);
    let late = deposit("0xlate");
    let ev = evidence(&h, eip712::deposit_screening_hash(&late), Some(owner.account), Some(owner.account));
    assert_eq!(
        h.cmd(Command::AccessDeposit { deposit: late, evidence: ev }),
        [Event::Deposited { account, amount: f("250") }]
    );
    assert_eq!(h.balance(account), f("500"));
}

#[test]
fn a_sub_account_order_screened_as_itself_is_refused() {
    let (mut h, owner, _) = harness();
    open(&mut h, &owner, 0);
    let account = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, account, "5000");
    let events = common::sub_accounts::order_as(&mut h, &owner, account, BTC, Side::Buy, "0.01", "100000", account);
    let reason = Reject::Access { reason: AccessReject::EvidenceMismatch };
    assert!(
        events.iter().any(|event| matches!(event, Event::OrderRejected { reason: r, .. } if *r == reason)),
        "{events:?}"
    );
}

/// A refusal of a transfer, its reason.
pub(crate) fn transfer_refusal(events: &[Event]) -> Reject {
    match events {
        [Event::TransferRejected(TransferRejected { reason, .. })] => reason.clone(),
        other => panic!("one transfer refusal: {other:?}"),
    }
}

/// Client 1, its sub-accounts 0 and 1 opened, and client 7.
pub(crate) fn opened() -> (Harness, Client, Client) {
    let (mut h, owner, other) = harness();
    open(&mut h, &owner, 0);
    open(&mut h, &owner, 1);
    (h, owner, other)
}
