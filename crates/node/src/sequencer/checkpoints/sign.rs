//! A checkpoint's signatures, and what a v3 checkpoint commits to beyond v2's fields.

use anyhow::Context;
use engine_core::eip712::B256;

use crate::log::{Assignment, CheckpointDomain, CheckpointParent, CheckpointV3};
use crate::sequencer::Sequencer;

/// The points of a checkpoint cannot be computed: the walk holds no prefix at its parent, or retains no point that old.
#[derive(Debug)]
pub(in crate::sequencer) struct PointsUnavailable(pub String);

impl std::fmt::Display for PointsUnavailable {
    /// The reason.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PointsUnavailable {}

/// A signed checkpoint's signatures and, for one the vault takes, its v3 fields.
pub(super) struct Signed {
    pub signature: String,
    pub pq_signature: Option<String>,
    pub v3: Option<CheckpointV3>,
}

impl Sequencer {
    /// The signatures of the checkpoint at `seq` with state root `root`: for a checkpoint the vault takes, signed
    /// over `parent`, both halves of a v3 checkpoint over the digest extending it, with its v3 fields; with no vault
    /// to post to, no parent, the v1 digest's ECDSA signature alone.
    /// Error cases:
    /// - the points since `parent` cannot be computed (`PointsUnavailable`, from `log::Points::of`)
    /// - the enclave fails to sign the ML-DSA half
    pub(super) fn checkpoint_signatures(
        &self,
        seq: u64,
        root: &[u8; 32],
        parent: Option<CheckpointParent>,
    ) -> anyhow::Result<Signed> {
        let Some(parent) = parent else {
            let signature = self.key.sign_checkpoint(self.chain_id, &self.vault.0, seq, root);
            return Ok(Signed { signature, pq_signature: None, v3: None });
        };
        let v3 = self.checkpoint_v3(seq, parent)?;
        let domain = CheckpointDomain { chain_id: self.chain_id, vault: self.vault };
        let (signature, pq_signature) = self.key.sign_checkpoint_v3(domain, seq, root, parent, &v3)?.fields();
        Ok(Signed { signature, pq_signature, v3: Some(v3) })
    }

    /// What a v3 checkpoint at `seq`, the last command applied, over `parent` commits to: the prefix after it, its
    /// stamp, the engine's inputs digest (`Engine::inputs_digest`), the epoch its command's seal signs (or, under an
    /// older seal, the epoch this node holds), the assignment the engine names under the release and generation the keys
    /// are sealed in, or with no turn the release and generation alone, the seal link after it, and the points root of
    /// the interval.
    /// Error cases:
    /// - the engine's time is before the Unix epoch, or the points since `parent` are not held
    pub(in crate::sequencer) fn checkpoint_v3(
        &self,
        seq: u64,
        parent: CheckpointParent,
    ) -> anyhow::Result<CheckpointV3> {
        let prefix = B256::from(self.command_prefix);
        let keys = self.turn_release.zip(self.turn_sealing.as_ref().map(|sealing| sealing.generation()));
        let sealed = self.sealed_keys.as_ref().map(|store| (B256::from(store.release().id()), store.generation()));
        Ok(CheckpointV3 {
            prefix,
            stamp: u64::try_from(self.engine.now()).context("the checkpoint's stamp is before the Unix epoch")?,
            inputs: self.engine.inputs_digest(),
            epoch: self.tip_seal_epoch.unwrap_or(self.signer_epoch),
            assignment: Assignment::of(&self.engine, keys, sealed),
            seal_link: self.command_link,
            points: self
                .points
                .root(parent, seq, prefix, |at| self.prefixes.prefix_at(at))
                .map_err(|e| anyhow::Error::new(PointsUnavailable(format!("the points of checkpoint {seq}: {e:#}"))))?,
        })
    }
}
