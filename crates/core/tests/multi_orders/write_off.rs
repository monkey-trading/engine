//! A refused multi-leg order puts back the write-off a leg's fill counted against a reversed deposit, and from `V117`,
//! when no leg writes anything off before the order is accepted, leaves the write-offs as they were; an accepted one,
//! stepped unit by unit, puts its write-off into a kept tree's root as the live path does. A leg can leave an
//! account flat with negative cash only where its equity lies between its close-out level and what closing costs, so
//! the close-out level is set to 0.01% of the requirement here; the client's deposit is reversed while a long it holds
//! carries equity of a few cents, and its close then costs more than that.

use super::rollback::refused_command;
use super::*;
use common::batch::multi_order_screened;
use common::close_spread::{attest, ceilings, install_expect, source_key};
use common::micro::copy;
use common::{HOUSE_CAPITAL, Harness};
use engine_core::Fixed;
use engine_core::access::AccessPolicy;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::deposits::DepositUpdate;
use engine_core::machine::{CommandInput, Continuation};
use engine_core::params::ProtocolParams;
use reorg::{credit, receipt, rejected, revision};
use support::{DAY_MS, EXCESS, USDC};

/// `support::harness(version)` with the close-out level at 1 bp of the requirement.
pub(super) fn harness(version: ProtocolVersion) -> Harness {
    let floor = Fixed::from_int(HOUSE_CAPITAL) - Fixed::from_raw(EXCESS as i128 * USDC);
    let mut h = Harness::staking(floor, DAY_MS, 3 * DAY_MS);
    let params =
        ProtocolParams { closeout_level_bps: 1, ..h.engine.params().expect("genesis sets parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(params));
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 1_000 }));
    h.admin(AdminCommand::ActivateProtocol { version });
    let (block, chain_ref) = (h.log.len() as u64, format!("0xswitch:{}", h.log.len()));
    h.cmd(Command::SwitchRotation { enabled: true, election_cancelled: false, block, chain_ref, input: None });
    h
}

#[test]
fn a_refusal_puts_back_a_write_off_counted_against_a_reversed_deposit() {
    refused_after_a_reversal(V101);
}

/// From `V114` to `V116`, the leg's write-off and the refusal's undo leave the kept tree's leaf of the reversed deposit
/// as a tree built afresh holds it; from `V117` no leg writes anything off.
#[test]
fn from_v114_a_refusal_puts_back_the_kept_leaf_of_a_reversed_deposit() {
    refused_after_a_reversal(ProtocolVersion::V116);
}

#[test]
fn from_v117_a_refused_order_leaves_the_write_offs_against_a_reversed_deposit_as_they_were() {
    refused_after_a_reversal(super::binaries::V117);
}

/// At `version`, a reversal leaves the client's long a few cents of equity, and an order whose first leg closes it,
/// which before `V117` writes the shortfall off, and whose second has no price, is refused as a command that spent
/// only its nonce. From `V114` every command from the deposit's credit on checks the kept root against a tree built
/// afresh.
fn refused_after_a_reversal(version: ProtocolVersion) {
    let mut h = harness(version);
    h.fresh_roots = version >= ProtocolVersion::V114;
    h.price(BTC, "100000");
    h.cmd(Command::Tick);
    let client = Client::new(82);
    attest(&mut h, &client);
    let deposit = receipt(1, 9_001, 0xa1, 0xb1, client.account, "1000");
    assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
    let bought = trade(&mut h, &client, BTC, Side::Buy, "0.05", "100000");
    assert_eq!(fills(&bought).len(), 1, "{bought:?}");
    // The deposit is reversed with the long at a few cents of equity, above its close-out level.
    h.price(BTC, "100015");
    let observed_at_seq = revision(&h, &deposit);
    let reverse = DepositUpdate::Reverse { receipt: deposit.clone(), observed_at_seq };
    let events = h.cmd(Command::CustodyDeposit(Box::new(reverse)));
    assert!(!events.iter().any(|e| matches!(e, Event::BadDebt { .. } | Event::CloseOut { .. })), "{events:?}");
    assert!(h.engine.accounts()[&client.account].positions.contains_key(&BTC), "the long is held");
    // Closing it costs more than its equity: a close-all on a copy leaves the account flat below zero and the house
    // writes the shortfall off against the reversed deposit.
    let mut probe = replayed(&h);
    let closing = common::batch::close_all(
        &h,
        &client,
        client.account,
        h.engine.next_request_nonce(client.account),
        common::batch::closes(&[BTC], "100015"),
        None,
    );
    let at = engine_core::command::Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: closing };
    let written_off = probe.apply(&at).expect("in sequence");
    assert!(written_off.iter().any(|event| matches!(event, Event::BadDebt { .. })), "{written_off:?}");
    // Before `V117` the order's BTC leg does the same, and from it the leg writes nothing off; its second leg, with no
    // price, refuses the order.
    let specs = legs(&[(BTC, Side::Sell, "0.05", "100015"), (ETH, Side::Sell, "1", "4000")]);
    let n = h.engine.next_request_nonce(client.account);
    let cmd = multi_order_screened(&h, &client, (client.account, client.account), n, specs, true, None);
    let ((leg, reason), _) = refused_command(&mut h, (&client, client.account), cmd);
    assert_eq!(leg, Some(1), "{reason:?}");
}

/// Before `V117` an accepted order's second leg writes its shortfall off into the order's overlay, and the later unit
/// that applies the overlay puts it in the state (`Engine::restore_parts`).
#[test]
fn a_stepped_order_puts_its_overlay_write_off_into_the_kept_tree() {
    stepped_write_off(ProtocolVersion::V116);
}

/// From `V117` no leg settles the debt: the accepted order does, once its overlay is applied.
#[test]
fn from_v117_a_stepped_order_puts_its_settled_write_off_into_the_kept_tree() {
    stepped_write_off(super::binaries::V117);
}

/// At `version`, an accepted order whose last leg leaves its account flat below zero writes the shortfall off against
/// the reversed deposit. Stepped unit by unit on a kept tree that takes a root after every unit, as a dispute's claims
/// do, the root after the order is the live path's and a rebuild's.
fn stepped_write_off(version: ProtocolVersion) {
    let mut h = harness(version);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    h.cmd(Command::Tick);
    let client = Client::new(83);
    attest(&mut h, &client);
    let deposit = receipt(1, 9_002, 0xa2, 0xb2, client.account, "1000");
    assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
    assert_eq!(fills(&trade(&mut h, &client, BTC, Side::Buy, "0.05", "100000")).len(), 1);
    h.price(ETH, "4000");
    assert_eq!(fills(&trade(&mut h, &client, ETH, Side::Buy, "0.01", "4000")).len(), 1);
    // The deposit is reversed with both longs at a few cents of equity, above their close-out level.
    h.price(BTC, "100015");
    h.price(ETH, "4000");
    let observed_at_seq = revision(&h, &deposit);
    let reverse = DepositUpdate::Reverse { receipt: deposit.clone(), observed_at_seq };
    let events = h.cmd(Command::CustodyDeposit(Box::new(reverse)));
    assert!(!events.iter().any(|e| matches!(e, Event::BadDebt { .. } | Event::CloseOut { .. })), "{events:?}");
    // One order closes both longs; its second leg leaves the account flat below zero.
    h.price(BTC, "100015");
    h.price(ETH, "4000");
    let specs = legs(&[(BTC, Side::Sell, "0.05", "100015"), (ETH, Side::Sell, "0.01", "4000")]);
    let n = h.engine.next_request_nonce(client.account);
    let cmd = multi_order_screened(&h, &client, (client.account, client.account), n, specs, true, None);
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let mut stepped = copy(&h.engine);
    stepped.state_root();
    let events = h.engine.apply(&sequenced).expect("in sequence");
    let wrote_off = |event: &Event| matches!(event, Event::BadDebt { account, .. } if *account == client.account);
    assert!(events.iter().any(wrote_off), "{events:?}");
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    let mut released = Vec::new();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = stepped.step(continuation, &input).expect("an honest unit");
        released.extend(report.events);
        stepped.state_root();
    }
    assert_eq!(released, events);
    let root = h.engine.state_root();
    assert_eq!(stepped.state_root(), root, "the kept tree's root after the order is the live path's");
    assert_eq!(copy(&stepped).state_root(), root, "and a rebuild's");
}
