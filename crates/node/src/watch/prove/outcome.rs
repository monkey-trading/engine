//! What the chain shows of an epoch's proofs, read through the quorum: whether an earlier proof left a new one nothing
//! to do, and whether that proof is final; the block number a proof's commitment was recorded at, which the strike must
//! follow; and, for a strike whose nonce is used, whether the epoch is struck and whose the reward is. A receipt is
//! only a hint of the strike's events, which say what it refused and whether it paused, for the page. A landed strike's
//! proof is kept until its block is final, and the strike sent again if the finalized chain lacks it or its claim.

use std::time::Duration;

use alloy::primitives::utils::format_ether;
use alloy::primitives::{Address, B256, U256};
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::Context;
use tokio::time::Instant;
use tracing::{error, info};

use crate::custody::{BlockRef, Observed, Receipt};
use crate::watch::chain::WatchChain;
use crate::watch::prove::Prover;
use crate::watch::prove::account::Sent;
use crate::watch::prove::artefact::{
    self, CheckpointsStruck, EquivocationProven, commitmentsCall, rewardsCall, strikesCall,
};
use crate::watch::prove::state::{Proof, Reward, Stage};

/// How long a strike whose nonce is used waits for a receipt a majority of the providers agree on, to tell its own
/// success from another proof's when the epoch's reward does not show it.
pub(super) const RECEIPT_WAIT: Duration = Duration::from_secs(30);

/// Whether an earlier proof leaves a new proof of an epoch nothing to do.
pub(crate) enum Earlier {
    /// It does not: the epoch is not struck, or its reward is unclaimed and the pair can pay.
    Nothing,
    /// It does, as the finalized block shows: why.
    Final(String),
    /// It does at the agreed block, which is not final yet, so a reorganisation could still undo it.
    Pending,
}

impl Prover {
    /// Whether an earlier proof leaves a proof of `epoch` nothing to do, as the agreed block `now`'s and its finalized
    /// block show: the epoch is struck, and the pair cannot pay, or the epoch's reward is already claimed from
    /// `fault_proof`, the contract the proof is made for.
    /// Error cases:
    /// - the store or the fault proof contract cannot be read through the quorum
    pub(super) async fn earlier(
        &self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
        (paying, fault_proof): (bool, Address),
    ) -> anyhow::Result<Earlier> {
        let done = async |at: BlockRef| -> anyhow::Result<Option<String>> {
            if !self.struck(chain, at, fault_proof, epoch).await? {
                return Ok(None);
            }
            if !paying {
                return Ok(Some(format!("an earlier proof struck signer epoch {epoch}, and this pair pays nothing")));
            }
            let reward = self.reward_of(chain, at, fault_proof, epoch).await?;
            Ok((!reward.recipient.is_zero()).then(|| {
                format!("an earlier proof struck signer epoch {epoch} and claimed its reward for {}", reward.recipient)
            }))
        };
        if done(now.at).await?.is_none() {
            return Ok(Earlier::Nothing);
        }
        match now.finalized {
            Some(finalized) => Ok(done(finalized).await?.map_or(Earlier::Pending, Earlier::Final)),
            None => Ok(Earlier::Pending),
        }
    }

    /// Whether a proof of signer epoch `epoch` itself has struck it through `fault_proof`, voted at `at`: its strike
    /// count, which only such a proof raises. The checkpoint store's `epochStruck` is no answer, as a strike of another
    /// epoch that pauses also sets it for the epoch in force while that epoch's own checkpoints stand.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    pub(super) async fn struck(
        &self,
        chain: &impl WatchChain,
        at: BlockRef,
        fault_proof: Address,
        epoch: u64,
    ) -> anyhow::Result<bool> {
        let out = chain.view(at, "watch_strikes", fault_proof, strikesCall { epoch }.abi_encode().into()).await?;
        Ok(!strikesCall::abi_decode_returns(&out).context("decoding a strike count")?.is_zero())
    }

    /// Signer epoch `epoch`'s reward as `fault_proof` holds it, voted at `at`.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    pub(super) async fn reward_of(
        &self,
        chain: &impl WatchChain,
        at: BlockRef,
        fault_proof: Address,
        epoch: u64,
    ) -> anyhow::Result<artefact::rewardsReturn> {
        let out = chain.view(at, "watch_reward", fault_proof, rewardsCall { epoch }.abi_encode().into()).await?;
        rewardsCall::abi_decode_returns(&out).context("decoding a reward")
    }

    /// Whether the proof of `epoch`'s commitment has landed, as a read voted at the agreed block `now`'s shows; once it
    /// has, the proof is at `Committed` with the commitment's block, which is sealed, so the strike lands after it.
    /// Error cases:
    /// - no quorum, or the progress cannot be kept
    pub(super) async fn committed(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
    ) -> anyhow::Result<bool> {
        let Some(proof) = self.proofs.epochs.get(&epoch).and_then(|held| held.proof.clone()) else { return Ok(false) };
        let Some(commitment) = proof.commitment else { return Ok(false) };
        let Some(block) = commitment_block(chain, now.at, proof.fault_proof, commitment).await? else {
            return Ok(false);
        };
        if (proof.committed, &proof.stage) != (Some(block), &Stage::Committed) {
            info!(epoch, block, "the proof's commitment landed");
            if let Some(proof) = self.epoch(epoch).proof.as_mut() {
                (proof.committed, proof.stage) = (Some(block), Stage::Committed);
            }
            self.save()?;
        }
        Ok(true)
    }

    /// Records the strike `sent` of `proof`, whose nonce the agreed block `now`'s shows used, by what the chain shows
    /// there: once it shows the epoch struck, pages `watch_proof_submitted` and keeps the reward the strike claimed for
    /// the proof's recipient, its own or taken over from a claim under a later commitment. `landed`, the hash that
    /// landed and its receipt as a majority of the providers show it, names the strike's events: an epoch another proof
    /// struck while this strike claimed nothing is told from a reverted receipt, and a missing one is waited for
    /// `RECEIPT_WAIT`, after which the strike is taken as this one's. Either way the proof is kept until its block is
    /// final.
    /// Error cases:
    /// - the strike did not strike the epoch, a read has no quorum, or the progress cannot be kept
    pub(super) async fn landed(
        &mut self,
        chain: &impl WatchChain,
        now: Observed,
        epoch: u64,
        proof: &Proof,
        sent: &Sent,
        landed: Option<&(B256, Receipt)>,
    ) -> anyhow::Result<()> {
        let (hash, receipt) = landed.map_or((sent.hash, None), |(hash, receipt)| (*hash, Some(receipt)));
        if !self.struck(chain, now.at, proof.fault_proof, epoch).await? {
            // A block that used its nonce shows the epoch not struck: the strike reverted, or another transaction took
            // the nonce. The pair is set aside and taken again after `RETRY_AFTER`.
            self.set_aside(epoch, proof)?;
            anyhow::bail!("the strike's transaction {} used its nonce but did not strike the epoch", sent.hash);
        }
        let reward = self.reward_of(chain, now.at, proof.fault_proof, epoch).await?;
        let ours = proof.commitment.is_some() && reward.recipient == proof.recipient;
        if !ours {
            let first_seen = *self.consumed.entry(sent.hash).or_insert_with(Instant::now);
            match receipt {
                // A paying pair whose reward is unclaimed reverted for a reason of its own: set aside, and paged.
                Some(receipt) if !receipt.succeeded() && proof.commitment.is_some() && reward.recipient.is_zero() => {
                    self.consumed.remove(&sent.hash);
                    self.set_aside(epoch, proof)?;
                    anyhow::bail!("the strike's transaction {hash} reverted, and the epoch's reward is unclaimed");
                }
                Some(receipt) if !receipt.succeeded() => {
                    self.consumed.remove(&sent.hash);
                    let why = "an earlier proof struck the epoch, and this strike reverted";
                    info!(epoch, transaction = %hash, "{why}");
                    self.resolve(epoch, &format!("nothing is left to prove: {why}"));
                    return self.keep_until_final(chain, &now, epoch).await;
                }
                None if first_seen.elapsed() < RECEIPT_WAIT => return Ok(()),
                _ => {}
            }
        }
        self.consumed.remove(&sent.hash);
        let logs = receipt.map_or(&[][..], |receipt| &receipt.logs);
        let event = logs
            .iter()
            .filter(|log| log.address() == proof.fault_proof)
            .find_map(|log| EquivocationProven::decode_log(&log.inner).ok().map(|event| event.data));
        let strike = logs
            .iter()
            .filter(|log| log.address() == self.deployment.store)
            .find_map(|log| CheckpointsStruck::decode_log(&log.inner).ok().map(|event| event.data));
        // A paying strike that names a member and claimed nothing while the reward is unclaimed may have landed at its
        // commitment's block number, as one a reorganisation left behind the commitment can: it is struck once more,
        // from a later block, to claim the reward.
        let retry = proof.commitment.is_some()
            && proof.restruck.is_none()
            && reward.recipient.is_zero()
            && event.as_ref().is_some_and(|event| !event.member.is_zero());
        if retry {
            if let Some(kept) = self.epoch(epoch).proof.as_mut() {
                (kept.restruck, kept.stage) = (Some(hash), Stage::Committed);
            }
            self.save()?;
            error!(
                alert = "watch_proof_submitted", epoch, seq = proof.seq, transaction = %hash,
                "the watcher proved that signer epoch {epoch}'s key signed two histories at seq {}: {}; it claimed \
                 nothing though its commitment is on the chain, so it is sent once more from a later block to claim \
                 the reward",
                proof.seq,
                struck_text(strike.as_ref())
            );
            self.resolve(epoch, "the proof landed");
            return Ok(());
        }
        // A member with no self-bond is slashed of nothing, and the claim it leaves pays nothing to settle.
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
        } else if !(proof.a.hybrid() && proof.b.hybrid()) {
            "it holds a seal or a frame no chain point signs, signed with ECDSA alone, so it pays nothing".to_owned()
        } else if proof.commitment.is_none() {
            "neither artefact names a turn, so it names no member and pays nothing".to_owned()
        } else if event.as_ref().is_some_and(|event| event.member.is_zero()) {
            "its artefacts name no member that held office under the epoch, so it pays nothing".to_owned()
        } else if reward.recipient.is_zero() {
            "the member's self-bond could not be slashed, so it claims nothing and leaves the reward to a later proof"
                .to_owned()
        } else if proof.committed.is_some_and(|committed| committed < reward.committedAt) {
            format!("the reward's payout time had passed, so it stays {}'s", reward.recipient)
        } else {
            format!("another proof's earlier commitment holds the reward, for {}", reward.recipient)
        };
        if collects {
            let (fault_proof, recipient, settle) = (proof.fault_proof, proof.recipient, None);
            let (struck_in, settles_at) = (now.at.number, reward.settlesAt);
            self.epoch(epoch).reward = Some(Reward { fault_proof, recipient, struck_in, settles_at, settle });
        }
        // Kept with the transaction its page names before the page goes: a start sends the page again while the strike
        // is not final, as an alert queued before a crash may be lost.
        self.set_stage(epoch, Stage::Landed { block: now.at.number, paged: Some(hash) })?;
        error!(
            alert = "watch_proof_submitted", epoch, seq = proof.seq, transaction = %hash,
            "the watcher proved that signer epoch {epoch}'s key signed two histories at seq {}: {}; {pays}",
            proof.seq,
            struck_text(strike.as_ref())
        );
        self.resolve(epoch, "the proof landed");
        self.balance_read = None;
        self.hold_until_final(chain, &now, epoch, now.at.number).await
    }

    /// Lets the reward of `epoch` go, keeping the settlement it may hold as an orphan, as that may still land.
    pub(super) fn drop_reward(&mut self, epoch: u64) {
        if let Some(sent) = self.epoch(epoch).reward.take().and_then(|reward| reward.settle) {
            self.orphan(&sent);
        }
    }

    /// Keeps the proof of `epoch`, which the agreed block `now`'s shows struck, until that block is final.
    /// Error cases:
    /// - as `hold_until_final`'s
    async fn keep_until_final(&mut self, chain: &impl WatchChain, now: &Observed, epoch: u64) -> anyhow::Result<()> {
        self.set_stage(epoch, Stage::Landed { block: now.at.number, paged: None })?;
        self.hold_until_final(chain, now, epoch, now.at.number).await
    }

    /// Lets the proof of `epoch`, whose epoch a voted read at block `block` showed struck, go once that block is final
    /// and the finalized block shows the epoch struck and holds the reward the proof claimed, if it claimed one. Else a
    /// reorganisation undid the strike or its claim, though another strike may hold the epoch: the reward is let go,
    /// and the strike sent again, with its commitment again if that went too.
    /// Error cases:
    /// - a read has no quorum, the progress cannot be kept, or a reorganisation undid the strike or its claim
    pub(super) async fn hold_until_final(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
        block: u64,
    ) -> anyhow::Result<()> {
        let Some(finalized) = now.finalized.filter(|finalized| finalized.number >= block) else { return Ok(()) };
        let Some(held) = self.proofs.epochs.get(&epoch) else { return Ok(()) };
        let Some(proof) = held.proof.clone() else { return Ok(()) };
        let claimed = held.reward.clone();
        let struck = self.struck(chain, finalized, proof.fault_proof, epoch).await?;
        let kept = match &claimed {
            Some(reward) if struck => {
                let held = self.reward_of(chain, finalized, reward.fault_proof, epoch).await?;
                if !held.recipient.is_zero()
                    && held.recipient != reward.recipient
                    && proof.committed.is_some_and(|committed| held.committedAt < committed)
                {
                    // A proof committed earlier took the reward over, as `FaultProof` lets it before the payout time.
                    let recipient = held.recipient;
                    info!(epoch, %recipient, "a proof committed earlier took signer epoch {epoch}'s reward over");
                    self.drop_reward(epoch);
                    return self.drop_proof(epoch);
                }
                held.recipient == reward.recipient
            }
            _ => struck,
        };
        if kept {
            return self.drop_proof(epoch);
        }
        let committed = match proof.commitment {
            Some(commitment) => commitment_block(chain, finalized, proof.fault_proof, commitment).await?,
            None => None,
        };
        self.drop_reward(epoch);
        let held = self.epoch(epoch);
        if let Some(kept) = held.proof.as_mut() {
            let stage =
                if proof.commitment.is_some() && committed.is_none() { Stage::Planned } else { Stage::Committed };
            (kept.committed, kept.stage) = (committed, stage);
        }
        self.save()?;
        anyhow::bail!("the strike seen at block {block}, or its claim, is not on the finalized chain; it is sent again")
    }
}

/// The block number `fault_proof` recorded commitment `commitment` at, as it holds it at the agreed block `at`, voted;
/// none while it has not.
/// Error cases:
/// - no quorum, or the answer does not decode
pub(super) async fn commitment_block(
    chain: &impl WatchChain,
    at: BlockRef,
    fault_proof: Address,
    commitment: alloy::primitives::B256,
) -> anyhow::Result<Option<u64>> {
    let call = commitmentsCall { commitment }.abi_encode().into();
    let out = chain.view(at, "watch_commitment", fault_proof, call).await?;
    let block: U256 = commitmentsCall::abi_decode_returns(&out).context("decoding a commitment's block")?;
    Ok((!block.is_zero()).then(|| block.saturating_to::<u64>()))
}

/// What a strike's `CheckpointsStruck` event says it did, for the page.
pub(super) fn struck_text(strike: Option<&CheckpointsStruck>) -> String {
    match strike {
        Some(strike) if strike.retired != Address::ZERO => format!(
            "the strike refused {} checkpoints from seq {}, retired signer {} and paused withdrawals and claims",
            strike.refused, strike.firstSeq, strike.retired
        ),
        Some(strike) if strike.refused > 0 => {
            format!("the strike refused {} checkpoints from seq {}", strike.refused, strike.firstSeq)
        }
        Some(_) => "the strike refused no checkpoint and paused nothing, as the epoch's key is no longer the vault's \
                    signer and none of its checkpoints is still inside its challenge window"
            .to_owned(),
        None => "the receipt carries no CheckpointsStruck event".to_owned(),
    }
}
