//! The relayer's sends for every game the defender plays at once.
//!
//! One send submits at a time. The send due earliest goes first. Among sends due together, the first to ask goes first.
//! A first move due soon therefore never queues behind openings due later. After its turn, a send waits for its
//! transaction to land while the next send submits. A burst of challenges therefore lands in about the time one
//! transaction takes, not in that time for each.
//!
//! Each send reads the endpoint's `pending` count in its turn. Its nonce is the first one from the larger of that count
//! and the queue's `floor` that no transaction of this process still waits on (`flying`). Two sends therefore never
//! share a nonce, even while the count has not yet seen the transactions in flight. The floor is one more than the
//! highest nonce whose transaction landed, whether it succeeded or reverted. It keeps a landed nonce from being given
//! again when an endpoint's count lags behind what has landed. A transaction the chain drops leaves its nonce free, and
//! the count then gives that nonce to the next send. A wait that is dropped, or that ends without a landing, leaves the
//! floor as it was. After a wait that lasted the whole time a send waits, the floor falls to a fresh count if that is
//! lower. A landing the chain has since undone, as a reorganisation does, then leaves no gap that the floor holds open.
//! A refused estimate takes no nonce.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use alloy::primitives::Address;
use alloy::rpc::types::{Filter, Log};
use anyhow::Context;
use tokio::sync::Notify;
use tokio::time::Instant;
use tracing::debug;

use crate::dispute::chain::{Due, RECEIPT_WAIT, Refusal, Sends, Submits};

/// One account's sends for the games it plays side by side, submitted in deadline order and waited for together. The
/// queue is shared state behind a lock, not a task of its own. Each send holds its turn across its own awaits, and
/// gives the turn up when its future is dropped, which a guard on the send's own stack does at once.
pub(crate) struct DeadlineSends<S> {
    pub(super) sends: S,
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
}

/// What the sends share: who waits for a turn, whether one submits, and the nonces in flight.
#[derive(Default)]
struct Queue {
    /// The sends waiting for a turn, by deadline, then by the order they asked in.
    waiting: BTreeSet<(Due, u64)>,
    /// How many sends have asked for a turn, which orders sends due together.
    asked: u64,
    /// Whether a send holds the turn.
    submitting: bool,
    /// The nonces of this process's transactions that still wait to land.
    flying: BTreeSet<u64>,
    /// One more than the highest nonce of this process's transactions that landed, whether they succeeded or reverted.
    floor: u64,
}

impl Queue {
    /// Returns the first nonce from `from`, or from the floor when that is higher, that no transaction of this process
    /// waits on.
    fn free_from(&self, from: u64) -> u64 {
        (from.max(self.floor)..)
            .find(|nonce| !self.flying.contains(nonce))
            .expect("fewer transactions in flight than nonces")
    }
}

/// Locks the queue. A send that panicked while holding the lock left the queue whole, since every change under it is a
/// single insert or removal. A poisoned lock is therefore taken as it is.
fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<S> DeadlineSends<S> {
    /// Sends through `sends`, in deadline order.
    pub(crate) fn new(sends: S) -> Self {
        Self { sends, queue: Arc::default(), turns: Arc::new(Notify::new()) }
    }

    /// Waits for the turn of a send due at `due`. The turn comes once no send holds it and this send is first in the
    /// queue, which orders sends by deadline, then by the order they asked in. It ends when the returned guard drops. A
    /// send dropped while it waits gives up its place.
    async fn turn(&self, due: Due) -> Turn {
        let ticket = {
            let mut queue = lock(&self.queue);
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
                let mut queue = lock(&self.queue);
                if !queue.submitting && queue.waiting.first() == Some(&ticket) {
                    queue.waiting.remove(&ticket);
                    queue.submitting = true;
                    waiting.ticket = None;
                    return Turn { queue: self.queue.clone(), turns: self.turns.clone() };
                }
            }
            notified.await;
        }
    }
}

/// A send's place in the queue while it waits. A send dropped before its turn gives the place up.
struct Waiting {
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
    ticket: Option<(Due, u64)>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            lock(&self.queue).waiting.remove(&ticket);
            self.turns.notify_waiters();
        }
    }
}

/// A send's turn to submit, which ends when it drops.
struct Turn {
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
}

impl Turn {
    /// Returns the first nonce from `counted` that no transaction in flight holds and that has not landed. `counted` is
    /// the endpoint's count.
    fn nonce(&self, counted: u64) -> u64 {
        lock(&self.queue).free_from(counted)
    }

    /// Records the transaction this turn sent at `nonce` as in flight, before the next send takes a nonce.
    fn fly(&self, nonce: u64) -> Flying {
        lock(&self.queue).flying.insert(nonce);
        Flying { queue: self.queue.clone(), nonce }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        lock(&self.queue).submitting = false;
        self.turns.notify_waiters();
    }
}

/// A transaction this process waits on, at `nonce`. It is no longer in flight once the guard drops: when the wait ends,
/// or when the send is dropped while it waits.
struct Flying {
    queue: Arc<Mutex<Queue>>,
    nonce: u64,
}

impl Flying {
    /// Ends the wait. When the transaction landed, the floor moves past its nonce before the guard frees it, so no send
    /// sees the nonce free and uncounted.
    fn end(self, landed: bool) {
        if landed {
            let mut queue = lock(&self.queue);
            queue.floor = queue.floor.max(self.nonce + 1);
        }
    }

    /// Lowers the floor to `counted`, a count read after a long wait, when that is lower. The count has then caught up
    /// with every transaction that is still on the chain, so a floor above it holds a gap open.
    fn lower_floor(&self, counted: u64) {
        let mut queue = lock(&self.queue);
        queue.floor = queue.floor.min(counted);
    }
}

impl Drop for Flying {
    fn drop(&mut self) {
        lock(&self.queue).flying.remove(&self.nonce);
    }
}

impl<S: Submits> Sends for DeadlineSends<S> {
    fn sender(&self) -> Address {
        self.sends.sender()
    }

    async fn send(&self, to: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        let (hash, flying) = {
            let turn = self.turn(due).await;
            let counted = self.sends.pending_nonce().await?;
            let nonce = turn.nonce(counted);
            let hash = self
                .sends
                .submit(to, data, Some(nonce))
                .await
                .with_context(|| format!("submitting at nonce {nonce}"))?;
            debug!(nonce, counted, due, %hash, "submitted a replay dispute transaction");
            (hash, turn.fly(nonce))
        };
        let waited = Instant::now();
        let landed = self.sends.landed(hash).await.with_context(|| format!("waiting at nonce {}", flying.nonce));
        // A revert is a landing. A wait that ended another way did not land, and its nonce is free again.
        let did_land = match &landed {
            Ok(_) => true,
            Err(e) => e.chain().any(|cause| cause.is::<Refusal>()),
        };
        if !did_land {
            debug!(nonce = flying.nonce, %hash, "a replay dispute transaction did not land: its nonce is free again");
            if waited.elapsed() >= RECEIPT_WAIT
                && let Ok(counted) = self.sends.pending_nonce().await
            {
                flying.lower_floor(counted);
            }
        }
        flying.end(did_land);
        landed
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        self.sends.logs(filter).await
    }
}

#[cfg(test)]
mod tests;
