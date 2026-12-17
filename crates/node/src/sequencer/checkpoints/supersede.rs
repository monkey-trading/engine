//! A signed checkpoint the vault refuses for good, superseded by the next one over its parent.

use tracing::info;

use crate::log::Checkpoint;
use crate::sequencer::Sequencer;

impl Sequencer {
    /// Takes `superseded`, a checkpoint this node signed that the vault refuses for good, its reservation already
    /// marked so: it and every checkpoint signed past it leave the registry, which releases the hold on the next
    /// paced checkpoint, and the gate's parent goes back to its parent, which the next checkpoint is signed over.
    /// A checkpoint the gate has already moved behind changes nothing.
    /// Error cases:
    /// - the checkpoint work registry is poisoned
    pub(in crate::sequencer) fn checkpoint_superseded(&mut self, superseded: &Checkpoint) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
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
        Ok(())
    }
}
