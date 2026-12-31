//! The signed forms of what the chain holds, as the posting transactions' inputs carried them: a checkpoint the vault's
//! checkpoint store accepted (`postCheckpoint`), and a head `LogHeads` took (`post` or `postV2`). The events name
//! neither every field nor the ML-DSA half, which only a direct call's input holds. Any provider's answer is taken once
//! both its halves verify as `FaultProof` verifies them: its ECDSA half recovers the vault's signer of the artefact's
//! epoch over the digest its fields give, and the vault's ML-DSA verifier, called through the quorum, accepts its
//! ML-DSA half under that epoch's key id. A provider can therefore pass off no other artefact, nor another half.

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::rpc::types::Filter;
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::Context;

use crate::checkpoints::store::postCheckpointCall;
use crate::custody::Observed;
use crate::log::CheckpointDomain;
use crate::log_heads::v2::postV2Call;
use crate::log_heads::{HeadV2, SignedHead, hybrid_head_digest};
use crate::watch::chain::WatchChain;
use crate::watch::prove::artefact::{Signed, Source, postCall};

// The events whose transactions carry the signed forms, the vault's signer history and its ML-DSA verifier, as
// `contracts/src/` declares them.
sol! {
    function signerAtEpoch(uint64 epoch) external view returns (address);
    function signerPqAtEpoch(uint64 epoch) external view returns (bytes32);
    function pqVerifier() external view returns (address);
    function verify(bytes32 keyId, bytes32 digest, bytes signature) external view returns (bytes4);
    event CheckpointPosted(uint64 indexed seq, bytes32 root, bytes signature);
    event HeadPosted(uint64 indexed epoch, uint64 indexed seq, bytes32 link, bytes32 pqHash, bytes pqSignature);
    event HeadPostedV2(
        uint64 indexed epoch, uint64 indexed seq, bytes32 link, uint64 turn, uint16 position, uint8 hold,
        uint64 signedAt, bytes32 pqHash, bytes pqSignature
    );
}

/// A head `LogHeads` took, signed: as an artefact, as a v2 head the watcher keeps with the stream's, and the pair it
/// verified under.
pub(crate) struct PostedHead {
    pub signed: Signed,
    pub v2: Option<SignedHead>,
    pub pair: Pair,
}

/// A signer epoch's pair: the vault's signer and its ML-DSA key id.
pub(crate) type Pair = (Address, B256);

/// The deployment the forms are signed for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deployment {
    pub chain_id: u64,
    pub vault: Address,
    pub store: Address,
    pub log_heads: Address,
}

/// Where a posting's transaction is looked for: the block whose hash a read of its event named, or a range of blocks.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Place {
    Block(B256),
    Blocks(u64, u64),
}

/// The signed form of `posting`, `(seq, root)`, from the input of a direct `postCheckpoint` call at `place` that posted
/// it, both of whose halves verify under the vault's signer of the epoch it names, as `signers` holds it or the agreed
/// block `observed`'s reads it. Every provider's answer is tried, so a provider that changes an input cannot hide
/// another's, the calls a provider's trace shows a post made through another contract to make included, with the pair
/// it verified under. None when no transaction there is such a call.
/// Error cases:
/// - no provider answers, too few read in full to show the call is not there, or a read of the vault or its
///   verifier has no quorum
pub(crate) async fn checkpoint(
    chain: &impl WatchChain,
    deployment: Deployment,
    (seq, root): (u64, B256),
    place: Place,
    (observed, signers): (&Observed, &mut Signers),
) -> anyhow::Result<Option<(Signed, Pair)>> {
    let filter = Filter::new()
        .address(deployment.store)
        .event_signature(CheckpointPosted::SIGNATURE_HASH)
        .topic1(B256::from(U256::from(seq)));
    let filter = match place {
        Place::Block(hash) => filter.at_block_hash(hash),
        Place::Blocks(from, to) => filter.from_block(from).to_block(to),
    };
    let domain =
        CheckpointDomain { chain_id: deployment.chain_id, vault: engine_core::types::AccountId(deployment.vault.0.0) };
    let (inputs, conclusive) = chain.emitting_inputs(&filter, deployment.store).await?;
    for (to, input) in inputs {
        let Ok(call) = postCheckpointCall::abi_decode(&input) else { continue };
        let c = &call.checkpoint;
        if to != Some(deployment.store) || c.seq != seq || c.root != root {
            continue;
        }
        let decoded = crate::checkpoints::store::decoded(&call, domain);
        let (Some(parent), Some(v3)) = (decoded.parent, decoded.v3.as_ref()) else { continue };
        let digest = crate::tee::checkpoint_digest_v3(domain.chain_id, &domain.vault.0, c.seq, &c.root.0, parent, v3);
        let signer = signers.of(chain, observed, deployment.vault, c.epoch).await?;
        if !recovers(&digest, &call.signature, signer) {
            continue;
        }
        if let Some(key) =
            signers.pq_accepts(chain, observed, deployment.vault, c.epoch, (digest, &call.pqSignature)).await?
        {
            return Ok(Some((Signed::checkpoint(&call, Source::Vault), (signer, key))));
        }
    }
    anyhow::ensure!(conclusive, "too few providers read the postings' transactions in full to show none is there");
    Ok(None)
}

/// The signed form of head `(seq, link)` of signer epoch `epoch` that `LogHeads` took in blocks `from..=to`, from the
/// input of a direct `post` or `postV2` call both of whose halves verify under the vault's signer of the epoch, as
/// `signers` holds it or the agreed block `observed`'s reads it. `LogHeads` checks the ML-DSA half of only some heads,
/// so one a forger of the ECDSA key alone posted is not taken.
/// None when no transaction in the range is such a call.
/// Error cases:
/// - no provider answers, too few read in full to show the call is not there, or a read of the vault or its
///   verifier has no quorum
pub(crate) async fn head(
    chain: &impl WatchChain,
    deployment: Deployment,
    (epoch, seq, link): (u64, u64, B256),
    (from, to): (u64, u64),
    (observed, signers): (&Observed, &mut Signers),
) -> anyhow::Result<Option<PostedHead>> {
    let signer = signers.of(chain, observed, deployment.vault, epoch).await?;
    let filter = Filter::new()
        .address(deployment.log_heads)
        .event_signature(vec![HeadPosted::SIGNATURE_HASH, HeadPostedV2::SIGNATURE_HASH])
        .topic1(B256::from(U256::from(epoch)))
        .topic2(B256::from(U256::from(seq)))
        .from_block(from)
        .to_block(to);
    let (inputs, conclusive) = chain.emitting_inputs(&filter, deployment.log_heads).await?;
    for (called, input) in inputs {
        if called != Some(deployment.log_heads) {
            continue;
        }
        let (digest, signature, pq, head) = if let Ok(call) = postV2Call::abi_decode(&input) {
            let Ok(head) = HeadV2::from_call(&call.head) else { continue };
            if head.head.seq != seq || head.head.link != link {
                continue;
            }
            let digest = head.digest(deployment.chain_id, deployment.vault, epoch);
            let v2 = SignedHead {
                epoch,
                head,
                signature: format!("{:#x}", call.signature),
                pq_signature: engine_wire::encode_pq_signature(&call.pqSignature),
            };
            (digest, call.signature, call.pqSignature, Posted::V2(v2))
        } else if let Ok(call) = postCall::abi_decode(&input) {
            if call.seq != seq || call.link != link {
                continue;
            }
            let digest = crate::tee::log_head_digest(
                deployment.chain_id,
                &deployment.vault.0.0,
                epoch,
                seq,
                &link.0,
                call.parentSeq,
                &call.parentLink.0,
            );
            let (signature, pq) = (call.signature.clone(), call.pqSignature.clone());
            (digest, signature, pq, Posted::V1(call))
        } else {
            continue;
        };
        if !recovers(&hybrid_head_digest(digest, keccak256(&pq).0), &signature, signer) {
            continue;
        }
        let Some(key) = signers.pq_accepts(chain, observed, deployment.vault, epoch, (digest, &pq)).await? else {
            continue;
        };
        let pair = (signer, key);
        return Ok(Some(match head {
            Posted::V2(v2) => PostedHead { signed: Signed::head_v2(&v2, Source::LogHeads)?, v2: Some(v2), pair },
            Posted::V1(call) => PostedHead { signed: Signed::head_v1(epoch, &call), v2: None, pair },
        }));
    }
    anyhow::ensure!(conclusive, "too few providers read the head's transactions in full to show none is there");
    Ok(None)
}

/// A head a direct call posted: a v2 head as the stream carries it, or a v1 head's post.
enum Posted {
    V2(SignedHead),
    V1(postCall),
}

/// Whether the 65-byte ECDSA signature `signature` over `digest` recovers `signer`.
pub(super) fn recovers(digest: &[u8; 32], signature: &[u8], signer: Address) -> bool {
    engine_core::eip712::Signature::try_from(signature)
        .ok()
        .and_then(|signature| engine_core::eip712::recover(&B256::from(*digest), &signature))
        .is_some_and(|recovered| recovered.0 == signer.0.0)
}

/// The vault's signer of each epoch and its ML-DSA key id, each kept once read at a final block: an epoch's pair never
/// changes on one chain, but a reorganisation could begin an epoch with another pair, until its block is final.
#[derive(Debug, Default)]
pub(crate) struct Signers {
    signers: std::collections::BTreeMap<u64, Address>,
    keys: std::collections::BTreeMap<u64, B256>,
    /// The verdicts of the vault's verifier on ML-DSA signatures, by the hash of the digest and the signature, each
    /// with the time it was given. The watcher trusts a verdict for `VERDICT_TRUSTED`, because the vault's owner may
    /// replace the verifier. The map is cleared when it is full.
    verdicts: std::collections::BTreeMap<B256, (bool, std::time::Instant)>,
    /// The epochs whose signer read as zero, with the number of the finalized block they were read at.
    unbegun: std::collections::BTreeMap<u64, u64>,
}

impl Signers {
    /// Returns whether the vault's signer of `epoch` is stored, so that a check of its ECDSA signature reads nothing.
    pub(crate) fn signer_kept(&self, epoch: u64) -> bool {
        self.signers.contains_key(&epoch)
    }

    /// Returns the ML-DSA key id that the vault records for `epoch`, as stored, or read at the agreed block `observed`'s
    /// and stored once that is final. It is none for an epoch the vault has not begun.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    pub(crate) async fn key_id_of(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        vault: Address,
        epoch: u64,
    ) -> anyhow::Result<Option<B256>> {
        if let Some(key) = self.keys.get(&epoch) {
            return Ok(Some(*key));
        }
        let call = signerPqAtEpochCall { epoch }.abi_encode().into();
        let out = chain.view(observed.at, "watch_proof_signer_pq", vault, call).await?;
        let key = signerPqAtEpochCall::abi_decode_returns(&out).context("decoding an epoch's PQ key id")?;
        if key.is_zero() {
            return Ok(None);
        }
        if is_final(observed) {
            self.keys.insert(epoch, key);
        }
        Ok(Some(key))
    }

    /// Returns whether the key id of `epoch` is stored, so that learning it reads nothing.
    pub(crate) fn key_id_kept(&self, epoch: u64) -> bool {
        self.keys.contains_key(&epoch)
    }

    /// Returns whether the vault's signer of `epoch` read as zero at a finalized block as late as `finalized`, so that
    /// a read at that block would read zero again.
    pub(crate) fn unbegun_at(&self, epoch: u64, finalized: u64) -> bool {
        self.unbegun.get(&epoch).is_some_and(|read| *read >= finalized)
    }

    /// Records that the vault's signer of `epoch` read as zero at the finalized block `finalized`.
    pub(crate) fn note_unbegun(&mut self, epoch: u64, finalized: u64) {
        if self.unbegun.len() >= VERDICTS_KEPT {
            self.unbegun.clear();
        }
        self.unbegun.insert(epoch, finalized);
    }

    /// Returns the verifier's verdict on the ML-DSA signature `pq` of `digest`, when it gave one less than
    /// `VERDICT_TRUSTED` before `now`.
    pub(crate) fn pq_verdict(&self, digest: &[u8; 32], pq: &[u8], now: std::time::Instant) -> Option<bool> {
        let (accepted, at) = self.verdicts.get(&verdict_key(digest, pq))?;
        (now.saturating_duration_since(*at) < VERDICT_TRUSTED).then_some(*accepted)
    }

    /// Records that the verifier accepted or rejected the ML-DSA signature `pq` of `digest` at `now`.
    pub(crate) fn note_pq_verdict(&mut self, digest: &[u8; 32], pq: &[u8], accepted: bool, now: std::time::Instant) {
        if self.verdicts.len() >= VERDICTS_KEPT {
            self.verdicts.retain(|_, (_, at)| now.saturating_duration_since(*at) < VERDICT_TRUSTED);
        }
        if self.verdicts.len() >= VERDICTS_KEPT {
            self.verdicts.clear();
        }
        self.verdicts.insert(verdict_key(digest, pq), (accepted, now));
    }

    /// Epoch `epoch`'s pair, once both halves were read at a final block.
    pub(crate) fn final_pair(&self, epoch: u64) -> Option<Pair> {
        Some((*self.signers.get(&epoch)?, *self.keys.get(&epoch)?))
    }

    /// The vault's signer of `epoch`, as kept, or read at the agreed block `observed`'s and kept once that is final.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    pub(crate) async fn of(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        vault: Address,
        epoch: u64,
    ) -> anyhow::Result<Address> {
        if let Some(signer) = self.signers.get(&epoch) {
            return Ok(*signer);
        }
        let call = signerAtEpochCall { epoch }.abi_encode().into();
        let out = chain.view(observed.at, "watch_proof_signer", vault, call).await?;
        let signer = signerAtEpochCall::abi_decode_returns(&out).context("decoding the vault's signer of an epoch")?;
        // An epoch the vault has not begun has no signer yet, and gets one when it begins.
        if !signer.is_zero() && is_final(observed) {
            self.signers.insert(epoch, signer);
        }
        Ok(signer)
    }

    /// Epoch `epoch`'s key id when `pq` is the ML-DSA-65 signature over `digest` of that key, as the vault's verifier
    /// judges it at the agreed block `observed`'s, read through the quorum: the check `FaultProof` makes of an
    /// artefact's ML-DSA half. The epoch's key id is kept once read at a final block.
    /// Error cases:
    /// - no quorum, or an answer does not decode
    pub(crate) async fn pq_accepts(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        vault: Address,
        epoch: u64,
        (digest, pq): ([u8; 32], &[u8]),
    ) -> anyhow::Result<Option<B256>> {
        let key_id = match self.keys.get(&epoch) {
            Some(key_id) => *key_id,
            None => {
                let call = signerPqAtEpochCall { epoch }.abi_encode().into();
                let out = chain.view(observed.at, "watch_proof_signer_pq", vault, call).await?;
                let key_id = signerPqAtEpochCall::abi_decode_returns(&out).context("decoding an epoch's PQ key id")?;
                // An epoch the vault has not begun has no key yet, and gets one when it begins.
                if key_id.is_zero() {
                    return Ok(None);
                }
                if is_final(observed) {
                    self.keys.insert(epoch, key_id);
                }
                key_id
            }
        };
        let out = chain.view(observed.at, "watch_proof_verifier", vault, pqVerifierCall {}.abi_encode().into()).await?;
        let verifier = pqVerifierCall::abi_decode_returns(&out).context("decoding the vault's ML-DSA verifier")?;
        let call = verifyCall { keyId: key_id, digest: B256::from(digest), signature: pq.to_vec().into() };
        let out = chain.view(observed.at, "watch_proof_pq_verify", verifier, call.abi_encode().into()).await?;
        let verdict = verifyCall::abi_decode_returns(&out).context("decoding the ML-DSA verifier's verdict")?;
        Ok((verdict.0 == verifyCall::SELECTOR).then_some(key_id))
    }

    /// Epoch `epoch`'s pair, as kept, or read at the agreed block `observed`'s, each half kept once that is final.
    /// Error cases:
    /// - no quorum, or an answer does not decode
    pub(crate) async fn pair(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        vault: Address,
        epoch: u64,
    ) -> anyhow::Result<Pair> {
        let signer = self.of(chain, observed, vault, epoch).await?;
        let key = match self.keys.get(&epoch) {
            Some(key) => *key,
            None => {
                let call = signerPqAtEpochCall { epoch }.abi_encode().into();
                let out = chain.view(observed.at, "watch_proof_signer_pq", vault, call).await?;
                let key = signerPqAtEpochCall::abi_decode_returns(&out).context("decoding an epoch's PQ key id")?;
                if !key.is_zero() && is_final(observed) {
                    self.keys.insert(epoch, key);
                }
                key
            }
        };
        Ok((signer, key))
    }
}

/// How many verdicts on ML-DSA signatures are remembered.
const VERDICTS_KEPT: usize = 4_096;
/// How long a verdict on an ML-DSA signature is trusted.
const VERDICT_TRUSTED: std::time::Duration = std::time::Duration::from_secs(600);

/// Returns what identifies an ML-DSA signature of a digest.
fn verdict_key(digest: &[u8; 32], pq: &[u8]) -> B256 {
    alloy::primitives::keccak256([digest.as_slice(), pq].concat())
}

/// Whether the agreed block `observed`'s is final.
fn is_final(observed: &Observed) -> bool {
    observed.finalized.is_some_and(|finalized| finalized.number >= observed.at.number)
}
