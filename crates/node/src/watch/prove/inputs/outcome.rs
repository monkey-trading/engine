//! What the chain shows of an input proof, read through the quorum: whether an earlier proof left it nothing to do, as
//! nothing is left to strike of its checkpoint and its reward, where it can pay, is claimed or its checkpoints kept by
//! none;
//! whether its checkpoints are kept and its commitment landed; and, once its proof's nonce is used, whether it landed
//! and whose the reward is. A receipt is only a hint of the proof's events, for the page. A landed proof is kept until
//! its block is final, and sent again if the finalized chain lacks it or its claim.

use alloy::primitives::utils::format_ether;
use alloy::primitives::{Address, B256};
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::Context;
use tokio::time::Instant;
use tracing::{error, info};

use crate::custody::{BlockRef, Observed, Receipt};
use crate::watch::chain::WatchChain;
use crate::watch::inputs::abi::{InputsProven, struckCall};
use crate::watch::inputs::{Counted, InputFault, settled};
use crate::watch::prove::Prover;
use crate::watch::prove::account::Sent;
use crate::watch::prove::artefact::CheckpointsStruck;
use crate::watch::prove::inputs::CONTRACT;
use crate::watch::prove::outcome::{RECEIPT_WAIT, commitment_block};
use crate::watch::prove::state::{InputsProof, Reward, Stage};

/// Whether an earlier proof leaves a proof of a fault nothing to do.
pub(super) enum Earlier {
    /// It does not: something is left to strike of the checkpoint, or a proof that can pay may still claim the
    /// unclaimed reward.
    Nothing,
    /// It does, as the finalized block shows: why.
    Final(String),
    /// It does at the agreed block, which is not final yet.
    Pending,
}

/// Whether `contract` keeps `checkpoint`, at the agreed block `at`.
/// Error cases:
/// - no quorum, or the answer does not decode
pub(super) async fn kept(
    chain: &impl WatchChain,
    at: BlockRef,
    contract: Address,
    checkpoint: &Counted,
) -> anyhow::Result<bool> {
    let call = struckCall { seq: checkpoint.seq, epoch: checkpoint.epoch, inputs: checkpoint.inputs };
    let out = chain.view(at, "watch_input_kept", contract, call.abi_encode().into()).await?;
    Ok(struckCall::abi_decode_returns(&out).context("decoding a kept checkpoint")?.stamp != 0)
}

impl Prover {
    /// Whether an earlier proof leaves `fault` nothing to do, as the agreed block `now`'s and its finalized block show:
    /// nothing is left to strike of its checkpoint, and a proof of it cannot pay, the epoch's input reward is claimed,
    /// or the input proof keeps one of its checkpoints no longer.
    /// Error cases:
    /// - a read has no quorum
    pub(super) async fn inputs_earlier(
        &self,
        chain: &impl WatchChain,
        now: &Observed,
        fault: &InputFault,
    ) -> anyhow::Result<Earlier> {
        let contract = self.inputs.as_ref().map_or(Address::ZERO, |running| running.contract);
        let (checkpoint, vault) = (&fault.checkpoint, self.deployment.vault);
        let done = async |at: BlockRef| -> anyhow::Result<Option<String>> {
            if !settled(chain, at, vault, checkpoint).await? {
                return Ok(None);
            }
            let seq = checkpoint.seq;
            if !checkpoint.pays() {
                return Ok(Some(format!("checkpoint {seq} is struck, and its proof pays nothing")));
            }
            let reward = self.reward_of(chain, at, contract, checkpoint.epoch).await?;
            if !reward.recipient.is_zero() {
                return Ok(Some(format!(
                    "checkpoint {seq} is struck, and an earlier proof claimed the epoch's reward for {}",
                    reward.recipient
                )));
            }
            for read in fault.checkpoints() {
                if !kept(chain, at, contract, read).await? {
                    let held = read.seq;
                    return Ok(Some(format!(
                        "checkpoint {seq} is struck, and the input proof keeps no checkpoint {held}"
                    )));
                }
            }
            Ok(None)
        };
        if done(now.at).await?.is_none() {
            return Ok(Earlier::Nothing);
        }
        match now.finalized {
            Some(finalized) => Ok(done(finalized).await?.map_or(Earlier::Pending, Earlier::Final)),
            None => Ok(Earlier::Pending),
        }
    }

    /// Whether the input proof of `epoch`'s commitment has landed, as a voted read at the agreed block `now`'s shows;
    /// once it has, the proof is at `Committed` with the commitment's block.
    /// Error cases:
    /// - no quorum, or the progress cannot be kept
    pub(super) async fn input_committed(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
    ) -> anyhow::Result<bool> {
        let Some(proof) = self.proofs.inputs.get(&epoch).and_then(|held| held.proof.clone()) else { return Ok(false) };
        let Some(commitment) = proof.commitment else { return Ok(false) };
        let Some(block) = commitment_block(chain, now.at, proof.input_proof, commitment).await? else {
            return Ok(false);
        };
        if (proof.committed, &proof.stage) != (Some(block), &Stage::Committed) {
            info!(epoch, block, "the input proof's commitment landed");
            if let Some(proof) = self.proofs.inputs.entry(epoch).or_default().proof.as_mut() {
                (proof.committed, proof.stage) = (Some(block), Stage::Committed);
            }
            self.save()?;
        }
        Ok(true)
    }

    /// Records the proof `sent` of `proof`, whose nonce the agreed block `now`'s shows used, by what the chain shows
    /// there: once nothing is left to strike of the checkpoint, or the epoch's reward is the proof's recipient's, pages
    /// `watch_proof_submitted` and keeps the reward the proof claimed. `landed`, the hash that landed and its receipt
    /// as a majority of the providers show it, tells a proof that reverted after another struck the checkpoint, and a
    /// missing one is waited for `RECEIPT_WAIT`. Either way the proof is kept until its block is final.
    /// Error cases:
    /// - the proof did not land, a read has no quorum, or the progress cannot be kept
    pub(super) async fn input_landed(
        &mut self,
        chain: &impl WatchChain,
        now: Observed,
        epoch: u64,
        proof: &InputsProof,
        sent: &Sent,
        landed: Option<&(B256, Receipt)>,
    ) -> anyhow::Result<()> {
        let (hash, receipt) = landed.map_or((sent.hash, None), |(hash, receipt)| (*hash, Some(receipt)));
        let checkpoint = &proof.fault.checkpoint;
        let struck = settled(chain, now.at, self.deployment.vault, checkpoint).await?;
        let reward = self.reward_of(chain, now.at, proof.input_proof, epoch).await?;
        let ours = proof.commitment.is_some() && reward.recipient == proof.recipient;
        if !struck && !ours {
            self.set_input_aside(epoch)?;
            anyhow::bail!(
                "the input proof's transaction {} used its nonce, and the checkpoint is not struck",
                sent.hash
            );
        }
        if !ours {
            let first_seen = *self.consumed.entry(sent.hash).or_insert_with(Instant::now);
            match receipt {
                Some(receipt) if !receipt.succeeded() && proof.commitment.is_some() && reward.recipient.is_zero() => {
                    self.consumed.remove(&sent.hash);
                    self.set_input_aside(epoch)?;
                    anyhow::bail!("the input proof's transaction {hash} reverted, and the epoch's reward is unclaimed");
                }
                Some(receipt) if !receipt.succeeded() => {
                    self.consumed.remove(&sent.hash);
                    let why = "an earlier proof struck the checkpoint, and this proof reverted";
                    info!(epoch, transaction = %hash, "{why}");
                    self.resolve_inputs(epoch, &format!("nothing is left to prove: {why}"));
                    self.set_input_stage(epoch, Stage::Landed { block: now.at.number, paged: None })?;
                    return self.hold_input_until_final(chain, &now, epoch, now.at.number).await;
                }
                None if first_seen.elapsed() < RECEIPT_WAIT => return Ok(()),
                _ => {}
            }
        }
        self.consumed.remove(&sent.hash);
        let logs = receipt.map_or(&[][..], |receipt| &receipt.logs);
        let event = logs
            .iter()
            .filter(|log| log.address() == proof.input_proof)
            .find_map(|log| InputsProven::decode_log(&log.inner).ok().map(|event| event.data));
        let strike = logs
            .iter()
            .filter(|log| log.address() == self.deployment.store)
            .find_map(|log| CheckpointsStruck::decode_log(&log.inner).ok().map(|event| event.data));
        let (seq, source, kind) = (checkpoint.seq, proof.fault.source_name(), proof.fault.kind().name());
        let what = format!("checkpoint {seq} of signer epoch {epoch} is wrong about the {source} source ({kind})");
        // A paying proof that names a member and claimed nothing while the reward is unclaimed may have landed at its
        // commitment's block number: it is sent once more, from a later block, to claim the reward.
        let retry = proof.commitment.is_some()
            && proof.restruck.is_none()
            && reward.recipient.is_zero()
            && event.as_ref().is_some_and(|event| !event.member.is_zero());
        if retry {
            if let Some(kept) = self.proofs.inputs.entry(epoch).or_default().proof.as_mut() {
                (kept.restruck, kept.stage) = (Some(hash), Stage::Committed);
            }
            self.save()?;
            error!(
                alert = "watch_proof_submitted", contract = CONTRACT, epoch, seq, source, kind, transaction = %hash,
                "the watcher proved {what}: {}; it claimed nothing though its commitment is on the chain, so it is \
                 sent once more from a later block to claim the reward",
                struck_text(strike.as_ref())
            );
            self.resolve_inputs(epoch, "the input proof landed");
            return Ok(());
        }
        let collects = ours && !reward.amount.is_zero();
        let pays = if collects {
            format!(
                "it claimed the epoch's reward, {} MONKEY of {}'s self-bond, for {}, payable from {}",
                format_ether(reward.amount),
                reward.member,
                proof.recipient,
                reward.settlesAt
            )
        } else if ours {
            format!("the member {} has no self-bond, so it pays nothing", reward.member)
        } else if proof.commitment.is_none() {
            "the checkpoint names no turn, so it names no member and pays nothing".to_owned()
        } else if event.as_ref().is_some_and(|event| event.member.is_zero()) {
            "its checkpoint names no member that held office under the epoch, so it pays nothing".to_owned()
        } else if reward.recipient.is_zero() {
            "the member's self-bond could not be slashed, so it claims nothing".to_owned()
        } else {
            format!("another proof's earlier commitment holds the reward, for {}", reward.recipient)
        };
        if collects {
            let (fault_proof, recipient, settle) = (proof.input_proof, proof.recipient, None);
            let (struck_in, settles_at) = (now.at.number, reward.settlesAt);
            self.proofs.inputs.entry(epoch).or_default().reward =
                Some(Reward { fault_proof, recipient, struck_in, settles_at, settle });
        }
        self.set_input_stage(epoch, Stage::Landed { block: now.at.number, paged: Some(hash) })?;
        error!(
            alert = "watch_proof_submitted", contract = CONTRACT, epoch, seq, source, kind, transaction = %hash,
            "the watcher proved {what}: {}; {pays}",
            struck_text(strike.as_ref())
        );
        self.resolve_inputs(epoch, "the input proof landed");
        self.balance_read = None;
        self.hold_input_until_final(chain, &now, epoch, now.at.number).await
    }

    /// Lets the input proof of `epoch`, which a voted read at block `block` showed landed, go once that block is final
    /// and the finalized block shows nothing left to strike of its checkpoint and holds the reward it claimed, if it
    /// claimed one. Else a reorganisation undid it, or its claim: the reward is let go, and the proof sent again.
    /// Error cases:
    /// - a read has no quorum, the progress cannot be kept, or a reorganisation undid the proof or its claim
    pub(super) async fn hold_input_until_final(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
        block: u64,
    ) -> anyhow::Result<()> {
        let Some(finalized) = now.finalized.filter(|finalized| finalized.number >= block) else { return Ok(()) };
        let Some(held) = self.proofs.inputs.get(&epoch) else { return Ok(()) };
        let Some(proof) = held.proof.clone() else { return Ok(()) };
        let claimed = held.reward.clone();
        let struck = settled(chain, finalized, self.deployment.vault, &proof.fault.checkpoint).await?;
        let kept = match &claimed {
            Some(reward) => {
                let held = self.reward_of(chain, finalized, reward.fault_proof, epoch).await?;
                if !held.recipient.is_zero()
                    && held.recipient != reward.recipient
                    && proof.committed.is_some_and(|committed| held.committedAt < committed)
                {
                    let recipient = held.recipient;
                    info!(epoch, %recipient, "a proof committed earlier took the epoch's input reward over");
                    self.drop_input_reward(epoch);
                    return self.drop_input_proof(epoch);
                }
                held.recipient == reward.recipient
            }
            None => struck,
        };
        if kept {
            return self.drop_input_proof(epoch);
        }
        let committed = match proof.commitment {
            Some(commitment) => commitment_block(chain, finalized, proof.input_proof, commitment).await?,
            None => None,
        };
        self.drop_input_reward(epoch);
        if let Some(kept) = self.proofs.inputs.entry(epoch).or_default().proof.as_mut() {
            let stage =
                if proof.commitment.is_some() && committed.is_none() { Stage::Planned } else { Stage::Committed };
            (kept.committed, kept.stage) = (committed, stage);
        }
        self.save()?;
        anyhow::bail!(
            "the input proof seen at block {block}, or its claim, is not on the finalized chain; it is sent again"
        )
    }

    /// Lets the input reward of `epoch` go, keeping the settlement it may hold as an orphan, as that may still land.
    fn drop_input_reward(&mut self, epoch: u64) {
        if let Some(sent) =
            self.proofs.inputs.get_mut(&epoch).and_then(|held| held.reward.take()).and_then(|r| r.settle)
        {
            self.orphan(&sent);
        }
    }
}

/// What a proof's `CheckpointsStruck` event says it did, for the page.
fn struck_text(strike: Option<&CheckpointsStruck>) -> String {
    crate::watch::prove::outcome::struck_text(strike)
}
