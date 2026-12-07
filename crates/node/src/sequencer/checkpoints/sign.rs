//! A checkpoint's signatures.

use crate::sequencer::Sequencer;

impl Sequencer {
    /// The signatures of the checkpoint at `seq` with state root `root`: for a checkpoint the vault takes, both
    /// halves its signer epoch checks, over the digest extending the gate's parent; with no vault to post to, the
    /// v1 digest's ECDSA signature alone.
    /// Error cases:
    /// - the enclave fails to sign the ML-DSA half
    pub(super) fn checkpoint_signatures(&self, seq: u64, root: &[u8; 32]) -> anyhow::Result<(String, Option<String>)> {
        Ok(match &self.gate {
            Some(gate) => self.key.sign_checkpoint_v2(self.chain_id, &self.vault.0, seq, root, gate.parent)?.fields(),
            None => (self.key.sign_checkpoint(self.chain_id, &self.vault.0, seq, root), None),
        })
    }
}
