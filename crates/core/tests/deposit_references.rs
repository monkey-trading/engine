//! These tests send commands through `Engine::apply` with custody references whose held-deposit leaf key could equal a
//! queued withdrawal's leaf key.
//!
//! A held deposit's leaf key hashes the bytes of its reference under kind byte 33. A queued withdrawal's leaf key
//! hashes the eight big-endian bytes of its request seq under the same kind byte. In protocol version `V124` and later,
//! every command that can record a held deposit under a reference it carries rejects a reference of exactly eight bytes
//! before it acts. The activation to `V124` is rejected while a held or pending deposit has such a reference. A held
//! deposit and a queued withdrawal therefore keep a leaf each. The root the engine stores is then the root of a tree
//! built afresh from its state.
//!
//! Most tests compare the stored root with a freshly built tree's root after every command. The test that puts two
//! commands into one root compares the two roots once, after both commands. The test of the trace limit compares no
//! roots. In protocol versions up to `V123`, the engine holds a deposit under a reference of eight bytes.

mod common;
#[path = "withdrawals/setup.rs"]
mod setup;

use common::close_spread::{attest, ceilings, evidence, install_expect, source_key};
use common::sub_accounts::withdraw_as;
use common::{Client, Harness, f};
use engine_core::Fixed;
use engine_core::access::{AccessDeposit, AccessEvidence, AccessPolicy, AccessReject, SourceFailure};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::eip712::{B256, deposit_screening_hash};
use engine_core::event::Event;
use engine_core::merkle::QUEUED_SEQ_BYTES;
use engine_core::protocol::ProtocolVersion;

/// A version before the one that rejects a custody reference of eight bytes.
const BEFORE: ProtocolVersion = ProtocolVersion::V123;

/// Builds a harness at `version` with the access policy set, and a declared client. The client deposited 10 USDC and
/// won 100 under `V22`, on a house holding 10 USDC of cash, so a withdrawal of 110 USDC is paid only in part. The
/// harness checks each later command's root against a tree built afresh.
fn funded(version: ProtocolVersion) -> (Harness, Client) {
    let mut h = setup::v22();
    let client = Client::new(0x51);
    setup::deposit(&mut h, client.account, "10");
    setup::win(&mut h, client.account);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 1_000 }));
    h.admin(AdminCommand::ActivateProtocol { version });
    attest(&mut h, &client);
    h.fresh_roots = true;
    (h, client)
}

/// Returns the eight big-endian bytes of `seq` as a reference, which is the input of `seq`'s queue key.
fn queue_key_reference(seq: u64) -> String {
    String::from_utf8(seq.to_be_bytes().to_vec()).expect("a seq below 128 is seven NUL bytes and an ASCII byte")
}

/// Returns the one event that a command carrying a custody reference of eight bytes gets in `V124` and later.
fn refused() -> Vec<Event> {
    let reason = format!("a custody reference is {QUEUED_SEQ_BYTES} bytes, the length of a queued withdrawal's seq");
    vec![Event::InputRefused { reason }]
}

/// Sends a payerless deposit of 7 USDC to `client` under `chain_ref`, which the access rules hold when it acts.
fn hold(h: &mut Harness, client: &Client, chain_ref: String) -> Vec<Event> {
    h.cmd(Command::Deposit { account: client.account, amount: f("7"), chain_ref })
}

/// Sends a deposit of 7 USDC to `client`, paid by `client`, under `chain_ref`, while the screening source is
/// unavailable, and checks that it is pending.
fn pend(h: &mut Harness, client: &Client, chain_ref: &str) {
    let deposit = AccessDeposit {
        account: Some(client.account),
        payer: Some(client.account),
        amount: f("7"),
        chain_ref: chain_ref.into(),
    };
    let evidence = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let events = h.cmd(Command::AccessDeposit { deposit, evidence });
    let pending = |e: &Event| matches!(e, Event::DepositPending { reason: AccessReject::SourceUnavailable, .. });
    assert!(matches!(&events[..], [event] if pending(event)), "{events:?}");
}

/// Requests a withdrawal of 110 USDC at the next seq, and checks that its unpaid part is queued at that seq.
fn queue(h: &mut Harness, client: &Client) -> u64 {
    let seq = h.log.len() as u64;
    let events = withdraw_as(h, client, client.account, "110", client.account);
    let queued = |e: &Event| matches!(e, Event::WithdrawalQueued { requested_seq, .. } if *requested_seq == seq);
    assert!(events.iter().any(queued), "{events:?}");
    seq
}

/// Returns the total principal of the deposits the engine holds.
fn held_total(h: &Harness) -> Fixed {
    h.engine.held_deposits().values().map(|held| held.deposit.amount).sum()
}

/// Builds a screened deposit to `client`, paid by `client`, of `amount` under `chain_ref`, with clear evidence.
fn screened(h: &Harness, client: &Client, amount: &str, chain_ref: &str) -> Command {
    let deposit = AccessDeposit {
        account: Some(client.account),
        payer: Some(client.account),
        amount: f(amount),
        chain_ref: chain_ref.into(),
    };
    let evidence = evidence(h, deposit_screening_hash(&deposit), deposit.account, deposit.payer);
    Command::AccessDeposit { deposit, evidence }
}

#[test]
fn every_command_that_records_a_held_deposit_rejects_a_reference_of_eight_bytes() {
    let (mut h, client) = funded(ProtocolVersion::LATEST);
    let eight = "0xref:08".to_string();
    assert_eq!(eight.len(), QUEUED_SEQ_BYTES);
    let (balance, house_cash) = (h.balance(client.account), h.engine.house_cash());
    let commands = [
        Command::Deposit { account: client.account, amount: f("7"), chain_ref: eight.clone() },
        Command::HouseCapital { amount: f("7"), chain_ref: eight.clone() },
        screened(&h, &client, "7", &eight),
        Command::RetryDepositScreening {
            chain_ref: eight.clone(),
            evidence: AccessEvidence::Failed { reason: SourceFailure::Unavailable },
        },
    ];
    for command in commands {
        assert_eq!(h.cmd(command), refused());
    }
    assert!(h.engine.held_deposits().is_empty());
    assert!(h.engine.pending_deposits().is_empty());
    assert!(!h.engine.is_credited(&eight));
    assert_eq!((h.balance(client.account), h.engine.house_cash()), (balance, house_cash));
}

#[test]
fn a_held_deposit_cannot_take_the_leaf_of_a_queued_withdrawal() {
    let (mut h, client) = funded(ProtocolVersion::LATEST);
    let seq = queue(&mut h, &client);
    assert_eq!(hold(&mut h, &client, queue_key_reference(seq)), refused());
    assert!(h.engine.held_deposits().is_empty());
    // The queued remainder keeps its leaf, so the client can still claim it in an exit.
    let root = B256::from(h.engine.state_root());
    let proof = h.engine.exit_proof(client.account).expect("an exit proof under the latest version");
    let queued: Vec<u64> = proof.queued.iter().map(|queued| queued.queued.requested_seq).collect();
    assert_eq!(queued, [seq]);
    assert!(proof.queued[0].verify(root));
}

#[test]
fn a_queued_withdrawal_cannot_take_the_leaf_of_a_held_deposit() {
    let (mut h, client) = funded(ProtocolVersion::LATEST);
    let nine = "0xheld:09".to_string();
    assert!(hold(&mut h, &client, nine.clone()).iter().any(|e| matches!(e, Event::DepositHeld { .. })));
    let seq = h.log.len() as u64 + 1;
    assert_eq!(hold(&mut h, &client, queue_key_reference(seq)), refused());
    assert_eq!(queue(&mut h, &client), seq);
    // The exit sets aside exactly the principal the engine holds.
    h.engine.state_root();
    let terms = h.engine.exit_terms_proof().expect("exit terms under the latest version").terms;
    assert_eq!((terms.held, held_total(&h)), (f("7"), f("7")));
    assert_eq!(h.engine.held_deposits().keys().collect::<Vec<_>>(), [&nine]);
}

#[test]
fn one_root_over_a_queued_withdrawal_and_a_rejected_hold_computes() {
    let (mut h, client) = funded(ProtocolVersion::LATEST);
    h.fresh_roots = false;
    h.engine.state_root();
    let seq = queue(&mut h, &client);
    assert_eq!(hold(&mut h, &client, queue_key_reference(seq)), refused());
    // Both commands' leaf writes fall into this one root, which a tree built afresh from the state agrees with.
    h.assert_fresh_root("after the queue and the rejected hold");
}

#[test]
fn references_of_seven_and_nine_bytes_are_held_as_before() {
    let (mut h, client) = funded(ProtocolVersion::LATEST);
    for reference in ["0xref:7", "0xref:009"] {
        let events = hold(&mut h, &client, reference.into());
        let held = |e: &Event| matches!(e, Event::DepositHeld { reason: AccessReject::PayerMissing, .. });
        assert!(events.iter().any(held), "{reference}: {events:?}");
    }
    assert_eq!(held_total(&h), f("14"));
}

#[test]
fn an_earlier_version_holds_a_reference_of_eight_bytes() {
    let (mut h, client) = funded(BEFORE);
    assert!(!BEFORE.rejects_eight_byte_references() && ProtocolVersion::LATEST.rejects_eight_byte_references());
    let events = hold(&mut h, &client, "0xref:08".into());
    assert!(events.iter().any(|e| matches!(e, Event::DepositHeld { reason: AccessReject::PayerMissing, .. })));
    assert_eq!(held_total(&h), f("7"));
}

#[test]
fn an_activation_over_a_held_reference_of_eight_bytes_is_rejected() {
    let (mut h, client) = funded(BEFORE);
    // The eight-byte reference sorts last, so the walk reads another deposit before it.
    for reference in ["0xref:7", "0xref:88"] {
        assert!(hold(&mut h, &client, reference.into()).iter().any(|e| matches!(e, Event::DepositHeld { .. })));
    }
    let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    let reason = format!(
        "a held deposit's custody reference is {QUEUED_SEQ_BYTES} bytes, the length of a queued withdrawal's seq"
    );
    assert!(events.contains(&Event::AdminRejected { reason }), "{events:?}");
    assert_eq!(h.engine.protocol_version(), BEFORE);
}

#[test]
fn an_activation_over_held_and_pending_references_of_other_lengths_applies() {
    let (mut h, client) = funded(BEFORE);
    for reference in ["0xref:7", "0xref:009"] {
        assert!(hold(&mut h, &client, reference.into()).iter().any(|e| matches!(e, Event::DepositHeld { .. })));
    }
    for reference in ["0xpnd:7", "0xpend:09"] {
        pend(&mut h, &client, reference);
    }
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::LATEST);
    assert_eq!(held_total(&h), f("14"));
    assert_eq!(h.engine.pending_deposits().len(), 2);
}

#[test]
fn an_activation_over_a_pending_reference_of_eight_bytes_is_rejected() {
    let (mut h, client) = funded(BEFORE);
    // The eight-byte reference sorts last, so the walk reads another deposit before it.
    for reference in ["0xpnd:7", "0xpnd:88"] {
        pend(&mut h, &client, reference);
    }
    let events = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }));
    let reason = format!(
        "a pending deposit's custody reference is {QUEUED_SEQ_BYTES} bytes, the length of a queued withdrawal's seq"
    );
    assert!(events.contains(&Event::AdminRejected { reason }), "{events:?}");
    assert_eq!(h.engine.protocol_version(), BEFORE);
}

#[test]
fn the_trace_bound_covers_an_activation_over_many_held_deposits() {
    let (mut h, client) = funded(BEFORE);
    h.fresh_roots = false;
    for n in 0..2_000 {
        hold(&mut h, &client, format!("0xheld:{n:04}"));
    }
    let cmd = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let activation = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let (units, bound) = (h.engine.count_units(&activation), h.engine.trace_bound_at_own_size(&activation));
    assert!(units > 2_000, "the activation reads each held deposit in a unit of its own: {units} units");
    assert!(units <= bound, "{units} units, past the bound of {bound}");
}
