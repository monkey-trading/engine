//! The reward a strike of the watcher's claimed, collected once it is due: from when it settles, the watcher simulates
//! and sends `FaultProof.settle`, which pays whoever the reward then names, unless anyone has paid it already. Whether
//! it is paid is read voted, never from a receipt, and the reward is kept until a final block shows it paid, so a
//! reorganisation that undoes the payment is settled again. A settlement waits in the contract meanwhile, so one that
//! fails warns, is tried again after `RETRY_AFTER`, and pages nothing.

use alloy::primitives::Bytes;
use alloy::primitives::utils::format_ether;
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::Context;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::custody::{BlockRef, Observed};
use crate::watch::chain::WatchChain;
use crate::watch::prove::artefact::{RewardPaid, paidCall, revert_reason, settleCall};
use crate::watch::prove::send::{Kept, gas_limit};
use crate::watch::prove::state::Reward;
use crate::watch::prove::{Prover, RETRY_AFTER, SETTLE_GAS};

impl Prover {
    /// Collects the reward of `epoch` once it is due, as the agreed block `observed`'s shows it; after a failure, once
    /// `RETRY_AFTER` has passed.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(super) async fn advance_reward(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        epoch: u64,
    ) -> anyhow::Result<()> {
        let Some(reward) = self.proofs.epochs.get(&epoch).and_then(|held| held.reward.clone()) else { return Ok(()) };
        if self.settle_after.get(&epoch).is_some_and(|after| Instant::now() < *after) {
            return Ok(());
        }
        match self.collect(chain, observed, epoch, &reward).await {
            Ok(next) => {
                self.epoch(epoch).reward = next;
                self.save()
            }
            Err(e) if e.is::<super::ProgressUnsaved>() => Err(e),
            Err(e) => {
                warn!(epoch, "signer epoch {epoch}'s reward could not be collected; it is tried again: {e:#}");
                self.settle_after.insert(epoch, Instant::now() + RETRY_AFTER);
                Ok(())
            }
        }
    }

    /// What is owed of `reward` after this poll: none once the finalized block shows it paid. A payment the agreed
    /// block shows is waited on until final, and settled again if a reorganisation undoes it.
    /// Error cases:
    /// - a read or send fails, the settlement would revert, paid nothing or waited behind a nonce no transaction
    ///   holds, or the progress cannot be kept
    async fn collect(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        epoch: u64,
        reward: &Reward,
    ) -> anyhow::Result<Option<Reward>> {
        if let Some(finalized) = observed.finalized
            && self.paid(chain, finalized, reward, epoch).await?
        {
            info!(epoch, "signer epoch {epoch}'s reward is paid, as a final block shows");
            // A settlement of its own still kept may land yet, and holds its nonce until then.
            if let Some(sent) = &reward.settle {
                self.orphan(sent);
            }
            return Ok(None);
        }
        if let Some(sent) = &reward.settle {
            let receipt = match self.pending(chain, observed, epoch, sent, false).await? {
                // A replacement signed while it waits is kept in the reward's place.
                Kept::Waiting => return Ok(self.proofs.epochs.get(&epoch).and_then(|held| held.reward.clone())),
                Kept::Used(landed) => landed,
                Kept::Blocked => {
                    self.orphan(sent);
                    self.epoch(epoch).reward = Some(Reward { settle: None, ..reward.clone() });
                    anyhow::bail!(
                        "the settlement's transaction {} waited behind a nonce no transaction holds",
                        sent.hash
                    );
                }
            };
            let paid = self.paid(chain, observed.at, reward, epoch).await?;
            // Paid or not, its transaction is done with: a payment is waited on until final, and another is signed if
            // none is shown.
            self.epoch(epoch).reward = Some(Reward { settle: None, ..reward.clone() });
            if !paid {
                anyhow::bail!("the settlement's transaction {} used its nonce but paid nothing", sent.hash);
            }
            let (hash, logs) = receipt.map_or((sent.hash, Vec::new()), |(hash, receipt)| (hash, receipt.logs));
            let event = logs
                .iter()
                .filter(|log| log.address() == reward.fault_proof)
                .find_map(|log| RewardPaid::decode_log(&log.inner).ok().map(|event| event.data));
            match event {
                Some(paid) if paid.recipient != reward.recipient => warn!(
                    epoch, transaction = %hash,
                    "signer epoch {epoch}'s reward was paid to {}, whose earlier commitment took it over: {} MONKEY",
                    paid.recipient, format_ether(paid.amount)
                ),
                Some(paid) => info!(
                    epoch, transaction = %hash,
                    "signer epoch {epoch}'s reward is paid to {}: {} MONKEY", paid.recipient, format_ether(paid.amount)
                ),
                None => info!(epoch, transaction = %hash, "signer epoch {epoch}'s reward is settled"),
            }
            return Ok(Some(Reward { settle: None, ..reward.clone() }));
        }
        if observed.at.number < reward.struck_in || observed.time < reward.settles_at {
            return Ok(Some(reward.clone()));
        }
        // Paid by anyone, at a block not yet final: waited on.
        if self.paid(chain, observed.at, reward, epoch).await? {
            return Ok(Some(reward.clone()));
        }
        let input: Bytes = settleCall { epoch }.abi_encode().into();
        let from_to = (self.account.address, reward.fault_proof);
        if let Err(revert) = chain.simulate(from_to, input.clone(), SETTLE_GAS).await? {
            anyhow::bail!("the settlement would revert: {}", revert_reason(&revert));
        }
        let gas = gas_limit(chain, from_to, input.clone(), SETTLE_GAS, 0).await;
        let sent = self.sign(chain, observed.at, reward.fault_proof, input, gas).await?;
        let kept = Reward { settle: Some(sent.clone()), ..reward.clone() };
        self.epoch(epoch).reward = Some(kept.clone());
        self.save()?;
        match self.broadcast(chain, &sent).await {
            Ok(()) => info!(epoch, transaction = %sent.hash, "the reward's settlement is sent"),
            Err(e) => {
                let transaction = sent.hash;
                warn!(epoch, %transaction, "the reward's settlement is kept but no provider took it yet: {e:#}")
            }
        }
        Ok(Some(kept))
    }

    /// Whether `reward` of `epoch` is paid, voted at block `at`.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    async fn paid(&self, chain: &impl WatchChain, at: BlockRef, reward: &Reward, epoch: u64) -> anyhow::Result<bool> {
        let call = paidCall { epoch }.abi_encode().into();
        let out = chain.view(at, "watch_reward_paid", reward.fault_proof, call).await?;
        paidCall::abi_decode_returns(&out).context("decoding paid")
    }
}
