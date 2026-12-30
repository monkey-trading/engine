//! The relayer's sends for every game the defender plays at once. Each is submitted in its turn, the earliest deadline
//! first and, among sends due together, the first to ask, so a first move due soon never queues behind openings due
//! later. A send waits for its transaction to land after its turn, while the next send is submitted, so a burst of
//! challenges lands in about the time one transaction takes, not that time for each.
//!
//! The account's nonces are given here, one after another, so sends in flight together never share one. A nonce is
//! taken from the endpoint's count of the account's transactions, `pending`, whenever this does not know the next: at
//! the first send, and after a send whose outcome leaves it unknown (a failed or unanswered submission, a transaction
//! that does not land in time, or a turn dropped while it submitted). A transaction the chain dropped therefore leaves
//! no gap: the next send takes its nonce from the count and fills it. A refused estimate takes no nonce.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use alloy::primitives::Address;
use alloy::rpc::types::{Filter, Log};
use tokio::sync::Notify;

use crate::dispute::chain::{Due, Refusal, Sends, Submits};

/// One account's sends for the games it plays side by side, submitted in deadline order and waited for together.
pub(crate) struct DeadlineSends<S> {
    pub(super) sends: S,
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
}

/// The sends waiting for their turn, by deadline and then by the order they asked in, whether one is submitting, and
/// the account's next nonce while it is known. `recount` marks a nonce found unknown while a send submitted, so that
/// send's outcome does not make it known again.
#[derive(Default)]
struct Queue {
    waiting: BTreeSet<(Due, u64)>,
    asked: u64,
    submitting: bool,
    nonce: Option<u64>,
    recount: bool,
}

impl Queue {
    /// Forgets the account's next nonce, so the next send counts it again, also past a submission in flight.
    fn forget_nonce(&mut self) {
        self.nonce = None;
        self.recount = self.submitting;
    }
}

impl<S> DeadlineSends<S> {
    /// Sends through `sends`, in deadline order.
    pub(crate) fn new(sends: S) -> Self {
        Self { sends, queue: Arc::default(), turns: Arc::new(Notify::new()) }
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Waits for the turn of a send due at `due`: none submits, and no send waiting is due earlier or asked earlier
    /// among those due together. The turn ends when the returned guard drops, as does the place in the queue of a send
    /// dropped while it waits.
    async fn turn(&self, due: Due) -> Turn {
        let ticket = {
            let mut queue = self.queue();
            queue.asked += 1;
            let ticket = (due, queue.asked);
            queue.waiting.insert(ticket);
            ticket
        };
        let mut waiting = Waiting { queue: self.queue.clone(), turns: self.turns.clone(), ticket: Some(ticket) };
        loop {
            let notified = self.turns.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut queue = self.queue();
                if !queue.submitting && queue.waiting.first() == Some(&ticket) {
                    queue.waiting.remove(&ticket);
                    queue.submitting = true;
                    waiting.ticket = None;
                    return Turn { queue: self.queue.clone(), turns: self.turns.clone(), settled: false };
                }
            }
            notified.await;
        }
    }
}

/// A send's place in the queue while it waits, given up if the send is dropped before its turn.
struct Waiting {
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
    ticket: Option<(Due, u64)>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).waiting.remove(&ticket);
            self.turns.notify_waiters();
        }
    }
}

/// A send's turn to submit, ending when it drops. A turn dropped before it records what its submission did leaves the
/// next nonce unknown, since the transaction may have gone out.
struct Turn {
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
    settled: bool,
}

impl Turn {
    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records what the submission at `nonce` did to the account's next nonce: the one after it once a transaction went
    /// out, the same after a refused estimate, which took none, or unknown after any other failure.
    fn settle(&mut self, nonce: u64, submitted: &anyhow::Result<alloy::primitives::B256>) {
        let next = match submitted {
            Ok(_) => nonce.checked_add(1),
            Err(e) if e.chain().any(|cause| cause.is::<Refusal>()) => Some(nonce),
            Err(_) => None,
        };
        let mut queue = self.queue();
        queue.nonce = if queue.recount { None } else { next };
        queue.recount = false;
        drop(queue);
        self.settled = true;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut queue = self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.settled {
            queue.nonce = None;
            queue.recount = false;
        }
        queue.submitting = false;
        drop(queue);
        self.turns.notify_waiters();
    }
}

impl<S: Submits> Sends for DeadlineSends<S> {
    fn sender(&self) -> Address {
        self.sends.sender()
    }

    async fn send(&self, to: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        let hash = {
            let mut turn = self.turn(due).await;
            let known = turn.queue().nonce;
            let nonce = match known {
                Some(nonce) => nonce,
                None => self.sends.pending_nonce().await?,
            };
            let submitted = self.sends.submit(to, data, Some(nonce)).await;
            turn.settle(nonce, &submitted);
            submitted?
        };
        let landed = self.sends.landed(hash).await;
        if let Err(e) = &landed
            && !e.chain().any(|cause| cause.is::<Refusal>())
        {
            // A transaction that did not land may have been dropped: the next send counts the account's nonce again,
            // so it takes the dropped one's place rather than queue behind a gap.
            self.queue().forget_nonce();
        }
        landed
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        self.sends.logs(filter).await
    }
}

#[cfg(test)]
mod tests;
