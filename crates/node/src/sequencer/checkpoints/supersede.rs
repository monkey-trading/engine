//! A signed checkpoint the vault refuses for good, superseded by the next one over its parent, and a final checkpoint,
//! after which no checkpoint off its chain can be posted.

use tracing::info;

use engine_core::types::AccountId;

use crate::checkpoints::{Dead, Work};
use crate::log::Checkpoint;
use crate::sequencer::Sequencer;
use crate::sequencer::checkpoints::chains::Chains;

impl Sequencer {
    /// Takes `superseded`, a checkpoint this node signed that the vault refuses for good, its reservation already
    /// marked so: it and every checkpoint signed over it are dropped (`drop_dead`). The main chain then moves onto the
    /// fallback chain when `superseded` was the first main checkpoint after `Chains::secure` and the fallback chain has
    /// a link, and otherwise back to `superseded`'s parent, which the next checkpoint is signed over; a superseded
    /// fallback link only shortens the fallback chain. `signer`, the vault's signer and epoch when the worker read
    /// them, applies as custody evidence's does (`custody_status`), whatever else changes; a main checkpoint the gate
    /// has already moved behind changes nothing else.
    /// Error cases:
    /// - the checkpoint work registry is poisoned, the state root worker has stopped, or the log cannot be written
    pub(in crate::sequencer) fn checkpoint_superseded(
        &mut self,
        superseded: &Checkpoint,
        signer: Option<(AccountId, u64)>,
    ) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
        if let Some((signer, epoch)) = signer {
            gate.retired = signer == AccountId([0; 20]);
            if signer == AccountId(self.key.address()) {
                self.signer_epoch = self.signer_epoch.max(epoch);
            }
        }
        let Some(parent) = superseded.parent else { return Ok(()) };
        let key = |link: &crate::log::CheckpointParent| (link.seq, link.root.to_string());
        let on_fallback =
            gate.chains.fallback.iter().any(|link| key(link) == (superseded.seq, superseded.root.clone()));
        if !on_fallback && (!gate.parent.has_checkpoint || gate.parent.seq < superseded.seq) {
            return Ok(());
        }
        let mut dead = Dead::default();
        dead.kill(superseded);
        if on_fallback {
            gate.chains.fallback.retain(|link| link.seq < superseded.seq);
        } else if parent == gate.chains.secure && !gate.chains.fallback.is_empty() {
            gate.parent = gate.chains.take_fallback();
        } else {
            gate.parent = parent;
            if parent.seq < gate.chains.secure.seq {
                gate.chains = Chains::new(parent);
            }
            gate.chains.marker_due = gate.max_interval.is_some();
        }
        info!(
            superseded_seq = superseded.seq,
            parent_seq = gate.parent.seq,
            "checkpoint {} superseded: the next checkpoint is signed over checkpoint {}",
            superseded.seq,
            gate.parent.seq
        );
        self.drop_dead(&mut dead)?;
        self.checkpoint_marker()
    }

    /// Takes `posted` as final: the checkpoints no chain from it reaches are dropped (`drop_dead`). A final fallback
    /// link moves the main chain onto the fallback chain; a final main checkpoint past `Chains::secure` drops the
    /// fallback chain and moves `secure` to it, and on along the main checkpoints that each cover exactly the cap.
    /// Error cases:
    /// - the checkpoint work registry is poisoned, or the state root worker has stopped
    pub(in crate::sequencer) fn chains_final(&mut self, posted: u64) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
        let Some(last) = self.snapshot_work.iter().find(|work| work.checkpoint.seq == posted) else { return Ok(()) };
        let last = super::chains::as_parent(&last.checkpoint)?;
        if gate.chains.fallback.contains(&last) {
            gate.parent = gate.chains.take_fallback();
        } else if last.seq > gate.chains.secure.seq {
            let max = gate.max_interval.unwrap_or(0);
            let mut secure = Chains::new(last);
            for work in self.snapshot_work.iter().filter(|work| work.checkpoint.seq > posted) {
                if work.checkpoint.parent == Some(secure.secure) {
                    secure.extend_main(secure.secure, super::chains::as_parent(&work.checkpoint)?, max);
                }
            }
            secure.marker_due = gate.chains.marker_due;
            gate.chains = secure;
        } else {
            return Ok(());
        }
        let mut dead = Dead::default();
        let last = self.snapshot_work.iter().find(|work| work.checkpoint.seq == posted).cloned();
        let works: Vec<Work> = self.snapshot_work.iter().chain(&gate.unqueued).cloned().collect();
        dead.off_chain(&last.expect("found above").checkpoint, &works);
        self.drop_dead(&mut dead)
    }

    /// Drops what `dead` holds, and what is signed over it, from the registry, the gate's waiting work and the work a
    /// recovery cache carries. A payout proved at one of them, whose root the vault never holds, is proved again at
    /// the next checkpoint.
    /// Error cases:
    /// - the checkpoint work registry is poisoned, or the state root worker has stopped
    fn drop_dead(&mut self, dead: &mut Dead) -> anyhow::Result<()> {
        let gate = self.gate.as_mut().expect("only a gated sequencer drops checkpoints");
        self.snapshot_work.retain(|work| !dead.takes(work));
        gate.unqueued.retain(|work| !dead.takes(work));
        if let Some(registry) = &gate.registry {
            let mut registry = registry.lock().map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?;
            registry.retain(|_, work| !dead.takes(work));
        }
        // Every proof the root worker owes lands first, so none at a dead checkpoint arrives after the reset.
        self.settle_payout_proofs(Some(u64::MAX))?;
        let gate = self.gate.as_mut().expect("only a gated sequencer drops checkpoints");
        for (key, payout) in &mut gate.payouts {
            let proved_dead = payout.proof.as_ref().is_some_and(|proof| {
                dead.holds_parent(crate::log::CheckpointParent {
                    has_checkpoint: true,
                    seq: proof.seq,
                    root: proof.root,
                })
            });
            if proved_dead {
                payout.proof = None;
                gate.unproved.insert(*key);
            }
        }
        Ok(())
    }

    /// Writes the main chain's next checkpoint at once after a move onto another parent, when commands followed that
    /// parent: it covers fewer commands than the cap, so a replay tells the move from a fallback link.
    /// Error cases:
    /// - as `checkpoint`
    pub(in crate::sequencer) fn checkpoint_marker(&mut self) -> anyhow::Result<()> {
        let since = self.gate.as_ref().filter(|gate| gate.chains.marker_due).map(|gate| gate.parent.seq);
        match (since, self.engine.last_seq()) {
            (Some(parent), Some(seq)) if seq > parent => self.checkpoint(),
            _ => Ok(()),
        }
    }
}
