//! The check a v2 answer or frame a client handed the watcher passes before the watcher keeps it: the halves it carries
//! verify as `FaultProof` verifies them, the ECDSA half under the vault's signer of its epoch over the digest its fields
//! give, and the ML-DSA half, when it carries one, by the vault's verifier under that epoch's key id. The pair is read
//! at the finalized block, which no reorganisation replaces, so a line is kept only under the pair its epoch keeps. A
//! client can therefore hand the watcher nothing it would commit to and then fail to prove.

use anyhow::Context;
use tracing::debug;

use crate::custody::Observed;
use crate::watch::chain::WatchChain;
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::Signed;
use crate::watch::prove::posted::recovers;
use crate::watch::submit::limits::Window;
use crate::watch::submit::{KEY_ID_READS, PQ_READS, SIGNER_READS, SPENT, UNREADABLE, Verdict};

/// Why a submission is rejected when the verifier rejected its ML-DSA signature.
const PQ_REJECTED: &str = "the ML-DSA signature does not verify under the epoch's key";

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
        // A half the verifier accepted for a submission is not asked about again when the poll reads the line.
        let now = std::time::Instant::now();
        if let Some(accepted) = self.signers.pq_verdict(&digest, &signed.pq_signature, now) {
            return Ok(accepted);
        }
        let pq = (digest, signed.pq_signature.as_ref());
        let accepted = self.signers.pq_accepts(chain, &finalized, vault, signed.epoch, pq).await?.is_some();
        self.signers.note_pq_verdict(&digest, &signed.pq_signature, accepted, now);
        Ok(accepted)
    }

    /// Checks `signed`, a v2 answer or frame submitted over HTTPS, as `verifies` checks a line of the client's file, and
    /// reads the chain as little as it can.
    ///
    /// The vault's signing key for the epoch is read once and stored, so a later submission for that epoch checks its
    /// ECDSA signature with no read. The vault's verifier checks an ML-DSA signature once, and the watcher remembers
    /// its verdict. Each read is charged to `reads` at the number of calls it makes. A submission that finds too few
    /// left is told to try later.
    pub(in crate::watch) async fn submitted(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        signed: &Signed,
        (reads, attested): (&mut Window, Option<&engine_wire::PqPublicKey>),
        now: std::time::Instant,
    ) -> Verdict {
        let vault = self.deployment.vault;
        let Some(digest) = signed.v2_digest(self.deployment.chain_id, vault) else {
            return Verdict::Invalid("it is not a v2 answer or frame");
        };
        if signed.epoch == 0 {
            return Verdict::Invalid("the signer epoch is zero");
        }
        // The epoch may have begun after the block the last poll read, so the client may try again.
        if signed.epoch > observed.epoch {
            return Verdict::Unavailable(
                "the vault has not begun that signer epoch at the block the watcher last read",
            );
        }
        let Some(at) = observed.finalized else { return Verdict::Unavailable("the chain has no finalized block yet") };
        let finalized = Observed { at, finalized: Some(at), ..*observed };
        let unbegun = "the signer epoch has not begun at the finalized block";
        // An epoch that read as zero at this finalized block reads as zero again, so it costs no call until a later block.
        if self.signers.unbegun_at(signed.epoch, at.number) {
            return Verdict::Unavailable(unbegun);
        }
        if !self.signers.signer_kept(signed.epoch) && !reads.take(now, SIGNER_READS) {
            return Verdict::Unavailable(SPENT);
        }
        let signer = match self.signers.of(chain, &finalized, vault, signed.epoch).await {
            Ok(signer) if !signer.is_zero() => signer,
            Ok(_) => {
                self.signers.note_unbegun(signed.epoch, at.number);
                return Verdict::Unavailable(unbegun);
            }
            Err(e) => {
                debug!(epoch = signed.epoch, seq = signed.seq, "the signer of an epoch could not be read: {e:#}");
                return Verdict::Unavailable(UNREADABLE);
            }
        };
        if !recovers(&digest, &signed.signature, signer) {
            return Verdict::Invalid("the ECDSA signature does not verify under the epoch's signing key");
        }
        let pq = signed.pq_signature.as_ref();
        if pq.is_empty() {
            return Verdict::Verified;
        }
        match self.signers.pq_verdict(&digest, pq, now) {
            Some(true) => return Verdict::Verified,
            Some(false) => return Verdict::Invalid(PQ_REJECTED),
            None => {}
        }
        // The operator's attested key, when the vault records it for this epoch, checks the signature here, with no call
        // of the vault's verifier. The check runs on the poll's thread, and each address's limits bound it. The epoch's key id costs one call, once.
        if let Some(key) = attested {
            if !self.signers.key_id_kept(signed.epoch) && !reads.take(now, KEY_ID_READS) {
                return Verdict::Unavailable(SPENT);
            }
            match self.signers.key_id_of(chain, &finalized, vault, signed.epoch).await {
                Ok(Some(id)) if id.0 == key.key_id() => {
                    let text = engine_wire::encode_pq_signature(pq);
                    let accepted = engine_wire::verify_pq(key, &digest, &text).is_ok();
                    self.signers.note_pq_verdict(&digest, pq, accepted, now);
                    return if accepted { Verdict::Verified } else { Verdict::Invalid(PQ_REJECTED) };
                }
                Ok(_) => {}
                Err(e) => {
                    debug!(epoch = signed.epoch, seq = signed.seq, "an epoch's key id could not be read: {e:#}");
                    return Verdict::Unavailable(UNREADABLE);
                }
            }
        }
        if !reads.take(now, PQ_READS) {
            return Verdict::Unavailable(SPENT);
        }
        match self.signers.pq_accepts(chain, &finalized, vault, signed.epoch, (digest, pq)).await {
            Ok(accepted) => {
                self.signers.note_pq_verdict(&digest, pq, accepted.is_some(), now);
                if accepted.is_some() { Verdict::Verified } else { Verdict::Invalid(PQ_REJECTED) }
            }
            Err(e) => {
                debug!(epoch = signed.epoch, seq = signed.seq, "an ML-DSA signature could not be checked: {e:#}");
                Verdict::Unavailable(UNREADABLE)
            }
        }
    }
}
