//! A signed checkpoint the vault refuses for good, superseded by the next one over its parent.

use tracing::info;

use engine_core::types::AccountId;

use crate::log::Checkpoint;
use crate::sequencer::Sequencer;

impl Sequencer {
    /// Takes `superseded`, a checkpoint this node signed that the vault refuses for good, its reservation already
    /// marked so: it and every checkpoint signed past it leave the registry, which releases the hold on the next
    /// paced checkpoint, and the work a recovery cache carries, and the gate's parent goes back to its parent, which
    /// the next checkpoint is signed over. A payout proved at one of them, whose root the vault never holds, is proved
    /// again at the next checkpoint. `signer`, the vault's signer and epoch when the worker read them, applies as custody
    /// evidence's does (`custody_status`), whatever else changes; a checkpoint the gate has already moved behind changes
    /// nothing else.
    /// Error cases:
    /// - the checkpoint work registry is poisoned, or the state root worker has stopped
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
        if !gate.parent.has_checkpoint || gate.parent.seq < superseded.seq {
            return Ok(());
        }
        if let Some(registry) = &gate.registry {
            registry
                .lock()
                .map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?
                .retain(|seq, _| *seq < superseded.seq);
        }
        info!(
            superseded_seq = superseded.seq,
            parent_seq = parent.seq,
            "checkpoint {} superseded: the next checkpoint is signed over checkpoint {}",
            superseded.seq,
            parent.seq
        );
        gate.parent = parent;
        self.snapshot_work.retain(|work| work.checkpoint.seq < superseded.seq);
        // Every proof the root worker owes lands first, so none at a dead checkpoint arrives after the reset.
        self.settle_payout_proofs(Some(u64::MAX))?;
        let gate = self.gate.as_mut().expect("the gate is checked above");
        for (key, payout) in &mut gate.payouts {
            if payout.proof.as_ref().is_some_and(|proof| proof.seq >= superseded.seq) {
                payout.proof = None;
                gate.unproved.insert(*key);
            }
        }
        Ok(())
    }
}
