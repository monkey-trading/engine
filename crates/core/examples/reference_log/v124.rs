//! This module runs the session's `V124` part, which covers custody references of eight bytes. A vote activates the
//! version. The vote is mirrored at the vote contract's next event, after every block the staking mirror has passed.
//! Four commands then carry a reference of exactly eight bytes: a payerless deposit, a house capital movement, a
//! screened deposit and a retry of a screening. Each is rejected before it acts. A payerless deposit under a reference
//! of nine bytes is held, as in earlier versions. At the session's end, the client holds contracts of the next binary
//! ladders, and BTC is in the window of a rollback. The latest version's states then hold every record the root binds
//! (`tests/root_coverage.rs`).

use engine_core::access::{AccessDeposit, AccessReject};
use engine_core::command::{AdminCommand, Command};
use engine_core::eip712::deposit_screening_hash;
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;

use crate::common::close_spread::evidence;
use crate::common::{BTC, Harness, f};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v122::scheduled;

/// This part's proposal id.
const PROPOSAL: u64 = 1_240;

/// Activates `V124` by vote, then sends the rejected and the held deposits above.
pub(crate) fn session(h: &mut Harness) {
    // The `V123` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V124 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V124);

    let depositor = client(h);
    let eight = "0xref:08".to_string();
    let deposit = AccessDeposit {
        account: Some(depositor.account),
        payer: Some(depositor.account),
        amount: f("7"),
        chain_ref: eight.clone(),
    };
    let screening = evidence(h, deposit_screening_hash(&deposit), deposit.account, deposit.payer);
    let commands = [
        Command::Deposit { account: depositor.account, amount: f("7"), chain_ref: eight.clone() },
        Command::HouseCapital { amount: f("7"), chain_ref: eight.clone() },
        Command::AccessDeposit { deposit, evidence: screening.clone() },
        Command::RetryDepositScreening { chain_ref: eight.clone(), evidence: screening },
    ];
    for command in commands {
        let events = h.cmd(command);
        assert!(matches!(events[..], [Event::InputRefused { .. }]), "{events:?}");
    }
    assert!(!h.engine.held_deposits().contains_key(&eight) && !h.engine.is_credited(&eight));
    let events = h.cmd(Command::Deposit { account: depositor.account, amount: f("7"), chain_ref: "0xref:009".into() });
    let held = |event: &Event| matches!(event, Event::DepositHeld { reason: AccessReject::PayerMissing, .. });
    assert!(events.iter().any(held), "{events:?}");

    let start = mark(h, BTC);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}
