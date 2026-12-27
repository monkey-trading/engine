//! The custody build's reads stay bounded in its activation and after it: an activation that closes the epochs ended
//! builds the indexes only once the close is done, and a build over reversed receipts above the highest live one
//! leaves no run past the high-water mark for the next receipt to take in one unit.

use alloy_primitives::B256;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::deposits::DepositUpdate;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;

use super::common::micro::apply_both_ways;
use super::common::notes::{governed, holder, switch_rotation};
use super::common::{Client, harness_pq_public};
use super::reorg::{credit, receipt, rejected, revision};
use super::{MAX_RUN_READS, credit_cmd, decoded, support, terms, unit_reads};

/// The receipts each case records.
const RECEIPTS: u64 = 30;

#[test]
fn an_activation_that_closes_the_epochs_ended_builds_the_indexes_once_the_close_is_done() {
    // Under `V82` the activation crosses `V83`, which changes the reserves, so it closes the epoch ended first, one
    // member a unit, and the walks of `V114`, `V116`, `V118` and `V119` follow it.
    let mut h = governed(ProtocolVersion::V82, "90000000");
    switch_rotation(&mut h, false);
    let address = h.engine.operator().expect("an operator").address;
    h.admin(AdminCommand::SetOperatorPqKey { address, pq_key_id: harness_pq_public().key_id() });
    let client = holder(&mut h, 0x50, "1000");
    for id in 0..RECEIPTS {
        let deposit = receipt(id, 1_000 + id, 0x51, 0x52 + id as u8, client.account, "10");
        assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
    }
    let end = h.engine.staking().expect("staking is initialised").config.epoch_end(0);
    h.advance_to(end);
    let progress = Command::StakingProgress {
        block: h.log.len() as u64,
        block_hash: B256::repeat_byte(9),
        block_time: Some(end),
        named_turn: None,
    };
    h.cmd(progress);
    let coverage = h.engine.custody_deposit_coverage();
    let activation = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let ts = h.ts;
    // Unit by unit as whole: a build that ran while the close was still under way would end the command first.
    let (events, units) = apply_both_ways(&mut h.engine, ts, activation, true);
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::DistributionEpochClosed { epoch: 0, .. })), "{events:?}");
    let early = units.phases.iter().filter(|phase| **phase == engine_core::machine::Phase::Early).count() as u64;
    assert!(early > 2 * RECEIPTS, "the close and every walk ran: {early} early units");
    assert_eq!(h.engine.custody_deposit_coverage(), coverage, "the build took every receipt");
}

#[test]
fn a_credit_past_reversed_receipts_the_build_took_reads_a_bounded_number_of_runs() {
    // One live receipt at id 0, and at each even id up to 60 one credited and reversed, which leaves the ids from 1
    // to 60 missing: the build takes the reversed ones above the highest live id after every live one.
    let mut h = support::harness(ProtocolVersion::V118);
    let client = Client::new(0x61);
    super::common::close_spread::attest(&mut h, &client);
    assert_eq!(rejected(&credit(&mut h, &receipt(0, 1_000, 0x61, 0x60, client.account, "10"), client.account)), None);
    for n in 1..=RECEIPTS {
        let deposit = receipt(2 * n, 1_000 + n, 0x61, 0x60 + n as u8, client.account, "10");
        assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
        let observed_at_seq = revision(&h, &deposit);
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Reverse { receipt: deposit, observed_at_seq })));
    }
    let derived = terms(&mut h.engine);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V119 });
    assert_eq!(terms(&mut h.engine), derived, "the built coverage gives the derived one's terms");
    // A credit past them all opens no span over the runs the build left: no unit reads more than a few runs, not one a
    // reversal, while the exit terms' refresh after it names the gaps one a unit.
    let fresh = receipt(2 * RECEIPTS + 1, 2_000, 0x61, 0xf0, client.account, "10");
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: credit_cmd(&h, &fresh, client.account) };
    let reads = unit_reads(&mut decoded(&h.engine), &sequenced);
    let runs =
        |reads: &[engine_core::machine::Read]| reads.iter().filter(|read| read.collection == "custody_missing").count();
    let most = reads.iter().map(|(_, reads)| runs(reads)).max().expect("the credit runs a unit");
    assert!(most <= MAX_RUN_READS, "{most} reads of the missing runs in one unit");
    let events = h.engine.apply(&sequenced).expect("in sequence");
    assert_eq!(rejected(&events), None, "{events:?}");
    h.log.push(sequenced);
    let after = terms(&mut h.engine);
    assert_eq!(after.deposit_cursor, 2 * RECEIPTS + 2, "{after:?}");
}
