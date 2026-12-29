//! The test sequencer's counted inputs: deposits whose events the vault's counter consumes as the custody frontier
//! passes them, so the counters a checkpoint's digest commits to move.

use engine_core::command::Command;
use engine_core::{Engine, Fixed};
use tokio::sync::oneshot;

use super::{CHECKPOINT_EVERY, TRADER, TestSequencer};
use crate::sequencer::Request;

impl TestSequencer {
    /// Credits and finalises the trader's deposit `id`, a receipt in block `id + 1` carrying its event, which the
    /// vault's counter consumes once the custody frontier passes the id (`pass_deposits`).
    pub async fn credit_deposit(&self, id: u64) {
        use engine_core::deposits::{DepositBeneficiary, DepositReceipt, DepositUpdate};
        use engine_core::inputs::ReceiptEvent;
        let receipt = DepositReceipt {
            block: id + 1,
            block_hash: engine_core::eip712::B256::repeat_byte(u8::try_from(id + 1).unwrap()),
            tx_hash: engine_core::eip712::B256::repeat_byte(0x40 + u8::try_from(id).unwrap()),
            log_index: 0,
            transaction_deposit_index: 0,
            deposit_id: id,
            beneficiary: DepositBeneficiary::Trader { account: TRADER },
            amount: Fixed::from_int(10),
            event: Some(ReceiptEvent {
                time: u64::try_from(crate::clock::now_ms() / 1_000).unwrap(),
                from: Some(TRADER),
            }),
        };
        let credit = DepositUpdate::Credit { receipt: receipt.clone() };
        self.submit(Command::CustodyDeposit(Box::new(credit))).await;
        let reference = receipt.reference();
        let (reply, rx) = oneshot::channel();
        let query = Box::new(move |e: &Engine| {
            let _ = reply.send(e.recorded_deposit(&reference).map(|recorded| recorded.updated_at_seq));
        });
        self.tx.send(Request::Query(query)).await.expect("sequencer running");
        let observed_at_seq = rx.await.expect("sequencer replied").expect("the credit is recorded");
        let finalise = DepositUpdate::Finalise { receipt, observed_at_seq };
        let events = self.submit(Command::CustodyDeposit(Box::new(finalise))).await;
        assert!(!events.is_empty(), "the finalisation applies");
    }

    /// Moves the custody frontier past the first `deposits` deposits, which the vault's counter then counts.
    pub async fn pass_deposits(&self, deposits: u64) {
        let frontier = engine_core::deposits::CustodyCheckpoint {
            block: deposits,
            block_hash: engine_core::eip712::B256::repeat_byte(u8::try_from(deposits).unwrap()),
            deposit_count: deposits,
        };
        self.submit(Command::CustodyFinalised(frontier)).await;
    }

    /// Records the log's input counters, then moves the vault's: the first deposit is passed by the command of the
    /// second counted checkpoint, and the second by the very next. Returns the seqs the counters are recorded at and
    /// of the first two checkpoints after, `before` and `lacked`, three commands apart.
    pub async fn count_moving_inputs(&self) -> (u64, u64, u64) {
        let counted_from = self.next_seq().await;
        self.count_inputs().await;
        self.credit_deposit(0).await;
        self.credit_deposit(1).await;
        let before = self.tick_to_checkpoint().await;
        self.submit(Command::Tick).await;
        let lacked = before + CHECKPOINT_EVERY;
        while self.next_seq().await < lacked {
            self.submit(Command::Tick).await;
        }
        self.pass_deposits(1).await;
        self.pass_deposits(2).await;
        for _ in 0..12 {
            self.submit(Command::Tick).await;
        }
        (counted_from, before, lacked)
    }
}
