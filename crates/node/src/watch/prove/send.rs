//! The prover's transactions. Each is signed at the lowest nonce from the mined nonce a voted read gives that no kept
//! transaction holds, at the fees and over the gas estimate the providers agree on; kept with its proof's stage before
//! it is sent; sent to every provider; and waited for briefly, so a commitment's strike goes from the next block it can
//! reach. A kept transaction is never let go while its nonce is unused and it can land: it is sent again, the same
//! bytes, every `RESEND_AFTER`, and signed again at its nonce with fees an eighth higher, or the chain's where those
//! are higher, once it has waited `STUCK_AFTER`, never past what the account's balance can pay. One that has waited
//! that long behind a nonce no kept transaction holds, as a reorganisation that undid an earlier transaction leaves it,
//! can land only once that nonce is used, so the caller signs again from the stage the chain shows, filling the nonce.
//! Once the voted mined nonce shows its nonce used, the caller reads what it did from voted state; a receipt is only a
//! hint of its events.

use alloy::primitives::{Address, B256, Bytes, U256};
use anyhow::Context;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::custody::{BlockRef, Observed, Receipt};
use crate::watch::chain::WatchChain;
use crate::watch::prove::account::{Account, Gas, Sent};
use crate::watch::prove::artefact;
use crate::watch::prove::state::{Proof, Stage};
use crate::watch::prove::{FILL_GAS, LAND_EVERY, LAND_WAIT, Prover, RESEND_AFTER, STUCK_AFTER};

/// The dispute contract a proof's transactions go to: `FaultProof`, or `InputProof` for an input proof
/// (`prove::inputs`). Each keeps its own proof and reward of a signer epoch, and pages under its own name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Dispute {
    Fault,
    Inputs,
}

/// What became of a kept transaction.
pub(super) enum Kept {
    /// Its nonce is used, as the voted mined nonce at the agreed block shows, by one of its hashes or by another
    /// transaction; with the hash that landed and its receipt, as a majority of the providers show it, where they do.
    Used(Option<(B256, Receipt)>),
    /// Its nonce is unused, so it may still land.
    Waiting,
    /// It has waited `STUCK_AFTER` behind a nonce no kept transaction holds, so it can land only once that nonce is.
    Blocked,
}

impl Prover {
    /// Signs a call of `input` to `to` at the lowest nonce from the mined nonce voted at `at` that no kept transaction
    /// holds, with a fee cap of twice the agreed gas price plus the agreed priority fee and a gas limit of `gas`.
    /// Error cases:
    /// - the nonce has no quorum, or the providers do not agree on the fees
    pub(super) async fn sign(
        &self,
        chain: &impl WatchChain,
        at: BlockRef,
        to: Address,
        input: Bytes,
        gas: u64,
    ) -> anyhow::Result<Sent> {
        let mined = chain.mined_nonce(at, self.account.address).await?;
        let kept = self.proofs.kept_nonces();
        let nonce = (mined..).find(|nonce| !kept.contains(nonce)).unwrap_or(mined);
        let (price, priority) = chain.fees().await?;
        Ok(self.account.sign(nonce, Gas::at(price, priority, gas), to, input))
    }

    /// Keeps the proof of `epoch` at `stage`, whose transaction it names, and sends that transaction. A transaction
    /// every provider refuses stays kept, as a refusal that timed out may still have reached the chain: it is sent
    /// again as it waits.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`), or every provider refuses the transaction
    pub(super) async fn dispatch(&mut self, chain: &impl WatchChain, epoch: u64, stage: Stage) -> anyhow::Result<()> {
        let (Stage::Committing { sent } | Stage::Striking { sent }) = &stage else {
            anyhow::bail!("stage {stage:?} sends no transaction");
        };
        let sent = sent.clone();
        self.set_stage(epoch, stage)?;
        self.broadcast(chain, &sent).await
    }

    /// Sends the signed transaction `sent`, and reads the account's balance again at the next poll.
    /// Error cases:
    /// - every provider refuses it
    pub(super) async fn broadcast(&mut self, chain: &impl WatchChain, sent: &Sent) -> anyhow::Result<()> {
        self.balance_read = None;
        let now = Instant::now();
        self.sent_at.insert(sent.hash, (now, Some(now)));
        chain.send_raw(&sent.raw).await
    }

    /// Waits up to `LAND_WAIT` for a provider to show a receipt of `sent`: whether one did, a hint the caller confirms.
    /// Error cases:
    /// - no provider answers
    pub(super) async fn land(&self, chain: &impl WatchChain, sent: &Sent) -> anyhow::Result<bool> {
        let until = Instant::now() + LAND_WAIT;
        loop {
            if chain.receipt(sent.hash).await?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            tokio::time::sleep(LAND_EVERY).await;
        }
    }

    /// What became of `sent`, kept from an earlier poll, at the agreed block `now`'s. While its nonce is unused it is
    /// sent again every `RESEND_AFTER`; past `STUCK_AFTER` it is `Blocked` behind a nonce no kept transaction holds, or
    /// else signed again at its nonce with higher fees the account can pay, kept in its place by `replace`, and, when
    /// `pages` names a dispute contract, the epoch's proof to it pages as failed.
    /// Error cases:
    /// - the mined nonce has no quorum, or the progress cannot be kept
    pub(super) async fn pending(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
        sent: &Sent,
        pages: Option<Dispute>,
    ) -> anyhow::Result<Kept> {
        let mined = chain.mined_nonce(now.at, self.account.address).await?;
        if mined > sent.nonce {
            let mut receipt = None;
            for hash in sent.superseded.iter().chain([&sent.hash]) {
                // A receipt only names the events and the hash that landed; one no majority shows leaves them unnamed.
                if let Some(found) = chain.receipt(*hash).await.ok().flatten() {
                    receipt = Some((*hash, found));
                    break;
                }
            }
            return Ok(Kept::Used(receipt));
        }
        // One kept by an earlier run is sent again at once.
        let instant = Instant::now();
        let (first, last) = *self.sent_at.entry(sent.hash).or_insert((instant, None));
        if first.elapsed() >= STUCK_AFTER {
            let kept = self.proofs.kept_nonces();
            if (mined..sent.nonce).any(|nonce| !kept.contains(&nonce)) {
                self.sent_at.remove(&sent.hash);
                return Ok(Kept::Blocked);
            }
            let why = match self.replace(chain, now, epoch, sent).await? {
                Some(replaced) => format!(
                    "transaction {} has not landed after {:?}; it is signed again as {} with higher fees",
                    sent.hash,
                    first.elapsed(),
                    replaced.hash
                ),
                None => {
                    // Tried again after another `STUCK_AFTER`, the kept one sent again meanwhile.
                    self.sent_at.insert(sent.hash, (instant, last));
                    format!(
                        "transaction {} has not landed after {:?}, and the account cannot pay higher fees for it",
                        sent.hash,
                        first.elapsed()
                    )
                }
            };
            match pages {
                Some(Dispute::Fault) => self.fail(epoch, &why),
                Some(Dispute::Inputs) => self.fail_inputs(epoch, &why),
                None => warn!(epoch, transaction = %sent.hash, "{why}"),
            }
            return Ok(Kept::Waiting);
        }
        if last.is_none_or(|last| last.elapsed() >= RESEND_AFTER) {
            self.sent_at.insert(sent.hash, (first, Some(instant)));
            if let Err(e) = chain.send_raw(&sent.raw).await {
                debug!(epoch, transaction = %sent.hash, "sending the transaction again failed: {e:#}");
            }
        }
        Ok(Kept::Waiting)
    }

    /// Signs `sent` again at its nonce with fees an eighth higher, the least a provider takes as a replacement, or the
    /// chain's where those are higher, keeps it in `sent`'s place and sends it; none when the account's balance, voted
    /// at `now`, cannot pay its gas limit at that fee cap, so a top-up lets the kept one land.
    /// Error cases:
    /// - the fees or the balance cannot be read, or the progress cannot be kept
    async fn replace(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        epoch: u64,
        sent: &Sent,
    ) -> anyhow::Result<Option<Sent>> {
        let Some(replaced) = self.repriced(chain, now, sent).await? else { return Ok(None) };
        // The epoch's fault and input proofs and rewards, whichever holds the transaction.
        let fault = self
            .proofs
            .epochs
            .get_mut(&epoch)
            .map(|held| (held.proof.as_mut().map(|p| &mut p.stage), held.reward.as_mut()));
        let inputs = self
            .proofs
            .inputs
            .get_mut(&epoch)
            .map(|held| (held.proof.as_mut().map(|p| &mut p.stage), held.reward.as_mut()));
        for (stage, reward) in fault.into_iter().chain(inputs) {
            if let Some(Stage::Committing { sent: slot } | Stage::Striking { sent: slot }) = stage
                && slot.hash == sent.hash
            {
                *slot = replaced.clone();
            }
            if let Some(slot) = reward.and_then(|reward| reward.settle.as_mut())
                && slot.hash == sent.hash
            {
                *slot = replaced.clone();
            }
        }
        self.save()?;
        if let Err(e) = self.broadcast(chain, &replaced).await {
            debug!(epoch, transaction = %replaced.hash, "sending the replacement failed: {e:#}");
        }
        Ok(Some(replaced))
    }

    /// `sent` signed again at its nonce with fees an eighth higher, the least a provider takes as a replacement, or the
    /// chain's where those are higher; none when the account's balance, voted at `now`, cannot pay its gas limit at
    /// that fee cap.
    /// Error cases:
    /// - the fees or the balance cannot be read, or `sent` is not an EIP-1559 transaction
    async fn repriced(&self, chain: &impl WatchChain, now: &Observed, sent: &Sent) -> anyhow::Result<Option<Sent>> {
        let kept = Account::gas_of(sent)?;
        let (price, suggested) = chain.fees().await?;
        let current = Gas::at(price, suggested, kept.limit);
        let bump = |fee: u128| fee.saturating_add(fee / 8).saturating_add(1);
        let (max_fee, priority) = (current.max_fee.max(bump(kept.max_fee)), suggested.max(bump(kept.priority)));
        let balance = chain.balance(now.at, self.account.address).await?;
        if U256::from(max_fee).saturating_mul(U256::from(kept.limit)) > balance {
            return Ok(None);
        }
        Ok(Some(self.account.resign(sent, (max_fee, priority.min(max_fee)))?))
    }
}

impl Prover {
    /// The orphan that is a strike of `proof`, one a reorganisation left behind the commitment it followed, which may
    /// still land, or has.
    pub(super) fn orphaned_strike(&self, proof: &Proof) -> Option<Sent> {
        let strike = (proof.fault_proof, Bytes::from(artefact::strike_call(&proof.a, &proof.b, proof.recipient)));
        self.proofs.orphans.iter().find(|sent| Account::call_of(sent).is_some_and(|call| call == strike)).cloned()
    }

    /// Takes `sent` back from the orphans, for a stage that keeps it.
    pub(super) fn unorphan(&mut self, sent: &Sent) {
        self.proofs.orphans.retain(|kept| kept.hash != sent.hash);
    }

    /// Fills the lowest nonce below `nonce` that no kept transaction holds, if the mined nonce at the agreed block
    /// `now`'s leaves one, with a transfer of nothing to the account itself, kept as an orphan, so a transaction at
    /// `nonce` can land.
    /// Error cases:
    /// - the nonce, the fees or the transfer's gas estimate have no quorum, or the progress cannot be kept
    ///   (`ProgressUnsaved`)
    pub(super) async fn fill_below(
        &mut self,
        chain: &impl WatchChain,
        now: &Observed,
        nonce: u64,
    ) -> anyhow::Result<()> {
        let mined = chain.mined_nonce(now.at, self.account.address).await?;
        let kept = self.proofs.kept_nonces();
        if !(mined..nonce).any(|free| !kept.contains(&free)) {
            return Ok(());
        }
        let to = self.account.address;
        // A floor alone could be too little where a chain charges for its data besides, and a transfer refused for it
        // would hold the nonce: none is signed until the providers agree on an estimate.
        let estimate = chain.estimate_gas((to, to), Bytes::new()).await.context("estimating a transfer's gas")?;
        let gas = FILL_GAS.max(estimate.saturating_add(estimate / 4));
        let filler = self.sign(chain, now.at, to, Bytes::new(), gas).await?;
        self.orphan(&filler);
        self.save()?;
        let (transaction, nonce) = (filler.hash, filler.nonce);
        warn!(%transaction, nonce, "a nonce no kept transaction holds is filled with a transfer of nothing");
        if let Err(e) = self.broadcast(chain, &filler).await {
            debug!(%transaction, "sending the transfer that fills a nonce failed: {e:#}");
        }
        Ok(())
    }

    /// Keeps `sent`, whose work is done with or signed again, as an orphan: it holds its nonce, and is sent again,
    /// until the mined nonce passes it, as it may still land.
    pub(super) fn orphan(&mut self, sent: &Sent) {
        if !self.proofs.orphans.iter().any(|kept| kept.hash == sent.hash) {
            self.proofs.orphans.push(sent.clone());
        }
    }

    /// Lets each orphan whose nonce the voted mined nonce at the agreed block `now`'s has passed go, sends each other
    /// again every `RESEND_AFTER`, so one left behind a nonce that is filled lands, and signs one again at its nonce
    /// with higher fees the account can pay once it has waited `STUCK_AFTER`, as `replace` does a stage's.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(super) async fn sweep_orphans(&mut self, chain: &impl WatchChain, now: &Observed) -> anyhow::Result<()> {
        if self.proofs.orphans.is_empty() {
            return Ok(());
        }
        let mined = match chain.mined_nonce(now.at, self.account.address).await {
            Ok(mined) => mined,
            Err(e) => {
                debug!("the account's nonce could not be read for its orphaned transactions: {e:#}");
                return Ok(());
            }
        };
        let before = self.proofs.orphans.len();
        // A strike a proof under way will follow again stays until it does, whether or not it has landed.
        let followed: Vec<(Address, Bytes)> = self
            .proofs
            .epochs
            .values()
            .filter_map(|held| held.proof.as_ref())
            .filter(|proof| !matches!(proof.stage, Stage::Landed { .. }))
            .map(|proof| (proof.fault_proof, Bytes::from(artefact::strike_call(&proof.a, &proof.b, proof.recipient))))
            .collect();
        self.proofs
            .orphans
            .retain(|sent| sent.nonce >= mined || Account::call_of(sent).is_some_and(|call| followed.contains(&call)));
        if self.proofs.orphans.len() != before {
            self.save()?;
        }
        let instant = Instant::now();
        for sent in self.proofs.orphans.clone() {
            let (first, last) = *self.sent_at.entry(sent.hash).or_insert((instant, None));
            if first.elapsed() >= STUCK_AFTER {
                // One that waits too long may be priced below the chain's fees, and holds back every later nonce.
                match self.repriced(chain, now, &sent).await {
                    Ok(Some(replaced)) => {
                        if let Some(slot) = self.proofs.orphans.iter_mut().find(|kept| kept.hash == sent.hash) {
                            *slot = replaced.clone();
                        }
                        self.save()?;
                        let (transaction, replacement) = (sent.hash, replaced.hash);
                        warn!(%transaction, %replacement, "an orphaned transaction is signed again with higher fees");
                        if let Err(e) = self.broadcast(chain, &replaced).await {
                            debug!(%replacement, "sending the orphan's replacement failed: {e:#}");
                        }
                    }
                    Ok(None) => {
                        self.sent_at.insert(sent.hash, (instant, last));
                        let transaction = sent.hash;
                        warn!(%transaction, "an orphaned transaction waits, and the account cannot pay higher fees for it");
                    }
                    Err(e) => {
                        debug!(transaction = %sent.hash, "an orphaned transaction could not be signed again: {e:#}")
                    }
                }
                continue;
            }
            if last.is_none_or(|last| last.elapsed() >= RESEND_AFTER) {
                self.sent_at.insert(sent.hash, (first, Some(instant)));
                if let Err(e) = chain.send_raw(&sent.raw).await {
                    debug!(transaction = %sent.hash, "sending an orphaned transaction again failed: {e:#}");
                }
            }
        }
        Ok(())
    }
}

/// A call's gas limit: the providers' agreed estimate, a quarter more and `extra` on top, which carries a chain's own
/// charges such as an L1 data charge; at least `floor`, which is also the limit when the providers do not agree on one.
pub(super) async fn gas_limit(
    chain: &impl WatchChain,
    from_to: (Address, Address),
    data: Bytes,
    floor: u64,
    extra: u64,
) -> u64 {
    match chain.estimate_gas(from_to, data).await {
        Ok(estimate) => floor.max(estimate.saturating_add(estimate / 4).saturating_add(extra)),
        Err(e) => {
            debug!("the call's gas could not be estimated, so it takes {floor}: {e:#}");
            floor
        }
    }
}

/// Why a transaction that waited `STUCK_AFTER` behind a nonce no transaction holds is signed again.
pub(super) fn blocked(sent: &Sent) -> String {
    format!(
        "transaction {} waited behind nonce {} too long, below which a nonce no transaction holds, as a reorganisation \
         leaves it; it is signed again",
        sent.hash, sent.nonce
    )
}
