//! The `pq-seal` thread: signs the log's ML-DSA seals off the sequencer's thread, in the order they were
//! asked for, and hands each back for the sequencer to append. A failure is reported and ends the thread,
//! as the log-sync thread's does.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use anyhow::bail;
use tokio::sync::Notify;

use crate::log::PqSeal;
use crate::tee::EnclaveKey;

/// The thread's signed seals, in the order they were asked for.
pub(crate) struct Shared {
    done: Mutex<VecDeque<anyhow::Result<PqSeal>>>,
    ready: Condvar,
    /// Wakes the sequencer's loop for a signed seal.
    pub(crate) woken: Notify,
    closed: AtomicBool,
}

/// The sequencer's end of the `pq-seal` thread.
pub(super) struct Signer {
    jobs: Sender<(Arc<EnclaveKey>, PqSeal)>,
    shared: Arc<Shared>,
}

impl Shared {
    /// Adds a result and wakes whoever waits.
    fn push(&self, result: anyhow::Result<PqSeal>) {
        self.done.lock().unwrap_or_else(PoisonError::into_inner).push_back(result);
        self.ready.notify_all();
        self.woken.notify_one();
    }
}

impl Signer {
    /// Starts the thread.
    /// Error cases:
    /// - the thread cannot start
    pub(super) fn start() -> anyhow::Result<Self> {
        let (jobs, queue) = channel();
        let shared = Arc::new(Shared {
            done: Mutex::default(),
            ready: Condvar::new(),
            woken: Notify::new(),
            closed: AtomicBool::new(false),
        });
        let worker = shared.clone();
        std::thread::Builder::new().name("pq-seal".into()).spawn(move || sign(&queue, &worker))?;
        Ok(Self { jobs, shared })
    }

    /// Asks for `seal`, its signature empty, to be signed with `key`.
    /// Error cases:
    /// - the thread has ended
    pub(super) fn send(&self, key: Arc<EnclaveKey>, seal: PqSeal) -> anyhow::Result<()> {
        self.jobs.send((key, seal)).map_err(|_| anyhow::anyhow!("the pq-seal thread has ended"))
    }

    /// The oldest signed seal, if one is ready.
    pub(super) fn try_take(&self) -> Option<anyhow::Result<PqSeal>> {
        self.shared.done.lock().unwrap_or_else(PoisonError::into_inner).pop_front()
    }

    /// The oldest signed seal, blocking this thread for it.
    /// Error cases:
    /// - signing failed, or the thread ended
    pub(super) fn wait(&self) -> anyhow::Result<PqSeal> {
        let mut done = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(result) = done.pop_front() {
                return result;
            }
            if self.shared.closed.load(Ordering::Acquire) {
                bail!("the pq-seal thread ended");
            }
            done = self.shared.ready.wait(done).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whether the thread has ended: a seal still asked for then never comes.
    pub(super) fn ended(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    /// What the sequencer's loop waits on for a signed seal.
    pub(super) fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }
}

/// Signs each seal in turn. A failure is reported and ends the thread: no later seal may name a previous one
/// that was never written.
fn sign(queue: &Receiver<(Arc<EnclaveKey>, PqSeal)>, shared: &Shared) {
    struct Close<'a>(&'a Shared);
    impl Drop for Close<'_> {
        fn drop(&mut self) {
            // Under the queue's lock, so a `wait` that found the thread open is asleep before the wake-up comes.
            let done = self.0.done.lock().unwrap_or_else(PoisonError::into_inner);
            self.0.closed.store(true, Ordering::Release);
            self.0.ready.notify_all();
            drop(done);
            self.0.woken.notify_one();
        }
    }
    let _close = Close(shared);
    while let Ok((key, mut seal)) = queue.recv() {
        match key.sign_pq(seal.digest()) {
            Ok(signature) => {
                seal.signature = signature;
                shared.push(Ok(seal));
            }
            Err(error) => {
                shared.push(Err(error));
                return;
            }
        }
    }
}
