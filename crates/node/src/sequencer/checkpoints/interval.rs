//! A checkpoint at least every `Gate::max_interval` commands, the most the vault's checkpoint store takes after a
//! checkpoint's parent, written whether or not the poster keeps up.
//!
//! The checkpoint that closes an interval, exactly `max_interval` commands after the gate's parent, is neither held
//! back behind one on its way to finality nor deferred for a full posting queue: what the worker's queue has no room
//! for waits in the gate and goes to the worker as room frees, before any later checkpoint. After a posting delay the
//! worker so posts the written checkpoints as a chain, oldest first, each link a full interval that the store takes
//! however old its stamp, and the paced checkpoint signed once they are final meets the stamp bound. A paced
//! checkpoint that goes stale first is covered by the fallback chain (`chains`). A store deployed before the cap has
//! none (`Gate::max_interval` is `None`), and no interval closes.
//!
//! An interval whose closing checkpoint is never written leaves every later checkpoint over the same parent past the
//! cap, which the store refuses: one a crash takes between the command that closes it and its checkpoint entry, one a
//! restart's wait for its first reconciliation or unvalidated collateral withholds, and any other cause that withholds
//! it (the custody prefix, its points, a hold for the input counters (`inputs`), a frozen log). The gate then rebuilds
//! the missing links from the log and logs them (`rebuild`). A link is held to the same checks at its own state. A
//! boundary that a custody prefix awaiting a scan withheld therefore cannot be rebuilt, and every rebuild fails there
//! until a release. The input hold for a contract other than the vault is judged on what the link leaves out instead:
//! the first event of each counted contract that a mirrored command after the link names, or else the live staking
//! frontier's time. A boundary held only while the watcher lagged is rebuilt once it has caught up. While the vault's
//! signer is retired nothing is signed, and the first checkpoint after the retirement covers all of it, which the store
//! refuses past the cap: #2057 closes that. A promotion's new signer epoch leaves the outgoing key's unposted links
//! refused, so a backlog past the cap before it leaves the promoted key's first checkpoint past the cap too, which the
//! rebuild under the new key closes.

use tokio::sync::mpsc::error::TrySendError;

use crate::checkpoints::Work;
use crate::sequencer::Sequencer;
use crate::sequencer::checkpoints::Gate;

impl Gate {
    /// Whether a checkpoint at `seq` closes an interval: it covers exactly `max_interval` commands after the parent.
    pub(super) fn closes_interval(&self, seq: u64) -> bool {
        self.max_interval.is_some_and(|max| self.parent.interval_to(seq) == Some(max))
    }

    /// Hands `work` to the worker behind what waits in the gate, or keeps it waiting there while the worker's queue
    /// is full.
    pub(super) fn send_in_order(&mut self, work: Work) {
        self.send_unqueued();
        if !self.unqueued.is_empty() {
            self.unqueued.push_back(work);
        } else if let Err(TrySendError::Full(work) | TrySendError::Closed(work)) = self.sink.try_send(work) {
            self.unqueued.push_back(work);
        }
    }

    /// Hands what waits in the gate to the worker, oldest first, while its queue has room.
    pub(super) fn send_unqueued(&mut self) {
        while let Some(work) = self.unqueued.pop_front() {
            if let Err(TrySendError::Full(work) | TrySendError::Closed(work)) = self.sink.try_send(work) {
                self.unqueued.push_front(work);
                return;
            }
        }
    }
}

impl Sequencer {
    /// Whether a checkpoint of the last command applied would close an interval, on the main chain or the fallback
    /// chain (`chains`).
    pub(in crate::sequencer) fn tip_closes_interval(&self) -> bool {
        let closes = |(gate, seq): (&Gate, u64)| gate.closes_interval(seq) || gate.fallback_due(seq);
        self.gate.as_ref().zip(self.engine.last_seq()).is_some_and(closes)
    }

    /// Whether the main chain moved onto another parent and its next checkpoint is due at once (`chains`).
    pub(in crate::sequencer) fn marker_due(&self) -> bool {
        self.gate.as_ref().is_some_and(|gate| gate.chains.marker_due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoints::DepositCoverage;
    use crate::log::Checkpoint;
    use engine_core::Fixed;
    use engine_core::staking::UsdcUnits;

    /// Work goes to the worker behind what waits in the gate, even once the worker's queue has room for it.
    #[test]
    fn work_reaches_the_worker_behind_what_waits_in_the_gate() {
        let (sink, mut worker) = tokio::sync::mpsc::channel(1);
        let mut gate = Gate::new(sink, Default::default());
        gate.unqueued.push_back(work(1));
        gate.send_in_order(work(2));
        assert_eq!(worker.try_recv().unwrap().checkpoint.seq, 1);
        gate.send_in_order(work(3));
        assert_eq!(worker.try_recv().unwrap().checkpoint.seq, 2);
        assert_eq!(gate.unqueued.iter().map(|work| work.checkpoint.seq).collect::<Vec<_>>(), [3]);
    }

    fn work(seq: u64) -> Work {
        Work {
            checkpoint: Checkpoint {
                parent: None,
                seq,
                root: String::new(),
                signature: String::new(),
                pq_signature: None,
                signer: String::new(),
                domain: None,
                deferred_withdrawals: true,
                v3: None,
            },
            liabilities: Fixed::ZERO,
            deposits: 0,
            distributed: UsdcUnits(0),
            authorized: Fixed::ZERO,
            coverage: DepositCoverage::Canonical,
        }
    }
}
