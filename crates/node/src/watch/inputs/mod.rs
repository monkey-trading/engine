//! The watcher's judgment of each checkpoint's input counters, with `input_proof` naming the deployment's `InputProof`.
//! A checkpoint the vault accepted is judged once the copy has passed its seq and holds the stored inputs digest there:
//! its counters, the digest's preimage, are the copy's, and each source the input proof resolves to a contract that
//! counts is read through the quorum at the poll's agreed block, as `rules` states. A checkpoint whose stored digest is
//! another is left to `watch_checkpoint_mismatch` and `watch_root_mismatch`, as no preimage of it is held. Each is
//! judged when first held and again once its block is final, and its posting settles only after that. What the store
//! keeps is captured again at every poll, so a replacement at the posting's seq and root with other fields is judged
//! afresh. A held posting's record is read again, in turn with the other records that wait, until one read happens at a
//! poll whose finalized block already includes the posting's own block. This holds whatever the root's verdict. The
//! final judgment reads only such a record. A posting whose digest the copy holds without the counters behind it pages
//! Warning `watch_inputs_unjudged` and does not settle.
//! Critical `watch_inputs_false` names each provable fault by its seq, signer epoch, source and kind, at every poll
//! until the finalized block shows nothing left to strike of the checkpoint (`settled`); the faults open are kept in
//! `inputs.json`, so a restart pages them again whatever its walk passes, and with `[prove]` each is proven
//! (`prove::inputs`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

use crate::custody::Observed;
use crate::watch::Watcher;
use crate::watch::chain::WatchChain;
use crate::watch::judge::Seen;
use crate::watch::reads::read_again;

pub(crate) mod abi;
mod reads;
pub(crate) mod rules;
#[cfg(test)]
mod tests;

pub(in crate::watch) use reads::{Refused, check, settled};
pub(crate) use rules::{Counted, InputFault};

const FILE: &str = "inputs.json";
/// How many checkpoints judged are held for each assignment, and how many assignments, for a fall's earlier checkpoint.
const SIGNED_HELD: usize = 16;
const ASSIGNMENTS_HELD: usize = 256;

/// The judgment's state.
pub(in crate::watch) struct Inputs {
    contract: Address,
    /// The allowed lag, in seconds.
    lag: u64,
    file: PathBuf,
    deployment: (u64, Address),
    /// The postings held, each with whether it has been judged at a block not yet final.
    held: BTreeMap<(u64, B256), (Counted, bool)>,
    /// The postings done with: judged once final, or never to be judged, as the copy holds another digest at their seq
    /// or the vault none, at a final block.
    done: BTreeSet<(u64, B256)>,
    /// The postings whose digest the copy holds without the counters behind it.
    unheld: BTreeSet<(u64, B256)>,
    /// The checkpoints held, by the signer epoch, turn and position they were signed under, by seq.
    signed: BTreeMap<(u64, u64, u16), BTreeMap<u64, Counted>>,
    /// The faults open, by identity.
    open: BTreeMap<B256, InputFault>,
    /// Why the last read of the input proof's sources failed, until a read succeeds.
    unread: Option<String>,
}

/// What `inputs.json` keeps.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    chain_id: u64,
    vault: Address,
    faults: Vec<InputFault>,
}

/// What a posting gives the judgment, as `capture` reads it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Capture {
    /// Held, to be judged.
    Held(Box<Counted>),
    /// Never judged: the vault holds nothing at its seq, or the copy holds another digest there.
    Skipped(&'static str),
    /// The copy holds the stored digest at its seq without the counters behind it, which the replica keeps beside every
    /// digest it holds: its counters cannot be judged.
    Unheld,
    /// Not yet: what the store keeps is unread, or the copy has not taken its digest there.
    Waiting,
}

/// What `posting` gives the judgment: what the store keeps at its seq, `stored`, against the digest and counters the
/// copy holds there.
pub(super) fn capture(
    (seq, root): (u64, B256),
    stored: Option<&crate::checkpoints::store::StoredCheckpoint>,
    held: (Option<B256>, Option<[engine_core::inputs::InputCounter; rules::SOURCES]>),
) -> Capture {
    let Some(stored) = stored else { return Capture::Waiting };
    if stored.signer.is_zero() {
        return Capture::Skipped("the vault holds no checkpoint at its seq");
    }
    let (Some(digest), counters) = held else { return Capture::Waiting };
    let inputs = B256::from(stored.inputs.0);
    if digest != inputs {
        return Capture::Skipped("the copy holds another inputs digest at its seq");
    }
    let Some(counters) = counters else { return Capture::Unheld };
    let (epoch, turn, position, stamp) = (stored.epoch, stored.turn, stored.position, stored.stamp);
    Capture::Held(Box::new(Counted { seq, root, epoch, turn, position, stamp, inputs, counters }))
}

impl Inputs {
    /// The judgment against the `InputProof` at `contract`, whose allowed lag is `lag` seconds, for the vault `vault`
    /// on chain `chain_id`, with the faults `dir` keeps open for that deployment.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(in crate::watch) fn open(
        dir: &Path,
        (chain_id, vault): (u64, Address),
        contract: Address,
        lag: u64,
    ) -> anyhow::Result<Self> {
        let file = dir.join(FILE);
        let kept: Option<Kept> = match std::fs::read(&file) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", file.display()))?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        let faults = kept.filter(|kept| (kept.chain_id, kept.vault) == (chain_id, vault)).map(|kept| kept.faults);
        let open = faults.unwrap_or_default().into_iter().map(|fault| (fault.id(), fault)).collect();
        info!(%contract, lag, "the watcher judges each checkpoint's input counters");
        Ok(Self {
            contract,
            lag,
            file,
            deployment: (chain_id, vault),
            held: BTreeMap::new(),
            done: BTreeSet::new(),
            unheld: BTreeSet::new(),
            signed: BTreeMap::new(),
            open,
            unread: None,
        })
    }

    /// The faults open, by seq and source.
    pub(in crate::watch) fn faults(&self) -> Vec<InputFault> {
        let mut faults: Vec<InputFault> = self.open.values().cloned().collect();
        faults.sort_by_key(|fault| (fault.checkpoint.seq, fault.source));
        faults
    }

    /// Returns why the input counters are not being judged, for the watcher's status, or none while they are. They are
    /// not judged while the last read of the input proof's sources failed.
    pub(in crate::watch) fn failing(&self) -> Option<String> {
        self.unread.clone()
    }

    /// Whether `posting` is held and not yet judged once final, or its counters cannot be judged, so its posting does
    /// not settle.
    pub(in crate::watch) fn pending(&self, posting: &(u64, B256)) -> bool {
        self.held.contains_key(posting) || self.unheld.contains(posting)
    }

    /// Holds `counted`, in place of a snapshot of the posting that differs, which is judged afresh; lets go of a
    /// posting that is no longer to be judged, marking it done with once `is_final`; or notes one whose counters cannot
    /// be judged.
    fn take(&mut self, posting: (u64, B256), captured: Capture, is_final: bool) {
        if !matches!(captured, Capture::Waiting | Capture::Unheld) {
            self.judged_again(posting);
        }
        match captured {
            Capture::Held(counted) => {
                let counted = *counted;
                if self.held.get(&posting).is_some_and(|(held, _)| *held == counted) {
                    return;
                }
                if let Some((replaced, _)) = self.held.remove(&posting) {
                    debug!(seq = posting.0, "a checkpoint is posted again with other fields, and is judged afresh");
                    self.unsign(&replaced);
                }
                let by = self.signed.entry(counted.assignment()).or_default();
                by.insert(counted.seq, counted.clone());
                while by.len() > SIGNED_HELD {
                    by.pop_first();
                }
                while self.signed.len() > ASSIGNMENTS_HELD {
                    self.signed.pop_first();
                }
                self.held.insert(posting, (counted, false));
            }
            Capture::Skipped(why) => {
                if let Some((replaced, _)) = self.held.remove(&posting) {
                    self.unsign(&replaced);
                }
                if is_final {
                    debug!(seq = posting.0, "a checkpoint's input counters are not judged: {why}");
                    self.done.insert(posting);
                }
            }
            Capture::Unheld => _ = self.unheld.insert(posting),
            Capture::Waiting => {}
        }
    }

    /// Ends `posting`'s `watch_inputs_unjudged` episode, if one is open: its counters are judged, or it is gone.
    fn judged_again(&mut self, (seq, root): (u64, B256)) {
        if self.unheld.remove(&(seq, root)) {
            info!(alert_resolved = "watch_inputs_unjudged", seq, posted_root = %root, "the posting is judged, or gone");
        }
    }

    /// Lets go of `counted` as the checkpoint held under its assignment at its seq, where it is that one.
    fn unsign(&mut self, counted: &Counted) {
        let assignment = counted.assignment();
        if let Some(by) = self.signed.get_mut(&assignment) {
            if by.get(&counted.seq) == Some(counted) {
                by.remove(&counted.seq);
            }
            if by.is_empty() {
                self.signed.remove(&assignment);
            }
        }
    }

    /// The checkpoint held before `counted` under its signer epoch, turn and position.
    fn earlier(&self, counted: &Counted) -> Option<&Counted> {
        self.signed.get(&counted.assignment())?.range(..counted.seq).next_back().map(|(_, earlier)| earlier)
    }

    /// Judges each posting held that has not been judged, or whose block `is_final` shows final, against the chain at
    /// the agreed block `observed`'s; a posting judged once final is done with. A read that fails leaves them to the
    /// next poll.
    async fn judge(&mut self, chain: &impl WatchChain, observed: &Observed, is_final: impl Fn(&(u64, B256)) -> bool) {
        let due: Vec<(u64, B256)> =
            self.held.iter().filter(|(posting, (_, judged))| !judged || is_final(posting)).map(|(p, _)| *p).collect();
        if due.is_empty() {
            return;
        }
        let counted: Vec<&Counted> = due.iter().filter_map(|posting| self.held.get(posting)).map(|(c, _)| c).collect();
        let sources = match reads::sources(chain, observed.at, self.contract, &counted).await {
            Ok(sources) => sources,
            Err(e) => {
                warn!("the sources the input proof resolves could not be read, so no counters are judged: {e:#}");
                self.unread = Some(format!("the input proof's sources could not be read: {e:#}"));
                return;
            }
        };
        self.unread = None;
        for posting in due {
            let Some((counted, _)) = self.held.get(&posting).cloned() else { continue };
            let found = rules::faults(&counted, self.earlier(&counted), &sources, self.lag);
            info!(
                inputs_judged = posting.0,
                final_block = is_final(&posting),
                vault = counted.counters[0].count,
                faults = found.len(),
                "a checkpoint's input counters are judged"
            );
            let ids: BTreeSet<B256> = found.iter().map(InputFault::id).collect();
            // A fault a judgment at a later block no longer finds, as a reorganisation of a source can leave it, ends.
            let gone: Vec<B256> = self
                .open
                .iter()
                .filter(|(id, fault)| (fault.checkpoint.seq, fault.checkpoint.root) == posting && !ids.contains(*id))
                .map(|(id, _)| *id)
                .collect();
            for id in gone {
                if let Some(fault) = self.open.remove(&id) {
                    resolved(&fault, "a judgment at a later block no longer finds it");
                }
            }
            for fault in found {
                self.open.entry(fault.id()).or_insert(fault);
            }
            if is_final(&posting) {
                self.held.remove(&posting);
                self.done.insert(posting);
            } else if let Some((_, judged)) = self.held.get_mut(&posting) {
                *judged = true;
            }
        }
    }

    /// Ends each fault whose checkpoint the finalized block, or with none the agreed block, of `observed` shows nothing
    /// left to strike of, and pages each other, and each posting whose counters cannot be judged.
    async fn page(&mut self, chain: &impl WatchChain, observed: &Observed) {
        for (seq, root) in &self.unheld {
            warn!(
                alert = "watch_inputs_unjudged", seq, posted_root = %root,
                "the copy holds checkpoint {seq}'s inputs digest but not the input counters behind it, so they cannot \
                 be judged, and its posting does not settle"
            );
        }
        let at = observed.finalized.unwrap_or(observed.at);
        let mut gone = Vec::new();
        for (id, fault) in &self.open {
            match settled(chain, at, self.deployment.1, &fault.checkpoint).await {
                Ok(true) => gone.push(*id),
                Ok(false) => {}
                Err(e) => debug!(seq = fault.checkpoint.seq, "whether a checkpoint is struck could not be read: {e:#}"),
            }
        }
        for id in gone {
            if let Some(fault) = self.open.remove(&id) {
                resolved(&fault, "the vault no longer holds the checkpoint, or its signer epoch is struck");
            }
        }
        for fault in self.faults() {
            let checkpoint = &fault.checkpoint;
            error!(
                alert = "watch_inputs_false",
                seq = checkpoint.seq,
                epoch = checkpoint.epoch,
                source = fault.source_name(),
                kind = fault.kind().name(),
                "the vault holds checkpoint {} of signer epoch {}, whose input counters the contracts contradict ({}): \
                 {}",
                checkpoint.seq,
                checkpoint.epoch,
                fault.kind().name(),
                fault.why
            );
        }
    }

    /// Keeps the faults open, whole or not at all.
    /// Error cases:
    /// - the file cannot be written, synced or renamed into place
    fn save(&self) -> anyhow::Result<()> {
        let (chain_id, vault) = self.deployment;
        let kept = Kept { chain_id, vault, faults: self.faults() };
        let temporary = self.file.with_extension("json.tmp");
        let mut file =
            std::fs::File::create(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec(&kept)?).context("writing the faults open")?;
        file.sync_all().context("syncing the faults open")?;
        std::fs::rename(&temporary, &self.file).with_context(|| format!("replacing {}", self.file.display()))?;
        if let Some(dir) = self.file.parent() {
            std::fs::File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the data directory")?;
        }
        Ok(())
    }
}

/// Ends `fault`'s `watch_inputs_false` episode, for `why`.
fn resolved(fault: &InputFault, why: &str) {
    let checkpoint = &fault.checkpoint;
    info!(
        alert_resolved = "watch_inputs_false",
        seq = checkpoint.seq,
        epoch = checkpoint.epoch,
        source = fault.source_name(),
        kind = fault.kind().name(),
        "{why}"
    );
}

impl<C: WatchChain> Watcher<'_, C> {
    /// One poll's judgment of the input counters, before the poll's other judgments let a posting settle: each posting
    /// the walk, the vault's latest or the open postings name that the copy holds is judged, the faults found paged,
    /// and those kept open saved.
    /// Error cases:
    /// - the faults open cannot be kept
    pub(super) async fn judge_inputs(&mut self, observed: &Observed) -> anyhow::Result<()> {
        let Self { inputs, following, scan, stored, stored_final, reread, open_postings, chain, .. } = self;
        let Some(inputs) = inputs.as_mut() else { return Ok(()) };
        let blocks: BTreeMap<(u64, B256), u64> =
            scan.events().iter().map(|event| ((event.seq, event.root), event.block)).collect();
        let mut postings: BTreeSet<(u64, B256)> = blocks.keys().copied().collect();
        postings.extend(observed.latest);
        postings.extend(open_postings.keys().copied());
        // A posting carried in the progress was final when it was kept; one seen only as the latest waits for its
        // block.
        let finalized = observed.finalized.map(|block| block.number);
        let is_final = |posting: &(u64, B256)| match blocks.get(posting) {
            Some(block) => finalized.is_some_and(|finalized| *block <= finalized),
            None => open_postings.get(posting) == Some(&Seen::Carried),
        };
        // A record of the store counts for a final judgment only if it was read at a poll whose finalized block already
        // held its posting's: one read earlier may be the record of a posting a reorganisation has since replaced at
        // the same seq and root. A posting carried in the progress was final when it was kept, so its record stands.
        let read_final = |posting: &(u64, B256)| match blocks.get(posting) {
            Some(block) => stored_final.get(posting).is_some_and(|read_at| block <= read_at),
            None => open_postings.get(posting) == Some(&Seen::Carried),
        };
        let mut read = BTreeSet::new();
        if let Some(follower) = following.follower() {
            let replica = follower.replica();
            for posting in &postings {
                if inputs.done.contains(posting) {
                    continue;
                }
                let at = (replica.inputs_at(posting.0), replica.counters_at(posting.0));
                let captured = capture(*posting, stored.get(posting), at);
                if matches!(captured, Capture::Held(_)) {
                    // Whatever its root's verdict, a posting held on a record not read final is read again.
                    if read_final(posting) {
                        read.insert(*posting);
                    } else {
                        read_again(reread, *posting);
                    }
                }
                inputs.take(*posting, captured, is_final(posting));
            }
        }
        let before: BTreeSet<B256> = inputs.open.keys().copied().collect();
        inputs.judge(&*chain, observed, |posting| is_final(posting) && read.contains(posting)).await;
        inputs.page(&*chain, observed).await;
        if scan.pass_done() {
            inputs.done.retain(|posting| postings.contains(posting));
            inputs.held.retain(|posting, _| postings.contains(posting));
            let gone: Vec<(u64, B256)> = inputs.unheld.difference(&postings).copied().collect();
            for posting in gone {
                inputs.judged_again(posting);
            }
        }
        if inputs.open.keys().copied().collect::<BTreeSet<_>>() != before {
            inputs.save()?;
        }
        Ok(())
    }
}
