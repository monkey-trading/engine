//! The relayer's sends for every game the defender plays at once.
//!
//! One send submits at a time. The send due earliest goes first. Among sends due together, the first to ask goes first.
//! A first move due soon therefore never queues behind openings due later. After its turn, a send waits for its
//! transaction to land while the next send submits. A burst of challenges therefore lands in about the time one
//! transaction takes, not in that time for each.
//!
//! Nonces are given here, in turn, so two sends never share one. Each nonce is the first one that no transaction of
//! this process still waits on (`flying`), from the next nonce this process knows. When it knows none, it reads the
//! endpoint's `pending` count. It knows none at the first send. It also knows none after a submission fails, after a
//! transaction does not land in time, and after a turn is dropped while it submits. A transaction the chain dropped
//! then leaves no gap, since the count names its nonce and the next send takes it. After a send fills such a gap, the
//! next send reads the count again, past the transactions behind the gap. A refused estimate takes no nonce.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use alloy::primitives::{Address, B256};
use alloy::rpc::types::{Filter, Log};
use anyhow::Context;
use tokio::sync::Notify;
use tracing::debug;

use crate::dispute::chain::{Due, Refusal, Sends, Submits};

/// One account's sends for the games it plays side by side, submitted in deadline order and waited for together. The
/// queue is shared state behind a lock, not a task of its own. Each send holds its turn across its own awaits, and
/// gives the turn up when its future is dropped, which a guard on the send's own stack does at once.
pub(crate) struct DeadlineSends<S> {
    pub(super) sends: S,
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
}

/// What the sends share: who waits for a turn, whether one submits, and what this process knows of the nonces.
#[derive(Default)]
struct Queue {
    /// The sends waiting for a turn, by deadline, then by the order they asked in.
    waiting: BTreeSet<(Due, u64)>,
    asked: u64,
    submitting: bool,
    /// The next nonce, while this process knows it.
    nonce: Option<u64>,
    /// Set when the nonce was forgotten while a send submitted, so that send's outcome does not make it known again.
    recount: bool,
    /// The nonces of this process's transactions that still wait to land.
    flying: BTreeSet<u64>,
    /// The highest nonce this process has sent a transaction at.
    highest: Option<u64>,
}

impl Queue {
    /// Forgets the next nonce, so the next send reads the count again, also past a submission in flight.
    fn forget_nonce(&mut self) {
        self.nonce = None;
        self.recount = self.submitting;
    }

    /// The first nonce from `from` that no transaction of this process waits on.
    fn free_from(&self, from: u64) -> u64 {
        (from..).find(|nonce| !self.flying.contains(nonce)).unwrap_or(from)
    }
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<S> DeadlineSends<S> {
    /// Sends through `sends`, in deadline order.
    pub(crate) fn new(sends: S) -> Self {
        Self { sends, queue: Arc::default(), turns: Arc::new(Notify::new()) }
    }

    /// Waits for the turn of a send due at `due`. The turn comes when no send submits and no waiting send is due
    /// earlier, or due together and asked earlier. It ends when the returned guard drops. A send dropped while it waits
    /// gives up its place.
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
                    return Turn { queue: self.queue.clone(), turns: self.turns.clone(), settled: false };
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

/// A send's turn to submit, which ends when it drops. A turn dropped before it records its outcome forgets the next
/// nonce, since its transaction may have gone out.
struct Turn {
    queue: Arc<Mutex<Queue>>,
    turns: Arc<Notify>,
    settled: bool,
}

impl Turn {
    /// The nonce for this turn's transaction while the next nonce is known: the first from it that none in flight
    /// holds.
    fn known_nonce(&self) -> Option<u64> {
        let queue = lock(&self.queue);
        queue.nonce.map(|from| queue.free_from(from))
    }

    /// The nonce for this turn's transaction from `counted`, the endpoint's count: the first from it that none in flight
    /// holds.
    fn counted_nonce(&self, counted: u64) -> u64 {
        lock(&self.queue).free_from(counted)
    }

    /// Records what the submission at `nonce` did, `counted` when the nonce came from the endpoint's count. A
    /// transaction that went out is in flight. The next nonce is then the first one after it that none in flight holds.
    /// A counted nonce below one sent before filled a gap, and transactions this process no longer waits on may hold the
    /// nonces after it, so the next nonce is counted again. A refused estimate took no nonce. Any other failure forgets
    /// the next nonce.
    fn settle(&mut self, (nonce, counted): (u64, bool), submitted: &anyhow::Result<B256>) {
        let mut queue = lock(&self.queue);
        let next = match submitted {
            Ok(_) => {
                queue.flying.insert(nonce);
                let filled = counted && queue.highest.is_some_and(|highest| nonce < highest);
                queue.highest = queue.highest.max(Some(nonce));
                if filled { None } else { nonce.checked_add(1).map(|after| queue.free_from(after)) }
            }
            Err(e) if e.chain().any(|cause| cause.is::<Refusal>()) => Some(nonce),
            Err(_) => None,
        };
        queue.nonce = if queue.recount { None } else { next };
        queue.recount = false;
        self.settled = true;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut queue = lock(&self.queue);
        if !self.settled {
            queue.nonce = None;
            queue.recount = false;
        }
        queue.submitting = false;
        drop(queue);
        self.turns.notify_waiters();
    }
}

/// A transaction this process waits on, at `nonce`. It is no longer in flight once the wait ends, or once the send is
/// dropped while it waits.
struct Flying {
    queue: Arc<Mutex<Queue>>,
    nonce: u64,
    waiting: bool,
}

impl Flying {
    /// Ends the wait. With `forget`, the transaction did not land, so the next nonce is forgotten too, after its own
    /// nonce is free, so the next send can take it.
    fn land(mut self, forget: bool) {
        let mut queue = lock(&self.queue);
        queue.flying.remove(&self.nonce);
        if forget {
            queue.forget_nonce();
        }
        self.waiting = false;
    }
}

impl Drop for Flying {
    fn drop(&mut self) {
        if self.waiting {
            lock(&self.queue).flying.remove(&self.nonce);
        }
    }
}

impl<S: Submits> Sends for DeadlineSends<S> {
    fn sender(&self) -> Address {
        self.sends.sender()
    }

    async fn send(&self, to: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        let (hash, flying) = {
            let mut turn = self.turn(due).await;
            let (nonce, counted) = match turn.known_nonce() {
                Some(nonce) => (nonce, false),
                None => (turn.counted_nonce(self.sends.pending_nonce().await?), true),
            };
            let submitted = self.sends.submit(to, data, Some(nonce)).await;
            turn.settle((nonce, counted), &submitted);
            let hash = submitted.with_context(|| format!("submitting at nonce {nonce}"))?;
            debug!(nonce, counted, due, %hash, "submitted a replay dispute transaction");
            (hash, Flying { queue: self.queue.clone(), nonce, waiting: true })
        };
        let landed = self.sends.landed(hash).await;
        // A transaction that did not land may have been dropped. The next send then reads the count again, so it takes
        // the dropped one's nonce rather than queue behind a gap.
        let dropped = matches!(&landed, Err(e) if !e.chain().any(|cause| cause.is::<Refusal>()));
        if dropped {
            debug!(nonce = flying.nonce, %hash, "a replay dispute transaction did not land: the nonce is counted again");
        }
        flying.land(dropped);
        landed
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        self.sends.logs(filter).await
    }
}

#[cfg(test)]
mod tests;
