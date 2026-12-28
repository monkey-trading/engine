//! A finalised frontier's advance over `MASS_RECEIPTS` (100,000) live receipts above it, every fifth vault id
//! skipped, with the custody indexes committed: whole, and unit by unit, each unit covering a receipt or forgetting a
//! missing run or recorded principal below the new base; and one more credit past a gap unit by unit, its refresh
//! naming the lowest gaps from the base one a unit.

use alloy_primitives::B256;
use engine_core::command::Command;
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::protocol::ProtocolVersion;

use crate::common::micro::copy;
use crate::common::{Client, Harness, f};
use crate::report::timed;
use crate::support::{finish, report, unit_reads};

/// The block of the first frontier, below every receipt's.
const FRONTIER_BLOCK: u64 = 900;

/// The receipts above the frontier; `MASS_RECEIPTS` sets another count.
fn receipts() -> u64 {
    std::env::var("MASS_RECEIPTS").ok().map_or(100_000, |n| n.parse().expect("a count"))
}

/// A harness at the latest rules whose `receipts` deposits, one a block above a frontier at `FRONTIER_BLOCK`, are each
/// credited and final, and the frontier that covers them all.
fn book(receipts: u64) -> (Harness, CustodyCheckpoint) {
    let mut h = crate::staking::harness(ProtocolVersion::LATEST);
    let client = Client::new(0x51);
    crate::common::close_spread::attest(&mut h, &client);
    let frontier = CustodyCheckpoint { block: FRONTIER_BLOCK, block_hash: B256::repeat_byte(0x50), deposit_count: 0 };
    h.cmd(Command::CustodyFinalised(frontier));
    let mut id = 0u64;
    for n in 0..receipts {
        id += if n % 5 == 4 { 2 } else { 1 };
        let receipt = receipt(id, FRONTIER_BLOCK + 1 + n, &client);
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() })));
        let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).expect("credited").updated_at_seq;
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt, observed_at_seq })));
    }
    let block = FRONTIER_BLOCK + receipts;
    (h, CustodyCheckpoint { block, block_hash: B256::repeat_byte(0x60), deposit_count: id + 1 })
}

/// `client`'s deposit of 10 USDC at vault id `id` in block `block`, from a transaction of its own.
fn receipt(id: u64, block: u64, client: &Client) -> DepositReceipt {
    let mut tx = [0u8; 32];
    tx[..8].copy_from_slice(&id.to_be_bytes());
    DepositReceipt {
        block,
        block_hash: B256::repeat_byte(0x52),
        tx_hash: B256::from(tx),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account: client.account },
        amount: f("10"),
        event: None,
    }
}

/// The advance over every receipt, whole.
#[test]
#[ignore = "100k-receipt benchmark: run in an isolated CPU window"]
fn mass_frontier_advance() {
    let receipts = receipts();
    let (mut h, frontier) = book(receipts);
    let cmd = Command::CustodyFinalised(frontier);
    let (events, us) = timed(|| h.cmd(cmd));
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(h.engine.custody_checkpoint(), Some(frontier));
    report("mass_frontier_advance", us, &events, &format!("receipts={receipts}"));
    finish();
}

/// The advance over every receipt, unit by unit, each unit held to every listed market and `UNIT_READS` entries.
#[test]
#[ignore = "100k-receipt benchmark: run in an isolated CPU window"]
fn mass_frontier_advance_units() {
    let (h, frontier) = book(receipts());
    let events = unit_reads(
        "mass_frontier_advance_units",
        copy(&h.engine),
        (h.ts, Command::CustodyFinalised(frontier)),
        Phase::Dispatch,
    );
    assert!(events.is_empty(), "{events:?}");
}

/// One more credit, past a gap, unit by unit: its refresh names each of the lowest gaps from the base in a unit, each
/// unit held to every listed market and `UNIT_READS` entries.
#[test]
#[ignore = "100k-receipt benchmark: run in an isolated CPU window"]
fn mass_credit_units() {
    let receipts = receipts();
    let (h, frontier) = book(receipts);
    let credit = receipt(frontier.deposit_count + 1, FRONTIER_BLOCK + 1 + receipts, &Client::new(0x51));
    let cmd = Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: credit }));
    let events = unit_reads("mass_credit_units", copy(&h.engine), (h.ts, cmd), Phase::Dispatch);
    assert!(!events.iter().any(|event| matches!(event, Event::CustodyDepositRejected { .. })), "{events:?}");
}
