//! With the custody indexes committed, the custody commands whose work grows with the receipts above the finalised
//! frontier run one receipt, move or kept deposit a unit through `Engine::step`, whole and unit by unit to the same
//! events, roots and entry digests: a frontier advance covers each receipt, then forgets each missing run and recorded
//! principal below its new base; a reorganisation checks, plans and applies each move; a credit repays the write-offs
//! kept against its deposit one kept deposit a unit. A continuation no unit can go on from is refused, and the
//! horizon's bound stays at or above the units of a reorganisation whose later repayments walk what its earlier moves
//! keep. Every unit of each such command proves from its witness (`witness`).

mod common;
#[allow(dead_code)]
#[path = "deposit_reorganisation/support.rs"]
mod reorg;
#[allow(dead_code)]
#[path = "staking/support.rs"]
mod support;

#[path = "resumable_custody/frontier.rs"]
mod frontier;
#[path = "resumable_custody/malformed.rs"]
mod malformed;
#[path = "resumable_custody/naming.rs"]
mod naming;
#[path = "resumable_custody/reorganisation.rs"]
mod reorganisation;
#[path = "resumable_custody/repayment_bound.rs"]
mod repayment_bound;
#[path = "resumable_custody/witness.rs"]
mod witness;

use alloy_primitives::B256;
use common::{Client, Harness, f};
use engine_core::command::Command;
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::protocol::ProtocolVersion;
use reorg::{credit, rejected, revision};

/// The block of the frontier the populated cases start from, below every receipt's.
const FRONTIER_BLOCK: u64 = 900;

/// A client's `receipts` deposits of 10 USDC above a finalised frontier at `FRONTIER_BLOCK`, under `version`: one a
/// block, every fifth id skipped, every fourth credited after a screening, and every seventh reversed and credited
/// again in a later block. The client.
fn populated(version: ProtocolVersion, receipts: u64) -> (Harness, Client) {
    let mut h = support::harness(version);
    let client = Client::new(0x51);
    common::close_spread::attest(&mut h, &client);
    let settled = deposit(0, FRONTIER_BLOCK, &client);
    assert_eq!(rejected(&credit(&mut h, &settled, client.account)), None);
    let observed_at_seq = revision(&h, &settled);
    h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt: settled.clone(), observed_at_seq })));
    let frontier = CustodyCheckpoint { block: FRONTIER_BLOCK, block_hash: B256::repeat_byte(0x50), deposit_count: 1 };
    h.cmd(Command::CustodyFinalised(frontier));
    let mut id = 1;
    for n in 0..receipts {
        id += if n % 5 == 4 { 2 } else { 1 };
        let receipt = deposit(id, FRONTIER_BLOCK + 1 + n, &client);
        let events = if n % 4 == 0 {
            credit(&mut h, &receipt, client.account)
        } else {
            h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() })))
        };
        assert_eq!(rejected(&events), None, "{events:?}");
        if n % 7 == 6 {
            let observed_at_seq = revision(&h, &receipt);
            h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Reverse {
                receipt: receipt.clone(),
                observed_at_seq,
            })));
            let again =
                DepositReceipt { block: receipt.block + receipts, block_hash: B256::repeat_byte(0x53), ..receipt };
            let events = h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: again })));
            assert_eq!(rejected(&events), None, "{events:?}");
        }
    }
    (h, client)
}

/// A credit of `receipt`, as the custody adapter sequences one.
fn credit_command(receipt: &DepositReceipt) -> Command {
    Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() }))
}

/// Reverses `receipt`, at its last revision.
fn reverse(h: &mut Harness, receipt: &DepositReceipt) {
    let observed_at_seq = revision(h, receipt);
    let reverse = DepositUpdate::Reverse { receipt: receipt.clone(), observed_at_seq };
    assert_eq!(rejected(&h.cmd(Command::CustodyDeposit(Box::new(reverse)))), None);
}

/// `client`'s deposit of 10 USDC at vault id `id` in block `block`, from a transaction of its own.
fn deposit(id: u64, block: u64, client: &Client) -> DepositReceipt {
    let mut tx = [0u8; 32];
    tx[..8].copy_from_slice(&(id + 1).to_be_bytes());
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
