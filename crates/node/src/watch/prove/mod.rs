//! A watcher that proves what it finds (`[prove]`): two signed artefacts of one signer epoch that cannot both be
//! true, among those it holds, go on chain to `FaultProof.strike`, which strikes the epoch, and the reward a proof
//! claims is collected to the configured recipient. The artefacts it holds are the copy's checkpoint entries and seals,
//! the signed heads the stream carried and `LogHeads` took, and the checkpoints the vault accepted, in the signed forms
//! their posting transactions carried, both halves checked as `FaultProof` checks them (`posted`). Each poll gathers
//! the artefacts at every seq a page or a kept head names (`gather`) and takes the best pair that proves a conflict
//! there: one that can pay, both its artefacts carrying both halves and one naming a turn, before one that only
//! strikes.
//!
//! A pair that pays is committed first (`FaultProof.commit`, under a commitment computed here that names neither
//! artefact). The strike goes once a voted read shows the commitment in an agreed block and a later transaction reads a
//! later `block.number` than the commitment's, so a copy of it commits too late to take its reward; a pair that only
//! strikes, as one holding a seal does, is struck at once. What each transaction did is read through the quorum once
//! the voted mined nonce shows its nonce used, never from one provider's receipt (`outcome`); a landed strike's proof
//! is kept until its block is final, and sent again if a reorganisation undid it or its claim. A pair whose strike
//! would revert is set aside and taken again later. An epoch already struck by an earlier proof is proven again only
//! by a pair that can claim a reward no proof has claimed, and a pair is passed over for good only once that proof is
//! final.
//! Each transaction is kept before it is sent (`state`, `send`), and a restart finds it on the chain or sends the same
//! bytes again. Critical `watch_proof_submitted` names each strike that lands, Critical `watch_proof_failed` a proof
//! that would revert, cannot be sent or does not land, and Warning `watch_balance_low` a submitting account below its
//! minimum balance. A failure to keep the progress stops the watcher. With `input_proof`, the input judgment's faults
//! go to `InputProof` beside these, on the same account and progress (`inputs`).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use tokio::time::Instant;
use tracing::{debug, error, info};

use crate::custody::Observed;
use crate::watch::chain::WatchChain;
use crate::watch::config::ProveSection;
use crate::watch::prove::account::Account;
use crate::watch::prove::artefact::{Signed, commitCall, pair_id, pays, revert_reason};
use crate::watch::prove::outcome::Earlier;
use crate::watch::prove::posted::{Deployment, Pair, Signers};
use crate::watch::prove::send::Dispute;
use crate::watch::prove::state::{Aside, Epoch, Proof, Proofs, ProofsFile, Stage};

pub(crate) mod account;
pub(crate) mod artefact;
mod consider;
pub(crate) mod copy;
mod gather;
mod inputs;
mod intake;
pub(in crate::watch) use gather::deployment_keys;
mod outcome;
pub(crate) mod posted;
mod reward;
mod search;
mod send;
pub(crate) mod state;
#[cfg(test)]
mod tests;
mod v2;

/// A strike's least gas limit: two ML-DSA verifications of about 1.6M gas each, the strike, the slash and the promotion
/// a strike that pauses asks for, which `FaultProof` keeps `PROMOTION_GAS` (6M) for, and room for a chain's own charge,
/// such as Arbitrum's L1 data charge, which it takes from the limit, when the providers agree on no estimate. Over an
/// estimate, the charge comes on top (`send::gas_limit`). Unused gas is not paid for.
const STRIKE_GAS: u64 = 18_000_000;
/// The gas `FaultProof.strike` keeps for the promotion a strike that pauses asks for, beyond what an estimate sees: its
/// `PROMOTION_GAS`, which the proof scenario reads from the deployed contract to hold this to.
pub(super) const PROMOTION_GAS: u64 = 6_000_000;
/// A commitment's and a settlement's least gas limit, well above what each takes.
const COMMIT_GAS: u64 = 200_000;
/// The least gas a transfer of nothing that fills a nonce takes.
const FILL_GAS: u64 = 21_000;
const SETTLE_GAS: u64 = 300_000;
/// How long a poll waits for a transaction it sent to land before it goes on, so a commitment's strike goes from the
/// next block it can reach rather than the next poll.
const LAND_WAIT: Duration = Duration::from_secs(20);
/// How often a poll asks for a receipt while it waits.
const LAND_EVERY: Duration = Duration::from_millis(250);
/// How long after it was sent a transaction that has not landed is sent again, after how long it is signed again at
/// its nonce with higher fees, and pages.
const RESEND_AFTER: Duration = Duration::from_secs(30);
const STUCK_AFTER: Duration = Duration::from_secs(300);
/// How long a proof, or a pair, that failed waits before it is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// How many pairs set aside are kept for each signer epoch.
const ASIDE_HELD: usize = 16;
/// How often the submitting account's balance is read while it is not low, besides after each transaction.
const BALANCE_EVERY: Duration = Duration::from_secs(300);

/// The proving watcher's state.
pub(crate) struct Prover {
    fault_proof: Address,
    recipient: Address,
    min_balance: U256,
    deployment: Deployment,
    /// The blocks a log read covers, and the first block a search for a posting goes back to.
    range: u64,
    start_block: u64,
    account: Account,
    file: ProofsFile,
    proofs: Proofs,
    signers: Signers,
    /// The signed forms of the postings read so far, by seq and root, each with the hash of the block a read of its
    /// event named, none for one a search found, and the pair it verified under; and the postings whose form could not
    /// be read, with when to try again and how far back the search for their block has gone.
    posted: BTreeMap<(u64, B256), (Signed, Option<B256>, Pair)>,
    unreadable: BTreeMap<(u64, B256), search::Search>,
    /// The signed forms of the posted heads read so far, by epoch, seq and link, with the pair each verified under, and
    /// the search for the newest one.
    heads: BTreeMap<(u64, u64, B256), (Signed, Pair)>,
    head_search: Option<((u64, u64, B256), search::Search)>,
    /// What the copy holds at each seq read so far.
    copy: BTreeMap<u64, Vec<Signed>>,
    /// The kept heads' epochs and seqs still to judge, each until it is judged against the copy.
    waiting: BTreeSet<(u64, u64)>,
    /// The epochs whose `watch_proof_failed` episode may be open, with when their proof is tried again; and the pairs
    /// whose strike would revert, with when each may be taken again.
    failing: BTreeMap<u64, Instant>,
    failed_pairs: BTreeMap<B256, Instant>,
    /// When each transaction kept was first and last sent by this run, and since when each strike whose nonce is used
    /// has waited for a receipt.
    sent_at: BTreeMap<B256, (Instant, Option<Instant>)>,
    consumed: BTreeMap<B256, Instant>,
    /// When each epoch's reward, whose settlement failed, is tried again.
    settle_after: BTreeMap<(Dispute, u64), Instant>,
    /// What a final block showed an earlier proof left each epoch, which never changes.
    settled: BTreeMap<u64, consider::Settled>,
    /// When the balance was last read, and whether `watch_balance_low` may be open: so at a start, until a read finds
    /// the balance, as an earlier run may have left the episode open.
    balance_read: Option<Instant>,
    low: bool,
    /// The balance that the last successful read found, and when, none before one.
    balance: Option<(U256, Instant)>,
    /// The input proofs, with `input_proof` naming an `InputProof` (`inputs`).
    inputs: Option<inputs::Running>,
}

/// The progress could not be kept: the watcher stops rather than send a transaction it has not kept.
#[derive(Debug)]
struct ProgressUnsaved(String);

impl std::fmt::Display for ProgressUnsaved {
    /// What failed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the proofs' progress cannot be kept: {}", self.0)
    }
}

impl std::error::Error for ProgressUnsaved {}

impl Prover {
    /// The prover `cfg` sets up for the vault `vault` on chain `chain_id`, whose `LogHeads` is `log_heads`, whose log
    /// reads cover `range` blocks from `start_block`, with the progress `dir` holds, refusing a key file whose account
    /// is `refused`, a key of the deployment's.
    /// Error cases:
    /// - the key file cannot be read or holds no key, its account is a key of the deployment's, or the progress cannot
    ///   be read, was kept for another chain or vault, or keeps transactions another account signed
    pub(crate) fn open(
        cfg: &ProveSection,
        (chain_id, vault, log_heads): (u64, Address, Address),
        (range, start_block): (u64, u64),
        dir: &std::path::Path,
        refused: &[Address],
    ) -> anyhow::Result<Self> {
        let account = Account::load(&cfg.key_file, chain_id).context("prove.key_file")?;
        anyhow::ensure!(
            !refused.contains(&account.address),
            "prove.key_file holds {}, a key of the deployment's: the watcher submits from an account of its own",
            account.address
        );
        let file = ProofsFile::in_dir(dir);
        let mut proofs = file.load()?.unwrap_or(Proofs { chain_id, vault, ..Proofs::default() });
        anyhow::ensure!(
            (proofs.chain_id, proofs.vault) == (chain_id, vault),
            "{} was kept for vault {} on chain {}, which may still owe it rewards: move it aside to watch vault \
             {vault}",
            file.path().display(),
            proofs.vault,
            proofs.chain_id
        );
        // A transaction another account signed lands or not by that account's nonces, which this one cannot follow.
        if let Some(signed_by) = proofs.account.filter(|signed_by| *signed_by != account.address) {
            anyhow::ensure!(
                proofs.kept_nonces().is_empty(),
                "{} keeps transactions {signed_by} signed, which may still land: restore that account's key file to \
                 prove with them, or move the file aside",
                file.path().display()
            );
        }
        proofs.account = Some(account.address);
        let store = crate::checkpoints::store::address(engine_core::types::AccountId(vault.0.0));
        info!(account = %account.address, recipient = %cfg.recipient, "the watcher proves what it finds");
        // A strike's page an earlier run queued may have been lost to a crash: sent again until the strike is final.
        for (epoch, proof) in proofs.epochs.iter().filter_map(|(epoch, held)| Some((epoch, held.proof.as_ref()?))) {
            let paged = match &proof.stage {
                Stage::Landed { paged, .. } => *paged,
                _ => proof.restruck,
            };
            if let Some(transaction) = paged {
                error!(
                    alert = "watch_proof_submitted", epoch, seq = proof.seq, %transaction,
                    "the watcher proved that signer epoch {epoch}'s key signed two histories at seq {}; an earlier run \
                     paged this strike, which is not final yet",
                    proof.seq
                );
            }
        }
        for (epoch, aside) in proofs.aside.iter().flat_map(|(epoch, kept)| kept.iter().map(move |aside| (epoch, aside)))
        {
            if let Some(transaction) = aside.paged {
                error!(
                    alert = "watch_proof_submitted", epoch, seq = aside.seq, %transaction,
                    "the watcher proved that signer epoch {epoch}'s key signed two histories at seq {}; an earlier run \
                     paged this strike, which claimed nothing and is to be sent once more",
                    aside.seq
                );
            }
        }
        Ok(Self {
            fault_proof: cfg.fault_proof,
            recipient: cfg.recipient,
            min_balance: cfg.min_balance,
            deployment: Deployment { chain_id, vault, store, log_heads },
            range: range.max(1),
            start_block,
            account,
            file,
            proofs,
            signers: Signers::default(),
            posted: BTreeMap::new(),
            unreadable: BTreeMap::new(),
            heads: BTreeMap::new(),
            head_search: None,
            copy: BTreeMap::new(),
            waiting: BTreeSet::new(),
            failing: BTreeMap::new(),
            failed_pairs: BTreeMap::new(),
            sent_at: BTreeMap::new(),
            consumed: BTreeMap::new(),
            settle_after: BTreeMap::new(),
            settled: BTreeMap::new(),
            balance_read: None,
            low: true,
            balance: None,
            inputs: None,
        })
    }

    /// Moves each proof under way, and each reward owed, on by what the chain shows at `observed`, or at the newer
    /// agreed block an earlier epoch's proof read, so a transaction that landed meanwhile counts in every later nonce;
    /// a proof that failed waits out its `RETRY_AFTER`, and its reward does not.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    pub(crate) async fn advance(&mut self, chain: &impl WatchChain, observed: &Observed) -> anyhow::Result<()> {
        let mut now = *observed;
        self.sweep_orphans(chain, &now).await?;
        let epochs: Vec<u64> = self.proofs.epochs.keys().copied().collect();
        for epoch in epochs {
            let backing_off = self.failing.get(&epoch).is_some_and(|retry| Instant::now() < *retry);
            if !backing_off && let Err(e) = self.advance_proof(chain, &mut now, epoch).await {
                if e.is::<ProgressUnsaved>() {
                    return Err(e);
                }
                self.fail(epoch, &format!("{e:#}"));
            }
            self.advance_reward(chain, &now, epoch).await?;
        }
        Ok(())
    }

    /// Moves the proof of `epoch` on, as far as the chain lets it this poll, from the agreed block `now`'s, which it
    /// moves on to each newer one it reads.
    /// Error cases:
    /// - a read or send it needs fails, a commitment does not commit, a strike does not strike, or a transaction waited
    ///   behind a nonce no transaction holds; the proof stays where the chain shows it
    async fn advance_proof(&mut self, chain: &impl WatchChain, now: &mut Observed, epoch: u64) -> anyhow::Result<()> {
        loop {
            let Some(proof) = self.proofs.epochs.get(&epoch).and_then(|held| held.proof.clone()) else { return Ok(()) };
            match &proof.stage {
                Stage::Planned => {
                    let Some(commitment) = proof.commitment else {
                        return self.strike(chain, now, epoch, &proof).await;
                    };
                    // A commitment already on the chain, as a pair set aside and taken again has, is not sent again.
                    if self.committed(chain, now, epoch).await? {
                        continue;
                    }
                    let input: Bytes = commitCall { commitment }.abi_encode().into();
                    let from_to = (self.account.address, proof.fault_proof);
                    let gas = send::gas_limit(chain, from_to, input.clone(), COMMIT_GAS, 0).await;
                    let sent = self.sign(chain, now.at, proof.fault_proof, input, gas).await?;
                    self.dispatch(chain, epoch, Stage::Committing { sent: sent.clone() }).await?;
                    info!(epoch, transaction = %sent.hash, "the proof's commitment is sent");
                    if !self.land(chain, &sent).await? {
                        return Ok(());
                    }
                    *now = self.observe(chain, *now).await;
                    if !self.committed(chain, now, epoch).await? {
                        return Ok(());
                    }
                }
                Stage::Committing { sent } => {
                    match self.pending(chain, now, epoch, sent, Some(Dispute::Fault)).await? {
                        send::Kept::Waiting => return Ok(()),
                        send::Kept::Used(_) => {
                            if !self.committed(chain, now, epoch).await? {
                                // The block that used its nonce holds no commitment: it reverted, or another transaction
                                // took the nonce. It is signed again after `RETRY_AFTER`.
                                self.set_stage(epoch, Stage::Planned)?;
                                anyhow::bail!(
                                    "the commitment's transaction {} used its nonce but committed nothing",
                                    sent.hash
                                );
                            }
                        }
                        send::Kept::Blocked => {
                            self.orphan(sent);
                            self.set_stage(epoch, Stage::Planned)?;
                            anyhow::bail!("{}", send::blocked(sent));
                        }
                    }
                }
                Stage::Committed => {
                    // A reorganisation may have undone the commitment since it was read: the pair is revealed only
                    // over a commitment the agreed block holds, and committed again otherwise.
                    if proof.commitment.is_some() && !self.committed(chain, now, epoch).await? {
                        self.set_stage(epoch, Stage::Planned)?;
                        continue;
                    }
                    let Some(proof) = self.proofs.epochs.get(&epoch).and_then(|held| held.proof.clone()) else {
                        return Ok(());
                    };
                    // A strike of this proof that a reorganisation left behind its commitment may land behind the new
                    // one: it is followed, not signed again, once every nonce below it is held, as a commitment another
                    // account sent leaves the account's own nonce unused.
                    if let Some(earlier) = self.orphaned_strike(&proof) {
                        self.fill_below(chain, now, earlier.nonce).await?;
                        self.unorphan(&earlier);
                        info!(epoch, transaction = %earlier.hash, "the proof's earlier strike is followed again");
                        self.set_stage(epoch, Stage::Striking { sent: earlier })?;
                        continue;
                    }
                    return self.strike(chain, now, epoch, &proof).await;
                }
                Stage::Striking { sent } => {
                    return match self.pending(chain, now, epoch, sent, Some(Dispute::Fault)).await? {
                        send::Kept::Waiting => Ok(()),
                        send::Kept::Used(receipt) => {
                            self.landed(chain, *now, epoch, &proof, sent, receipt.as_ref()).await
                        }
                        send::Kept::Blocked => {
                            // A reorganisation may have undone the commitment the strike follows: signed again from the
                            // stage the chain shows, the lower nonce is filled.
                            self.orphan(sent);
                            if !self.committed(chain, now, epoch).await? {
                                self.set_stage(epoch, Stage::Planned)?;
                            }
                            anyhow::bail!("{}", send::blocked(sent))
                        }
                    };
                }
                Stage::Landed { block, .. } => return self.hold_until_final(chain, now, epoch, *block).await,
            }
        }
    }

    /// Simulates the strike of `proof` and, unless it reverts, sends it and waits a little for it to land. A paying
    /// pair's strike goes only once a voted read has found its commitment in an agreed block and a transaction mined
    /// after that block reads a later `block.number` than the commitment's, which `FaultProof` pays only for: on
    /// Arbitrum, where it is the Ethereum block's number, a dozen seconds on.
    /// Error cases:
    /// - the simulation reverts, or the strike cannot be sent or does not strike
    async fn strike(
        &mut self,
        chain: &impl WatchChain,
        now: &mut Observed,
        epoch: u64,
        proof: &Proof,
    ) -> anyhow::Result<()> {
        if proof.commitment.is_some() {
            let Some(committed) = proof.committed else { return Ok(()) };
            let next = chain.next_block_number(now.at).await?;
            if next <= committed {
                debug!(
                    epoch,
                    committed, next, "the strike waits until the chain's block number passes the commitment's"
                );
                return Ok(());
            }
        }
        let input: Bytes = artefact::strike_call(&proof.a, &proof.b, proof.recipient).into();
        let from_to = (self.account.address, proof.fault_proof);
        let simulated = chain.simulate(from_to, input.clone(), STRIKE_GAS).await?;
        if let Err(revert) = simulated {
            let paying = (pays(&proof.a, &proof.b), proof.fault_proof);
            if let Earlier::Final(why) = self.earlier(chain, now, epoch, paying).await? {
                info!(epoch, "the strike would revert, after an earlier proof: {why}");
                self.resolve(epoch, &format!("nothing is left to prove: {why}"));
                return self.drop_proof(epoch);
            }
            self.set_aside(epoch, proof)?;
            anyhow::bail!("the strike would revert: {}", revert_reason(&revert));
        }
        let gas = send::gas_limit(chain, from_to, input.clone(), STRIKE_GAS, PROMOTION_GAS).await;
        let sent = self.sign(chain, now.at, proof.fault_proof, input, gas).await?;
        self.dispatch(chain, epoch, Stage::Striking { sent: sent.clone() }).await?;
        info!(epoch, transaction = %sent.hash, "the strike is sent");
        if self.land(chain, &sent).await? {
            *now = self.observe(chain, *now).await;
            if let send::Kept::Used(receipt) = self.pending(chain, now, epoch, &sent, Some(Dispute::Fault)).await? {
                self.landed(chain, *now, epoch, proof, &sent, receipt.as_ref()).await?;
            }
        }
        Ok(())
    }

    /// A newer agreed block than `now`'s, read again, or `now` while the read fails.
    async fn observe(&self, chain: &impl WatchChain, now: Observed) -> Observed {
        match chain.observe().await {
            Ok(observed) if observed.at.number >= now.at.number => observed,
            Ok(_) => now,
            Err(e) => {
                debug!("the chain could not be read again: {e:#}");
                now
            }
        }
    }

    /// Pages `watch_proof_failed` for `epoch`, and tries again after `RETRY_AFTER`.
    fn fail(&mut self, epoch: u64, why: &str) {
        error!(alert = "watch_proof_failed", epoch, "the watcher's proof of signer epoch {epoch} failed: {why}");
        self.failing.insert(epoch, Instant::now() + RETRY_AFTER);
    }

    /// Ends `epoch`'s `watch_proof_failed` episode, which this run or an earlier one may have opened. The searches for
    /// postings whose signed form could not be read, which paged under `epoch`, end with it.
    fn resolve(&mut self, epoch: u64, why: &str) {
        self.failing.remove(&epoch);
        self.unreadable.retain(|_, search| search.paged_under() != Some(epoch));
        info!(alert_resolved = "watch_proof_failed", epoch, "{why}");
    }

    /// Puts the proof of `epoch` at `stage` and keeps it.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    fn set_stage(&mut self, epoch: u64, stage: Stage) -> anyhow::Result<()> {
        if let Some(proof) = self.proofs.epochs.get_mut(&epoch).and_then(|held| held.proof.as_mut()) {
            proof.stage = stage;
        }
        self.save()
    }

    /// Lets the proof of `epoch` go, an earlier proof, or a revert, having left it nothing to do now.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    fn drop_proof(&mut self, epoch: u64) -> anyhow::Result<()> {
        if let Some(held) = self.proofs.epochs.get_mut(&epoch) {
            held.proof = None;
        }
        self.save()
    }

    /// Sets the proof of `epoch`, whose strike would revert or reverted, aside: another pair of the epoch may be taken
    /// meanwhile, and its own again after `RETRY_AFTER`, as the revert may not last.
    /// Error cases:
    /// - the progress cannot be kept (`ProgressUnsaved`)
    fn set_aside(&mut self, epoch: u64, proof: &Proof) -> anyhow::Result<()> {
        let id = pair_id(&proof.a, &proof.b);
        self.failed_pairs.insert(id, Instant::now() + RETRY_AFTER);
        let aside = self.proofs.aside.entry(epoch).or_default();
        if !aside.iter().any(|kept| pair_id(&kept.a, &kept.b) == id) {
            // At the bound a pair kept stays: a new one that pays takes the place of one that pays nothing, if there is
            // one, and is otherwise left to the caches that gave it.
            let full = aside.len() >= ASIDE_HELD;
            let replaced = (full && pays(&proof.a, &proof.b))
                .then(|| aside.iter().position(|kept| !pays(&kept.a, &kept.b)))
                .flatten();
            if let Some(at) = replaced {
                aside.remove(at);
            }
            if !full || replaced.is_some() {
                let paged = proof.restruck;
                aside.push(Aside { seq: proof.seq, a: proof.a.clone(), b: proof.b.clone(), paged });
            }
        }
        if let Some(held) = self.proofs.epochs.get_mut(&epoch) {
            held.tried.remove(&id);
            held.proof = None;
        }
        self.save()
    }

    /// Keeps the progress.
    /// Error cases:
    /// - the file cannot be written (`ProgressUnsaved`)
    fn save(&self) -> anyhow::Result<()> {
        self.file.save(&self.proofs).map_err(|e| anyhow::Error::new(ProgressUnsaved(format!("{e:#}"))))
    }

    /// The epoch's proofs, made when first asked for.
    fn epoch(&mut self, epoch: u64) -> &mut Epoch {
        self.proofs.epochs.entry(epoch).or_default()
    }
}
