//! What a poll proves: the artefacts the watcher holds at each seq a page, a kept head or a kept v2 answer or frame
//! names, gathered by signer epoch and seq for the prover to judge. A client's v2 answers and frames are taken as
//! `intake` says, a few a poll, and the stream's chain points are held in memory as they arrive; what memory holds at a
//! seq is kept once an artefact there names another history. A posted checkpoint that differs from the copy is taken in
//! its signed form, with the copy's checkpoint entry and seal at its seq and the heads kept there; so is a head
//! `LogHeads` holds that the copy does not. Each head kept, those read at a start included, is judged at once against
//! the others at its seq and the postings read there, and, where the copy holds another link or a checkpoint entry
//! there, against the copy. A seq stays scheduled until the prover is done with it and the copy has read past it.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256};
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;
use tracing::{debug, error, info, warn};

use crate::custody::{BlockRef, Observed};
use crate::log_heads::SignedHead;
use crate::standby::Follower;
use crate::watch::Watcher;
use crate::watch::chain::{Scan, WatchChain};
use crate::watch::check::Judged;
use crate::watch::judge::Open;
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::{Signed, Source, pairs};
use crate::watch::prove::posted::{self, Place};
use crate::watch::prove::search::Search;
use crate::watch::prove::state::Locator;

// The vault's registry and the operator it names, as `contracts/src/` declares them.
sol! {
    function registry() external view returns (address);
    struct Operator { address candidate; address adminKey; bytes32 adminPqKeyId; bytes32 release; uint64 since; }
    function operatorInEffect() external view returns (Operator memory);
}

/// Why a posting's signed form cannot be read when its transaction is found or searched for in vain.
const UNREADABLE: &str = "no transaction, nor a call a provider's trace shows, calls the checkpoint store's \
                          postCheckpoint with it, signed with both halves of its epoch's key";
/// How many posted checkpoints' and heads' signed forms are held, and how many kept heads wait to be judged.
const POSTED_HELD: usize = 256;
const HEADS_HELD: usize = 256;
const WAITING_HELD: usize = 4_096;

impl<C: WatchChain> Watcher<'_, C> {
    /// One poll's proving, after its judgment: the account's balance, the newest posted head kept, each conflict among
    /// the artefacts held at the seqs the poll names taken as its epoch's proof, and every proof moved on.
    /// Error cases:
    /// - the proofs' progress cannot be kept
    pub(in crate::watch) async fn prove(&mut self, observed: &Observed) -> anyhow::Result<()> {
        self.latest = Some(*observed);
        let Self { prover, chain, heads, answers, frames, client, following, open, scan, cfg, stored, .. } = self;
        let fresh = [heads.take_fresh(), answers.take_fresh(), frames.take_fresh()];
        let Some(prover) = prover.as_mut() else { return Ok(()) };
        for fresh in fresh {
            prover.wait_for(fresh);
        }
        prover.evict_stale(chain, observed).await;
        let follower: Option<&Follower> = following.follower().map(|follower| &*follower);
        // The client's file is read on only once what it gave is written, so its place never passes an answer a
        // restart would lose.
        if let Some(client) = client.as_mut().filter(|_| !answers.writing()) {
            let stores = (&mut *answers, &mut *frames, &*heads);
            prover.take_client_lines((chain, observed), client, stores, follower).await;
            prover.wait_for(answers.take_fresh());
            prover.wait_for(frames.take_fresh());
        }
        prover.check_balance(chain, observed).await;
        if let Some(v2) = prover.keep_posted_head(chain, observed).await {
            heads.keep(v2);
            prover.wait_for(heads.take_fresh());
        }
        // Whether the copy has read past `seq`, so that a checkpoint entry there is in it.
        let passed =
            |seq: u64| follower.and_then(|follower| follower.replica().last_seq()).is_some_and(|tip| tip > seq);
        let mut at: BTreeMap<(u64, u64), Vec<Signed>> = BTreeMap::new();
        let mut against_copy = BTreeSet::new();
        for alert in open.iter() {
            let found = match alert {
                // A posting whose commands the copy cannot get may still conflict with a head held at its seq.
                Open::Differs(Judged::Checkpoint(seq, root))
                | Open::Fields(Judged::Checkpoint(seq, root), _)
                | Open::Missing(Judged::Checkpoint(seq, root)) => {
                    let hint = stored.get(&(*seq, *root)).map_or(observed.epoch, |kept| kept.epoch);
                    prover.posting(chain, observed, scan, ((*seq, *root), hint)).await?
                }
                Open::Differs(Judged::Head(seq, link)) => {
                    prover.heads.get(&(observed.epoch, *seq, *link)).map(|(form, _)| form.clone())
                }
                _ => None,
            };
            if let Some(form) = found {
                against_copy.insert((form.epoch, form.seq));
                at.entry((form.epoch, form.seq)).or_default().push(form);
            }
        }
        // A kept head is judged against the others at its seq at once, as two heads need no commands to conflict, and
        // against the copy once the copy holds another history there.
        for (epoch, seq) in prover.waiting.clone() {
            let named = heads.at(epoch, seq).iter().map(|head| head.head.head.link);
            let v2 = answers.at(epoch, seq).iter().chain(frames.at(epoch, seq));
            let named: Vec<B256> = named.chain(v2.filter_map(|signed| signed.prefix)).collect();
            if follower.is_some_and(|follower| differs_from_copy(follower, &named, seq)) {
                against_copy.insert((epoch, seq));
            }
            let held = at.entry((epoch, seq)).or_default();
            // A posting at a seq the copy has not reached is judged against the heads there at once: the judge
            // compares it with the copy only once the copy passes it.
            let reached = follower.and_then(|follower| follower.replica().last_seq()).is_some_and(|tip| tip >= seq);
            if !reached {
                for event in scan.events().iter().filter(|event| event.seq == seq) {
                    let hint = stored.get(&(event.seq, event.root)).map_or(epoch, |kept| kept.epoch);
                    let form = prover.posting(chain, observed, scan, ((event.seq, event.root), hint)).await?;
                    held.extend(form.filter(|form| form.epoch == epoch));
                }
            }
        }
        // A pair set aside is judged again from what was kept of it, whatever the caches still hold.
        for key in prover.aside_seqs() {
            at.entry(key).or_default();
        }
        let copy_dir = cfg.data_dir.join("copy");
        for ((epoch, seq), mut artefacts) in at {
            artefacts.extend(heads.at(epoch, seq).iter().filter_map(|head| Signed::head_v2(head, Source::Kept).ok()));
            artefacts.extend(answers.at(epoch, seq).iter().chain(frames.at(epoch, seq)).cloned());
            artefacts.extend(prover.held_at(epoch, seq));
            artefacts.extend(prover.aside_at(epoch, seq));
            // A read of the copy that failed leaves the seq scheduled, as its records there are judged once read.
            let mut read = true;
            if let Some(follower) = follower.filter(|_| against_copy.contains(&(epoch, seq))) {
                match prover.copy_at(&copy_dir, follower, seq) {
                    Some(held) => artefacts.extend(held.into_iter().filter(|a| a.epoch == epoch)),
                    None => read = false,
                }
            }
            let artefacts = unique(artefacts);
            // What is held in memory alone at a seq where two histories meet is evidence of the conflict, and is kept.
            if pairs(&artefacts).next().is_some() {
                for held in frames.at(epoch, seq) {
                    answers.keep(held.clone());
                }
            }
            // The seq stays scheduled until the copy has read past it, so the copy's records there are judged too.
            if prover.consider(chain, observed, (epoch, seq), &artefacts).await? && passed(seq) && read {
                prover.waiting.remove(&(epoch, seq));
            }
        }
        prover.copy.retain(|seq, _| against_copy.iter().any(|(_, held)| held == seq));
        prover.advance(chain, observed).await
    }
}

impl Prover {
    /// Schedules the kept heads at `keys` to be judged, letting the oldest go past `WAITING_HELD`.
    fn wait_for(&mut self, keys: BTreeSet<(u64, u64)>) {
        self.waiting.extend(keys);
        while self.waiting.len() > WAITING_HELD {
            self.waiting.pop_first();
        }
    }

    /// The signed form of `posting`, read from its transaction the first time: in the block a read of its event named,
    /// which is kept, or else by a search back through the chain's blocks. While it cannot be read, its epoch,
    /// `hint`, pages `watch_proof_failed` once a `RETRY_AFTER`, after each failed read of the block or each search that
    /// reached the vault's first block, and holds back no proof of the epoch under way.
    /// Error cases:
    /// - the progress cannot be kept
    pub(super) async fn posting(
        &mut self,
        chain: &impl WatchChain,
        observed: &Observed,
        scan: &Scan,
        ((seq, root), hint): ((u64, B256), u64),
    ) -> anyhow::Result<Option<Signed>> {
        let posting = (seq, root);
        let event = scan.events().iter().find(|event| (event.seq, event.root) == posting);
        if let Some((form, read_in, _)) = self.posted.get(&posting) {
            // A form read in a block a reorganisation has since replaced, or found by a search before the walk read its
            // event, is read again from the block the event names.
            if event.is_none_or(|event| *read_in == Some(event.block_hash)) {
                return Ok(Some(form.clone()));
            }
            self.posted.remove(&posting);
        }
        if let Some(event) = event
            && self.proofs.locator(posting).is_none_or(|kept| kept.block_hash != event.block_hash)
        {
            self.proofs.locators.retain(|kept| (kept.seq, kept.root) != posting);
            self.proofs.locators.push(Locator { seq, root, block: event.block, block_hash: event.block_hash });
            self.save()?;
        }
        let (deployment, start, range) = (self.deployment, self.start_block, self.range);
        let located = self.proofs.locator(posting);
        let search = self.unreadable.entry(posting).or_insert_with(Search::new);
        let places: Vec<Place> = match located {
            // The block a read of its event named, tried once a `RETRY_AFTER`.
            Some(locator) => search.due().then_some(Place::Block(locator.block_hash)).into_iter().collect(),
            // A search that read back to the vault's first block starts again from the latest after `RETRY_AFTER`.
            None => {
                let windows = search.windows(observed.at.number, start, range);
                windows.into_iter().map(|(from, to)| Place::Blocks(from, to)).collect()
            }
        };
        if places.is_empty() {
            return Ok(None);
        }
        let mut failure = None;
        for place in places {
            match posted::checkpoint(chain, deployment, posting, place, (observed, &mut self.signers)).await {
                Ok(Some((form, pair))) => {
                    info!(seq, "a posted checkpoint's signed form is read from its transaction");
                    if self.unreadable.remove(&posting).is_some_and(|search| search.has_paged()) {
                        info!(
                            alert_resolved = "watch_proof_failed",
                            epoch = hint,
                            "checkpoint {seq}'s signed form is read"
                        );
                    }
                    let read_in = match place {
                        Place::Block(hash) => Some(hash),
                        Place::Blocks(..) => None,
                    };
                    self.posted.insert(posting, (form.clone(), read_in, pair));
                    while self.posted.len() > POSTED_HELD {
                        self.posted.pop_first();
                    }
                    return Ok(Some(form));
                }
                Ok(None) => {}
                Err(e) => {
                    if let (Place::Blocks(_, top), Some(search)) = (place, self.unreadable.get_mut(&posting)) {
                        search.resume(top);
                    }
                    failure = Some(format!("{e:#}"));
                    break;
                }
            }
        }
        let searching = self.unreadable.get(&posting).is_some_and(|search| !search.finished());
        if failure.is_none() && located.is_none() && searching {
            debug!(seq, "the search for a posted checkpoint's transaction goes on");
            return Ok(None);
        }
        let why = failure.unwrap_or_else(|| UNREADABLE.to_owned());
        // Paged under its epoch alone, as the proof's own failures are, so whatever ends the epoch's episode ends it.
        if self.unreadable.get_mut(&posting).is_some_and(Search::page_due) {
            error!(
                alert = "watch_proof_failed",
                epoch = hint,
                "the watcher cannot prove signer epoch {hint} with checkpoint {seq}, whose signed form cannot be read: \
                 {why}"
            );
        }
        Ok(None)
    }

    /// Reads the signed form of the newest head `LogHeads` holds at `observed`, once it is new, from its transaction,
    /// searching back from the agreed block once, both its halves checked under the vault's signer of its epoch, and
    /// holds it: the v2 head, to keep with the stream's, when it is one. A head no pass finds, as one forged with the
    /// ECDSA key alone, is searched for no more.
    async fn keep_posted_head(&mut self, chain: &impl WatchChain, observed: &Observed) -> Option<SignedHead> {
        let (seq, link) = observed.head?;
        let head = (observed.epoch, seq, link);
        if self.heads.contains_key(&head) {
            return None;
        }
        if self.head_search.as_ref().is_none_or(|(held, _)| *held != head) {
            self.head_search = Some((head, Search::new()));
        }
        let (deployment, start, range) = (self.deployment, self.start_block, self.range);
        let search = &mut self.head_search.as_mut()?.1;
        if search.finished() {
            return None;
        }
        for (from, to) in search.windows(observed.at.number, start, range) {
            match posted::head(chain, deployment, head, (from, to), (observed, &mut self.signers)).await {
                Ok(Some(posted)) => {
                    self.head_search = None;
                    self.heads.insert(head, (posted.signed, posted.pair));
                    while self.heads.len() > HEADS_HELD {
                        self.heads.pop_first();
                    }
                    return posted.v2;
                }
                Ok(None) => {}
                Err(e) => {
                    debug!(seq, epoch = observed.epoch, "the posted head's transaction could not be read: {e:#}");
                    search.resume(to);
                    return None;
                }
            }
        }
        if search.finished() {
            debug!(seq, epoch = observed.epoch, "no transaction posted the newest head with both halves of its key");
        }
        None
    }

    /// The posted checkpoints and heads held of signer epoch `epoch` at `seq`, in their signed forms.
    pub(super) fn held_at(&self, epoch: u64, seq: u64) -> Vec<Signed> {
        let postings =
            self.posted.values().map(|(form, ..)| form).filter(|form| form.epoch == epoch && form.seq == seq);
        let heads = self.heads.iter().filter(|((e, s, _), _)| (*e, *s) == (epoch, seq)).map(|(_, (form, _))| form);
        postings.chain(heads).cloned().collect()
    }

    /// Lets go each posted form held that verified under another pair than its epoch's on the chain, as a
    /// reorganisation can begin an epoch with another pair until its block is final, so the posting under the pair that
    /// stands is read instead. The pair is read at the finalized block of `observed`, and kept, once the epoch has begun
    /// there, else at its agreed block. A pair that cannot be read leaves the forms of its epoch held.
    pub(super) async fn evict_stale(&mut self, chain: &impl WatchChain, observed: &Observed) {
        let epochs: BTreeSet<u64> = self
            .posted
            .values()
            .map(|(form, _, pair)| (form.epoch, *pair))
            .chain(self.heads.iter().map(|((epoch, ..), (_, pair))| (*epoch, *pair)))
            .filter(|(epoch, pair)| self.signers.final_pair(*epoch) != Some(*pair))
            .map(|(epoch, _)| epoch)
            .collect();
        let vault = self.deployment.vault;
        let finalized = observed.finalized.map(|at| Observed { at, finalized: Some(at), ..*observed });
        for epoch in epochs {
            let read = match finalized {
                Some(finalized) => match self.signers.pair(chain, &finalized, vault, epoch).await {
                    Ok(pair) if self.signers.final_pair(epoch).is_some() => Ok(pair),
                    _ => self.signers.pair(chain, observed, vault, epoch).await,
                },
                None => self.signers.pair(chain, observed, vault, epoch).await,
            };
            let pair = match read {
                Ok(pair) => pair,
                Err(e) => {
                    debug!(epoch, "the pair of an epoch whose posted forms are held could not be read: {e:#}");
                    continue;
                }
            };
            let before = self.posted.len() + self.heads.len();
            self.posted.retain(|_, (form, _, held)| form.epoch != epoch || *held == pair);
            self.heads.retain(|(held_epoch, ..), (_, held)| *held_epoch != epoch || *held == pair);
            if self.posted.len() + self.heads.len() != before {
                info!(epoch, "posted forms that verified under another pair of their epoch are read again");
            }
        }
    }

    /// What the copy holds at `seq`, read from its segments once the copy has reached it, and kept once the copy has
    /// read past it, when a checkpoint entry at the seq can no longer arrive; nothing before; none while it cannot be
    /// read. A rebuilt link at the seq arrives later, after the commands since its seq, beside an entry there or not.
    /// A rebuild in a later signer epoch can log another link at the same seq. A read kept from before the replica's
    /// newest link at the seq is read again.
    fn copy_at(&mut self, dir: &std::path::Path, follower: &Follower, seq: u64) -> Option<Vec<Signed>> {
        let linked = follower.replica().rebuilt_link(seq).cloned();
        if let Some((held, read_linked)) = self.copy.get(&seq) {
            if *read_linked == linked {
                return Some(held.clone());
            }
            self.copy.remove(&seq);
        }
        let Some(tip) = follower.replica().last_seq().filter(|tip| *tip >= seq) else { return Some(Vec::new()) };
        match tokio::task::block_in_place(|| crate::watch::prove::copy::at_seq(dir, seq)) {
            Ok(held) => {
                if tip > seq {
                    self.copy.insert(seq, (held.clone(), linked));
                }
                Some(held)
            }
            Err(e) => {
                warn!(seq, "the copy could not be read at a seq a proof needs: {e:#}");
                None
            }
        }
    }
}

/// Whether the copy may hold another history than `named`, the prefixes the heads and v2 answers and frames kept at
/// `seq` name: another link at the seq where it retains one, or else a checkpoint entry there, whose prefix they are
/// then compared with.
fn differs_from_copy(follower: &Follower, named: &[B256], seq: u64) -> bool {
    match follower.replica().link_at(seq) {
        Some(held) => named.iter().any(|link| *link != held.link),
        None => follower.replica().checkpoint_at(seq).is_some(),
    }
}

/// `artefacts` with each artefact once, whatever source it came from.
fn unique(artefacts: Vec<Signed>) -> Vec<Signed> {
    let mut unique: Vec<Signed> = Vec::new();
    for artefact in artefacts {
        let same = |held: &Signed| {
            (held.kind, &held.fields, &held.signature, &held.pq_signature)
                == (artefact.kind, &artefact.fields, &artefact.signature, &artefact.pq_signature)
        };
        if !unique.iter().any(same) {
            unique.push(artefact);
        }
    }
    unique
}

/// The keys of the deployment's that a watcher's submitting account must not be, at the agreed block `at`: every
/// signer the vault has recorded, `signers`, and the admin key of the operator the vault's registry names, if it names
/// one.
/// Error cases:
/// - no quorum on a read
pub(in crate::watch) async fn deployment_keys(
    chain: &impl WatchChain,
    at: BlockRef,
    vault: Address,
    signers: &BTreeSet<AccountId>,
) -> anyhow::Result<Vec<Address>> {
    let mut keys: Vec<Address> = signers.iter().map(|signer| Address::from(signer.0)).collect();
    let out = chain.view(at, "watch_vault_registry", vault, registryCall {}.abi_encode().into()).await?;
    let registry = registryCall::abi_decode_returns(&out)?;
    if !registry.is_zero() {
        let out = chain.view(at, "watch_operator", registry, operatorInEffectCall {}.abi_encode().into()).await?;
        keys.push(operatorInEffectCall::abi_decode_returns(&out)?.adminKey);
    }
    Ok(keys)
}
