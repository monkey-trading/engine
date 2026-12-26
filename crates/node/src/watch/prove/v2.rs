//! The check a v2 answer or frame a client handed the watcher passes before the watcher keeps it: the halves it carries
//! verify as `FaultProof` verifies them, the ECDSA half under the vault's signer of its epoch over the digest its fields
//! give, and the ML-DSA half, when it carries one, by the vault's verifier under that epoch's key id. The pair is read
//! at the finalized block, which no reorganisation replaces, so a line is kept only under the pair its epoch keeps. A
//! client can therefore hand the watcher nothing it would commit to and then fail to prove.

use anyhow::Context;

use crate::custody::Observed;
use crate::watch::chain::WatchChain;
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::Signed;
use crate::watch::prove::posted::recovers;

impl Prover {
    /// Whether `signed`, a v2 answer or frame, carries its epoch's signer's ECDSA half over its digest and, when it has
    /// one, an ML-DSA half the vault's verifier accepts under the epoch's key id, both read at the finalized block of
    /// `observed`. A line naming epoch 0, which the vault never begins, or an epoch past the vault's at `observed` does
    /// not verify.
    /// Error cases:
    /// - there is no finalized block, or the vault has begun the epoch at `observed` but not at the finalized block, so
    ///   the check waits
    /// - a read of the vault or its verifier has no quorum
    pub(in crate::watch) async fn verifies(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        signed: &Signed,
    ) -> anyhow::Result<bool> {
        let vault = self.deployment.vault;
        let Some(digest) = signed.v2_digest(self.deployment.chain_id, vault) else { return Ok(false) };
        if signed.epoch == 0 || signed.epoch > observed.epoch {
            return Ok(false);
        }
        let at = observed.finalized.context("no finalized block to check a client's line at")?;
        let finalized = Observed { at, finalized: Some(at), ..*observed };
        let signer = self.signers.of(chain, &finalized, vault, signed.epoch).await?;
        anyhow::ensure!(!signer.is_zero(), "signer epoch {} has not begun at the finalized block", signed.epoch);
        if !recovers(&digest, &signed.signature, signer) {
            return Ok(false);
        }
        if signed.pq_signature.is_empty() {
            return Ok(true);
        }
        let pq = (digest, signed.pq_signature.as_ref());
        Ok(self.signers.pq_accepts(chain, &finalized, vault, signed.epoch, pq).await?.is_some())
    }
}
