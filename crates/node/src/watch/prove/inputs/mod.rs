//! The proving watcher's input proofs, with `input_proof` naming the deployment's `InputProof`. Every checkpoint the
//! vault accepts inside its challenge window is kept with the contract (`keep`), so a committed proof still reads its
//! checkpoints once another strike has refused them. Each fault the input judgment finds (`watch::inputs`) becomes its
//! signer epoch's input proof, one at a time, as a pair becomes its epoch's fault proof. A proof that can pay, of a
//! checkpoint that names a turn, is committed under a commitment computed here (`InputFault::commitment`) only once a
//! voted read shows the checkpoints it reads kept, and proven from a later block than the commitment's; one whose
//! checkpoints a strike refused before they were kept is let go. One that cannot pay is proven at once. What each
//! transaction did is read through the quorum: a proof landed once nothing is left to strike of its checkpoint
//! (`watch::inputs::settled`), or once the epoch's reward is the recipient's. A landed proof is kept until its block is
//! final and sent again if a reorganisation undid it, a proof that would revert is set aside and taken again after
//! `RETRY_AFTER`, and its reward is settled as a fault proof's is (`reward`). The pages are the fault proofs',
//! `watch_proof_submitted` and `watch_proof_failed`, with `contract = "InputProof"`.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256, Bytes};
use alloy::sol_types::SolCall;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::custody::Observed;
use crate::watch::Watcher;
use crate::watch::chain::WatchChain;
use crate::watch::inputs::InputFault;
use crate::watch::prove::artefact::commitCall;
use crate::watch::prove::send::{self, Dispute, Kept};
use crate::watch::prove::state::{InputsProof, Stage};
use crate::watch::prove::{COMMIT_GAS, PROMOTION_GAS, ProgressUnsaved, Prover, RETRY_AFTER};

mod keep;
mod outcome;
#[cfg(test)]
mod tests;

/// A proof's gas past the promotion's: the reads of two checkpoints and a source, the strike, the slash, and room for a
/// chain's own charge. A proof is simulated and signed at no less than this and the `PROMOTION_GAS` a strike that
/// pauses the vault keeps for its promotion, the floor when the providers agree on no estimate; over an estimate, the
/// promotion's comes on top (`send::gas_limit`).
const PROVE_GAS: u64 = 3_000_000;
const PROVE_LEAST: u64 = PROVE_GAS + PROMOTION_GAS;
/// A keep's least gas limit, and what each checkpoint it keeps adds: a read of the store's record and a slot written.
const KEEP_GAS: u64 = 100_000;
const KEEP_GAS_EACH: u64 = 60_000;
/// The most checkpoints one keep names; the rest go at the next poll.
const KEEP_MOST: usize = 64;
/// The contract's name, as the pages give it.
const CONTRACT: &str = "InputProof";

/// What the input proofs hold for this run.
pub(super) struct Running {
    pub(super) contract: Address,
    /// The postings kept, or sent to be.
    kept: BTreeSet<(u64, B256)>,
    /// The epochs whose `watch_proof_failed` episode may be open, with when their proof is tried again; the faults
    /// whose proof would revert, with when each may be taken again; and when each epoch's proof last sent a keep of its
    /// own checkpoints.
    failing: BTreeMap<u64, Instant>,
    failed: BTreeMap<B256, Instant>,
    keeping: BTreeMap<u64, Instant>,
}

impl Running {
    /// Returns an epoch whose input proof's `watch_proof_failed` episode may be open, if there is one.
    pub(in crate::watch::prove) fn failing_epoch(&self) -> Option<u64> {
        self.failing.keys().next().copied()
    }

    /// The input proofs to `contract`.
    pub(super) fn new(contract: Address) -> Self {
        Self {
            contract,
            kept: BTreeSet::new(),
            failing: BTreeMap::new(),
            failed: BTreeMap::new(),
            keeping: BTreeMap::new(),
        }
    }
}

impl<C: WatchChain> Watcher<'_, C> {
    /// One poll's input proofs, after its fault proofs: each new posting kept, each fault open taken as its epoch's
    /// proof where none is under way, and every proof and reward moved on.
    /// Error cases:
    /// - the proofs' progress cannot be kept
    pub(in crate::watch) async fn prove_inputs(&mut self, observed: &Observed) -> anyhow::Result<()> {
        let Self { prover, inputs, chain, scan, .. } = self;
        let (Some(prover), Some(inputs)) = (prover.as_mut(), inputs.as_ref()) else { return Ok(()) };
        if prover.inputs.is_none() {
            return Ok(());
        }
        let mut postings: BTreeSet<(u64, B256)> = scan.events().iter().map(|event| (event.seq, event.root)).collect();
        postings.extend(observed.latest);
        prover.keep_postings(&*chain, observed, &postings, scan.pass_done()).await?;
        prover.consider_inputs(&*chain, observed, inputs.faults()).await?;
        prover.advance_inputs(&*chain, observed).await
    }
}

impl Prover {
    /// The prover, proving the input judgment's faults to `contract` as well, where one is named. The pages of input
    /// proofs an earlier run paged that are not final yet are sent again, a landed one's and one's whose claim is tried
    /// again alike, as an alert queued before a crash may be lost.
    pub(crate) fn with_inputs(mut self, contract: Option<Address>) -> Self {
        let Some(contract) = contract else { return self };
        for (epoch, proof) in self.proofs.inputs.iter().filter_map(|(epoch, held)| Some((epoch, held.proof.as_ref()?)))
        {
            let paged = match &proof.stage {
                Stage::Landed { paged, .. } => *paged,
                _ => proof.restruck,
            };
            if let Some(transaction) = paged {
                let (seq, source, kind) =
                    (proof.fault.checkpoint.seq, proof.fault.source_name(), proof.fault.kind().name());
                error!(
                    alert = "watch_proof_submitted", contract = CONTRACT, epoch, seq, source, kind, %transaction,
                    "the watcher proved checkpoint {seq} of signer epoch {epoch} wrong about the {source} source \
                     ({kind}); an earlier run paged this proof, which is not final yet"
                );
            }
        }
        info!(%contract, "the watcher proves the input faults it finds");
        self.inputs = Some(Running::new(contract));
        self
    }

    /// Takes each of `faults` as its signer epoch's input proof where none is under way and its reward is not owed, it
    /// has not been tried, it has not failed within `RETRY_AFTER`, and no earlier proof leaves it nothing to do; the
    /// first such fault of each epoch, in seq order.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(super) async fn consider_inputs(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        mut faults: Vec<InputFault>,
    ) -> anyhow::Result<()> {
        let Some(running) = self.inputs.as_mut() else { return Ok(()) };
        let now = Instant::now();
        running.failed.retain(|_, until| now < *until);
        faults.sort_by_key(|fault| (fault.checkpoint.epoch, fault.checkpoint.seq, fault.source));
        for fault in faults {
            let (epoch, id) = (fault.checkpoint.epoch, fault.id());
            let held = self.proofs.inputs.get(&epoch);
            let busy = held.is_some_and(|held| held.proof.is_some() || held.reward.is_some());
            let tried = held.is_some_and(|held| held.tried.contains(&id));
            let failed = self.inputs.as_ref().is_some_and(|running| running.failed.contains_key(&id));
            if busy || tried || failed {
                continue;
            }
            match self.inputs_earlier(chain, observed, &fault).await {
                Ok(outcome::Earlier::Nothing) => {}
                Ok(outcome::Earlier::Final(why)) => {
                    info!(epoch, seq = fault.checkpoint.seq, "an input fault the watcher holds is not proven: {why}");
                    self.proofs.inputs.entry(epoch).or_default().tried.insert(id);
                    self.save()?;
                    continue;
                }
                Ok(outcome::Earlier::Pending) => continue,
                Err(e) => {
                    warn!(epoch, "whether an input fault is left to prove could not be read: {e:#}");
                    continue;
                }
            }
            let contract = self.inputs.as_ref().expect("the input proofs run").contract;
            let commitment = fault.checkpoint.pays().then(|| fault.commitment(self.recipient));
            info!(
                epoch,
                seq = fault.checkpoint.seq,
                source = fault.source_name(),
                kind = fault.kind().name(),
                paying = commitment.is_some(),
                "a checkpoint's input counters are provably false: proving them"
            );
            let proof = InputsProof {
                fault,
                recipient: self.recipient,
                input_proof: contract,
                commitment,
                committed: None,
                stage: Stage::Planned,
                restruck: None,
            };
            let held = self.proofs.inputs.entry(epoch).or_default();
            held.tried.insert(id);
            held.proof = Some(proof);
            self.save()?;
        }
        Ok(())
    }

    /// Moves each input proof under way, and each input reward owed, on by what the chain shows at `observed`, or at a
    /// newer agreed block an earlier proof read; a proof that failed waits out its `RETRY_AFTER`.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(super) async fn advance_inputs(&mut self, chain: &impl WatchChain, observed: &Observed) -> anyhow::Result<()> {
        if self.inputs.is_none() {
            return Ok(());
        }
        let mut now = *observed;
        let epochs: Vec<u64> = self.proofs.inputs.keys().copied().collect();
        for epoch in epochs {
            let backing_off = self
                .inputs
                .as_ref()
                .and_then(|running| running.failing.get(&epoch))
                .is_some_and(|retry| Instant::now() < *retry);
            if !backing_off && let Err(e) = self.advance_input_proof(chain, &mut now, epoch).await {
                if e.is::<ProgressUnsaved>() {
                    return Err(e);
                }
                self.fail_inputs(epoch, &format!("{e:#}"));
            }
            self.advance_reward_of(chain, &now, epoch, Dispute::Inputs).await?;
        }
        Ok(())
    }

    /// Moves the input proof of `epoch` on as far as the chain lets it this poll, from the agreed block `now`'s, which
    /// it moves on to each newer one it reads.
    /// Error cases:
    /// - a read or send it needs fails, a commitment does not commit, a proof does not land, or a transaction waited
    ///   behind a nonce no transaction holds; the proof stays where the chain shows it
    async fn advance_input_proof(
        &mut self,
        chain: &impl WatchChain,
        now: &mut Observed,
        epoch: u64,
    ) -> anyhow::Result<()> {
        loop {
            let Some(proof) = self.proofs.inputs.get(&epoch).and_then(|held| held.proof.clone()) else { return Ok(()) };
            match &proof.stage {
                Stage::Planned => {
                    let Some(commitment) = proof.commitment else {
                        return self.prove_input(chain, now, epoch, &proof).await;
                    };
                    if self.input_committed(chain, now, epoch).await? {
                        continue;
                    }
                    // Committed only once the checkpoints it reads are kept, so a strike that refuses them first leaves
                    // them to the proof. One a strike refused before they were kept can be kept no more.
                    if !self.inputs_kept(chain, now, epoch, &proof).await? {
                        if let outcome::Earlier::Final(why) = self.inputs_earlier(chain, now, &proof.fault).await? {
                            info!(epoch, "the input proof's checkpoints can no longer be kept: {why}");
                            self.resolve_inputs(epoch, &format!("nothing is left to prove: {why}"));
                            return self.drop_input_proof(epoch);
                        }
                        return Ok(());
                    }
                    let input: Bytes = commitCall { commitment }.abi_encode().into();
                    let from_to = (self.account.address, proof.input_proof);
                    let gas = send::gas_limit(chain, from_to, input.clone(), COMMIT_GAS, 0).await;
                    let sent = self.sign(chain, now.at, proof.input_proof, input, gas).await?;
                    self.dispatch_input(chain, epoch, Stage::Committing { sent: sent.clone() }).await?;
                    info!(epoch, transaction = %sent.hash, "the input proof's commitment is sent");
                    if !self.land(chain, &sent).await? {
                        return Ok(());
                    }
                    *now = self.observe(chain, *now).await;
                    if !self.input_committed(chain, now, epoch).await? {
                        return Ok(());
                    }
                }
                Stage::Committing { sent } => match self.pending(chain, now, epoch, sent, Some(Dispute::Inputs)).await?
                {
                    Kept::Waiting => return Ok(()),
                    Kept::Used(_) => {
                        if !self.input_committed(chain, now, epoch).await? {
                            self.set_input_stage(epoch, Stage::Planned)?;
                            anyhow::bail!(
                                "the commitment's transaction {} used its nonce but committed nothing",
                                sent.hash
                            );
                        }
                    }
                    Kept::Blocked => {
                        self.orphan(sent);
                        self.set_input_stage(epoch, Stage::Planned)?;
                        anyhow::bail!("{}", send::blocked(sent));
                    }
                },
                Stage::Committed => {
                    if proof.commitment.is_some() && !self.input_committed(chain, now, epoch).await? {
                        self.set_input_stage(epoch, Stage::Planned)?;
                        continue;
                    }
                    return self.prove_input(chain, now, epoch, &proof).await;
                }
                Stage::Striking { sent } => {
                    return match self.pending(chain, now, epoch, sent, Some(Dispute::Inputs)).await? {
                        Kept::Waiting => Ok(()),
                        Kept::Used(receipt) => {
                            self.input_landed(chain, *now, epoch, &proof, sent, receipt.as_ref()).await
                        }
                        Kept::Blocked => {
                            self.orphan(sent);
                            if !self.input_committed(chain, now, epoch).await? {
                                self.set_input_stage(epoch, Stage::Planned)?;
                            }
                            anyhow::bail!("{}", send::blocked(sent))
                        }
                    };
                }
                Stage::Landed { block, .. } => return self.hold_input_until_final(chain, now, epoch, *block).await,
            }
        }
    }

    /// Simulates the proof and, unless it reverts, sends it and waits a little for it to land. A paying proof goes only
    /// once a voted read has found its commitment and a transaction mined after that block reads a later
    /// `block.number`, which `InputProof` pays only for.
    /// Error cases:
    /// - the simulation reverts, or the proof cannot be sent or does not land
    async fn prove_input(
        &mut self,
        chain: &impl WatchChain,
        now: &mut Observed,
        epoch: u64,
        proof: &InputsProof,
    ) -> anyhow::Result<()> {
        if proof.commitment.is_some() {
            let Some(committed) = proof.committed else { return Ok(()) };
            if chain.next_block_number(now.at).await? <= committed {
                debug!(
                    epoch,
                    committed, "the input proof waits until the chain's block number passes the commitment's"
                );
                return Ok(());
            }
        }
        let input: Bytes = proof.fault.call(proof.recipient).into();
        let from_to = (self.account.address, proof.input_proof);
        if let Err(revert) = chain.simulate(from_to, input.clone(), PROVE_LEAST).await? {
            // The simulation ran at the latest block: what an earlier proof left is read at the newest agreed one.
            *now = self.observe(chain, *now).await;
            if let outcome::Earlier::Final(why) = self.inputs_earlier(chain, now, &proof.fault).await? {
                info!(epoch, "the input proof would revert, after an earlier proof: {why}");
                self.resolve_inputs(epoch, &format!("nothing is left to prove: {why}"));
                return self.drop_input_proof(epoch);
            }
            self.set_input_aside(epoch)?;
            anyhow::bail!("the input proof would revert: {}", crate::watch::inputs::abi::revert_reason(&revert));
        }
        let gas = send::gas_limit(chain, from_to, input.clone(), PROVE_LEAST, PROMOTION_GAS).await;
        let sent = self.sign(chain, now.at, proof.input_proof, input, gas).await?;
        self.dispatch_input(chain, epoch, Stage::Striking { sent: sent.clone() }).await?;
        info!(epoch, transaction = %sent.hash, "the input proof is sent");
        if self.land(chain, &sent).await? {
            *now = self.observe(chain, *now).await;
            if let Kept::Used(receipt) = self.pending(chain, now, epoch, &sent, Some(Dispute::Inputs)).await? {
                self.input_landed(chain, *now, epoch, proof, &sent, receipt.as_ref()).await?;
            }
        }
        Ok(())
    }

    /// Keeps the input proof of `epoch` at `stage`, whose transaction it names, and sends that transaction.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`), or every provider refuses the transaction
    async fn dispatch_input(&mut self, chain: &impl WatchChain, epoch: u64, stage: Stage) -> anyhow::Result<()> {
        let (Stage::Committing { sent } | Stage::Striking { sent }) = &stage else {
            anyhow::bail!("stage {stage:?} sends no transaction");
        };
        let sent = sent.clone();
        self.set_input_stage(epoch, stage)?;
        self.broadcast(chain, &sent).await
    }

    /// Puts the input proof of `epoch` at `stage` and keeps it.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    fn set_input_stage(&mut self, epoch: u64, stage: Stage) -> anyhow::Result<()> {
        if let Some(proof) = self.proofs.inputs.get_mut(&epoch).and_then(|held| held.proof.as_mut()) {
            proof.stage = stage;
        }
        self.save()
    }

    /// Lets the input proof of `epoch` go.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    fn drop_input_proof(&mut self, epoch: u64) -> anyhow::Result<()> {
        if let Some(held) = self.proofs.inputs.get_mut(&epoch) {
            held.proof = None;
        }
        self.save()
    }

    /// Sets the input proof of `epoch`, which would revert or reverted, aside: its fault is taken again after
    /// `RETRY_AFTER`, as the revert may not last, and another fault of the epoch may be taken meanwhile.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    fn set_input_aside(&mut self, epoch: u64) -> anyhow::Result<()> {
        let Some(held) = self.proofs.inputs.get_mut(&epoch) else { return Ok(()) };
        if let Some(proof) = held.proof.take() {
            let id = proof.fault.id();
            held.tried.remove(&id);
            if let Some(running) = self.inputs.as_mut() {
                running.failed.insert(id, Instant::now() + RETRY_AFTER);
            }
        }
        self.save()
    }

    /// Pages `watch_proof_failed` for `epoch`'s input proof, and tries it again after `RETRY_AFTER`.
    pub(super) fn fail_inputs(&mut self, epoch: u64, why: &str) {
        error!(
            alert = "watch_proof_failed",
            contract = CONTRACT,
            epoch,
            "the watcher's input proof of signer epoch {epoch} failed: {why}"
        );
        if let Some(running) = self.inputs.as_mut() {
            running.failing.insert(epoch, Instant::now() + RETRY_AFTER);
        }
    }

    /// Ends the `watch_proof_failed` episode of `epoch`'s input proof, which this run or an earlier one may have
    /// opened.
    fn resolve_inputs(&mut self, epoch: u64, why: &str) {
        if let Some(running) = self.inputs.as_mut() {
            running.failing.remove(&epoch);
        }
        info!(alert_resolved = "watch_proof_failed", contract = CONTRACT, epoch, "{why}");
    }
}
