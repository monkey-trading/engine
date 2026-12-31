//! A frontier's advance covers each receipt at or below its block, then forgets each missing run and recorded
//! principal below its new base, one a unit.

use alloy_primitives::B256;
use engine_core::command::Command;
use engine_core::deposits::{CustodyCheckpoint, DepositUpdate};
use engine_core::machine::Phase;
use engine_core::protocol::ProtocolVersion;

use crate::common::Harness;
use crate::common::micro::apply_both_ways;
use crate::{FRONTIER_BLOCK, populated};

#[test]
fn a_frontier_advance_covers_each_receipt_then_forgets_each_run_below_its_base_a_unit() {
    let (mut h, _) = populated(ProtocolVersion::LATEST, 60);
    let checkpoint = finalised_through(&mut h, FRONTIER_BLOCK + 30);
    let markets = h.engine.markets().len() as u64;
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyFinalised(checkpoint), true);
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(h.engine.custody_checkpoint(), Some(checkpoint));
    // A unit a receipt covered and a run or principal forgotten, the last refreshing the exit terms.
    let dispatch = units.units_in(Phase::Dispatch);
    assert!(dispatch > 30, "{dispatch} units for 30 blocks' receipts and the runs below the base");
    assert!(units.largest_read_in[&Phase::Dispatch] <= markets + 64, "{:?}", units.largest_read_in);
}

#[test]
fn before_the_indexes_are_committed_a_frontier_advance_takes_one_unit() {
    let (mut h, _) = populated(ProtocolVersion::V114, 20);
    let checkpoint = finalised_through(&mut h, FRONTIER_BLOCK + 10);
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyFinalised(checkpoint), true);
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(units.units_in(Phase::Dispatch), 1, "the derived coverage takes the advance in one unit");
}

#[test]
fn a_frontier_the_rules_refuse_is_refused_in_its_first_unit() {
    let (mut h, _) = populated(ProtocolVersion::LATEST, 10);
    // A receipt below it is still unfinalised.
    let ahead = CustodyCheckpoint { block: FRONTIER_BLOCK + 5, block_hash: B256::repeat_byte(0x61), deposit_count: 6 };
    let (events, units) = apply_both_ways(&mut h.engine, h.ts, Command::CustodyFinalised(ahead), true);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(units.units_in(Phase::Dispatch), 1);
}

/// Finalises every receipt at or below `block`, sequenced in `h`, and returns the frontier there: its deposit count
/// one past the highest id at or below it.
pub(crate) fn finalised_through(h: &mut Harness, block: u64) -> CustodyCheckpoint {
    let records = h.engine.unfinalised_deposit_records(0, block);
    let count = records.iter().map(|record| record.receipt.deposit_id + 1).max().expect("receipts below the block");
    for record in records {
        let finalise = DepositUpdate::Finalise { receipt: record.receipt, observed_at_seq: record.updated_at_seq };
        h.cmd(Command::CustodyDeposit(Box::new(finalise)));
    }
    CustodyCheckpoint { block, block_hash: B256::repeat_byte(0x60), deposit_count: count }
}
