//! `engine replay --custody-config`'s check of the log's ML-DSA halves against the vault's signer epochs:
//! each v2 checkpoint entry, and each typed payout, under the PQ key id the vault records for the epoch that
//! signs it (`signerPqAtEpoch`), with the key `--pq-key` names for the `--signer` and each key a `signer` entry
//! of the log carries, which the id, its keccak-256, binds. A checkpoint the vault has not
//! taken yet, past its finalized one, is checked under the epoch in force, as the vault will check it; an earlier
//! one under the epochs of its signer's address, and where their PQ key ids differ under the epoch the vault recorded
//! it under (`checkpointEpochAt`), or, when it took none at its seq, those no earlier than its parent's; a payout
//! under the epoch its authorization names. It reads the log twice, first for the keys and what each checkpoint's epochs
//! need, then checking each entry as it reads it, so it holds no entry past its check. An entry an
//! epoch with a key requires a half of fails without one, and one whose half fails under every key it may be
//! signed under, all held, fails, naming its seq; one whose key the replay does not hold is counted unchecked,
//! and one in an epoch with no PQ key, as a promotion begins, is ECDSA alone. The daily snapshots a replay in ranges
//! went on from are checked against the same epochs (`snapshots`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::{PqPublicKey, Signer};
use tracing::debug;

use crate::checkpoints::{APPROVAL_PAGE_SIZE, CheckpointChain, Observation, View};
use crate::log::{self, Checkpoint, CheckpointDomain, LogEntry};

mod snapshots;
pub use snapshots::Snapshots;

/// What the check found: the entries whose halves verify, those whose key the replay does not hold, those
/// in epochs with no PQ key, the newest checkpoint's verdict, and the daily snapshots' verdicts.
#[derive(Debug, PartialEq, Eq)]
pub struct PqReport {
    pub verified: usize,
    pub unchecked: usize,
    pub classical: usize,
    pub newest: Option<Newest>,
    pub snapshots: Snapshots,
}

/// The newest checkpoint entry's verdict: its seq, the signer epochs it was checked under, and the verdict.
#[derive(Debug, PartialEq, Eq)]
pub struct Newest {
    pub seq: u64,
    pub epochs: Vec<u64>,
    pub verdict: Verdict,
}

/// An entry's ML-DSA half under the vault's epochs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Both halves verify, the ML-DSA one under the key with this id.
    Verified([u8; 32]),
    /// The replay holds no key for this id, which an epoch requires.
    Unchecked([u8; 32]),
    /// The epoch holds no PQ key: ECDSA alone, as the vault checks it.
    NoPqKey,
}

/// What the first pass keeps of the log: a signer's ML-DSA key, or a v2 checkpoint's slot.
enum Indexed {
    Key(PqPublicKey),
    Checkpoint(Slot),
}

/// The second pass's sums, added up across the scan's threads.
#[derive(Default)]
struct Tally {
    verified: AtomicUsize,
    unchecked: AtomicUsize,
    classical: AtomicUsize,
    newest: Mutex<Option<Newest>>,
}

impl Tally {
    /// Counts `verdict`, and keeps it with a checkpoint's seq and the epochs it was checked under while it is the
    /// newest checkpoint's.
    fn add(&self, verdict: Verdict, checkpoint: Option<(u64, Vec<u64>)>) {
        let count = match verdict {
            Verdict::Verified(_) => &self.verified,
            Verdict::Unchecked(_) => &self.unchecked,
            Verdict::NoPqKey => &self.classical,
        };
        count.fetch_add(1, Ordering::Relaxed);
        let Some((seq, epochs)) = checkpoint else { return };
        let mut newest = self.newest.lock().expect("no thread panics holding the newest verdict");
        if newest.as_ref().is_none_or(|newest| newest.seq < seq) {
            *newest = Some(Newest { seq, epochs, verdict });
        }
    }

    fn report(self, snapshots: Snapshots) -> PqReport {
        PqReport {
            verified: self.verified.into_inner(),
            unchecked: self.unchecked.into_inner(),
            classical: self.classical.into_inner(),
            newest: self.newest.into_inner().expect("no thread panics holding the newest verdict"),
            snapshots,
        }
    }
}

/// The vault's signer epochs at one finalized block: each epoch's signer and PQ key id.
pub(super) struct Epochs {
    pub(super) rows: BTreeMap<u64, (AccountId, [u8; 32])>,
    pub(super) current: u64,
    /// The vault's finalized checkpoint seq, past which a checkpoint is checked under the epoch in force.
    pub(super) accepted: Option<u64>,
}

impl fmt::Display for PqReport {
    /// The counts, the daily snapshots' where any were checked, then the newest checkpoint's verdict.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ML-DSA halves: {} verified under the vault's keys, {} unchecked, {} in epochs with no PQ key",
            self.verified, self.unchecked, self.classical
        )?;
        if self.snapshots != Snapshots::default() {
            write!(f, "\n{}", self.snapshots)?;
        }
        let Some(newest) = &self.newest else { return Ok(()) };
        let epochs = newest.epochs.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        write!(f, "\nnewest checkpoint: seq {}, signer epoch {epochs}: ", newest.seq)?;
        match newest.verdict {
            Verdict::Verified(id) => write!(f, "both halves verify under ML-DSA key id 0x{}", hex::encode(id)),
            Verdict::Unchecked(id) => write!(f, "ML-DSA unchecked: no key for id 0x{}", hex::encode(id)),
            Verdict::NoPqKey => f.write_str("the epoch holds no PQ key; ECDSA alone"),
        }
    }
}

impl Epochs {
    /// The epochs a checkpoint signed by `signer` at `seq` may be checked under: the one in force for one past
    /// the vault's finalized checkpoint from its signer, else every epoch of its signer's address.
    pub(super) fn of_checkpoint(&self, seq: u64, signer: AccountId) -> Vec<u64> {
        let current = self.rows.get(&self.current).is_some_and(|(at, _)| *at == signer);
        if current && self.accepted.is_none_or(|accepted| seq > accepted) {
            return vec![self.current];
        }
        self.rows.iter().filter(|(_, (at, _))| *at == signer).map(|(epoch, _)| *epoch).collect()
    }

    /// Whether `epochs` hold PQ key ids that differ, so which of them signed an entry changes its verdict.
    pub(super) fn mixed(&self, epochs: &[u64]) -> bool {
        let ids: BTreeSet<_> = epochs.iter().filter_map(|epoch| self.rows.get(epoch).map(|(_, id)| id)).collect();
        ids.len() > 1
    }
}

/// Narrows `epochs`, those of one address a checkpoint may be signed under, by the vault's record: to `own`, the
/// epoch the vault recorded the checkpoint under, which checked its halves when it took it; else, as the vault took
/// the checkpoint's signed parent before the checkpoint was signed, to those no earlier than `parent`, the epoch it
/// recorded the parent under. A record that leaves none of `epochs` leaves them as they are.
pub(super) fn narrow(epochs: Vec<u64>, own: u64, parent: u64) -> Vec<u64> {
    if own != 0 {
        return vec![own];
    }
    let later: Vec<u64> = epochs.iter().copied().filter(|epoch| *epoch >= parent).collect();
    if later.is_empty() { epochs } else { later }
}

/// A v2 checkpoint as its epochs are read: its seq, its parent's seq, and its signer.
type Slot = (u64, Option<u64>, AccountId);

/// The slot of the v2 checkpoint `cp`.
/// Error cases:
/// - its signer is malformed
fn slot(cp: &Checkpoint) -> anyhow::Result<Slot> {
    let parent = cp.parent.filter(|parent| parent.has_checkpoint).map(|parent| parent.seq);
    Ok((cp.seq, parent, cp.signer.parse().context("checkpoint signer")?))
}

/// The epoch the vault recorded each checkpoint of `slots` and its parent under at `at`, zero for a seq it took no
/// checkpoint at, for those whose address's epochs hold different PQ key ids: each seq read once, a page at a time.
/// Error cases:
/// - the vault's record cannot be read
async fn recorded_epochs(
    chain: &impl CheckpointChain,
    (at, epochs): (&Observation, &Epochs),
    slots: &[Slot],
) -> anyhow::Result<BTreeMap<u64, u64>> {
    let seqs: BTreeSet<u64> = slots
        .iter()
        .filter(|(seq, _, address)| epochs.mixed(&epochs.of_checkpoint(*seq, *address)))
        .flat_map(|(seq, parent, _)| std::iter::once(*seq).chain(*parent))
        .collect();
    let seqs: Vec<u64> = seqs.into_iter().collect();
    let mut recorded = BTreeMap::new();
    for page in seqs.chunks(APPROVAL_PAGE_SIZE) {
        let read = chain.checkpoint_epochs(at, page).await?;
        ensure!(read.len() == page.len(), "the vault answered another page");
        recorded.extend(page.iter().copied().zip(read));
    }
    Ok(recorded)
}

/// The epochs the checkpoint of `slot` is checked under: `Epochs::of_checkpoint`'s, and where their PQ key ids
/// differ, those the vault's record of it and its parent, `recorded`, narrows them to (`narrow`).
fn checkpoint_epochs(epochs: &Epochs, recorded: &BTreeMap<u64, u64>, (seq, parent, address): Slot) -> Vec<u64> {
    let candidates = epochs.of_checkpoint(seq, address);
    if !epochs.mixed(&candidates) {
        return candidates;
    }
    let at = |seq| recorded.get(&seq).copied().unwrap_or(0);
    narrow(candidates, at(seq), parent.map_or(0, at))
}

/// Checks every v2 checkpoint entry and typed payout in the log at `path` against the vault's signer epochs at
/// its finalized block, under `key`, the `signer`'s ML-DSA key, and the keys the log's `signer` entries carry, and
/// each of `snapshots`, the daily snapshots a replay in ranges went on from, against the same epochs (`snapshots`).
/// Error cases:
/// - the vault cannot be read at a finalized block, or holds no PQ key ids, as a vault from before the pair
/// - `key`'s id is the PQ key id of no epoch of `signer`, and each of its epochs holds one
/// - the log cannot be read, or an entry's signer holds no epoch, or an entry lacks the ML-DSA half an epoch
///   requires, or its half verifies under none of the keys it may be signed under, all held
/// - a snapshot is refused (`snapshots::check`)
pub(super) async fn check(
    path: &Path,
    chain: &impl CheckpointChain,
    domain: CheckpointDomain,
    (signer, key): (AccountId, &PqPublicKey),
    snapshots: &[std::path::PathBuf],
) -> anyhow::Result<PqReport> {
    let (at, epochs) = read_epochs(chain).await?;
    // An epoch a promotion began holds no key to hold `key` to.
    ensure!(
        epochs.rows.values().any(|(at, id)| *at == signer && [key.key_id(), [0; 32]].contains(id)),
        "--pq-key's ML-DSA key id 0x{} is not the PQ key id of any signer epoch of {signer}",
        hex::encode(key.key_id())
    );
    // The first pass: the keys, and each checkpoint's slot, whose recorded epochs are read where they decide.
    let mut keys = BTreeMap::from([(key.key_id(), key.clone())]);
    let mut slots = Vec::new();
    for indexed in scan(path, index)? {
        match indexed {
            Indexed::Key(key) => {
                keys.insert(key.key_id(), key);
            }
            Indexed::Checkpoint(slot) => slots.push(slot),
        }
    }
    let recorded = recorded_epochs(chain, (&at, &epochs), &slots).await?;
    drop(slots);
    // The second pass checks each entry as it reads it, keeping the sums; its first refusal in log order stops it.
    let tally = Tally::default();
    scan(path, |entry| check_entry(entry, (&epochs, &recorded, &keys), domain, &tally).map(|()| None::<()>))?;
    let snapshots = snapshots::check(snapshots, (&epochs, &recorded), domain)?;
    Ok(tally.report(snapshots))
}

/// What the first pass keeps of `entry`: a `signer` entry's key, which gives none when it does not parse, as the
/// replay before this check refuses it, or a v2 checkpoint's slot; nothing of any other entry.
/// Error cases:
/// - a v2 checkpoint's signer is malformed
fn index(entry: LogEntry) -> anyhow::Result<Option<Indexed>> {
    Ok(match entry {
        LogEntry::Checkpoint(cp) if cp.parent.is_some() => Some(Indexed::Checkpoint(slot(&cp)?)),
        LogEntry::Signer(signer) => PqPublicKey::from_base64(&signer.pq_public_key).ok().map(Indexed::Key),
        _ => None,
    })
}

/// Checks `entry`'s ML-DSA half, a v2 checkpoint under the epochs `checkpoint_epochs` gives it from `recorded` and a
/// typed payout under the epoch its authorization names, and adds its verdict to `tally`; every other entry passes.
/// Error cases:
/// - its signer is malformed, or holds no epoch, or it lacks the ML-DSA half an epoch requires, or its half verifies
///   under none of the keys it may be signed under, all held
fn check_entry(
    entry: LogEntry,
    (epochs, recorded, keys): (&Epochs, &BTreeMap<u64, u64>, &BTreeMap<[u8; 32], PqPublicKey>),
    domain: CheckpointDomain,
    tally: &Tally,
) -> anyhow::Result<()> {
    match entry {
        LogEntry::Checkpoint(cp) if cp.parent.is_some() => {
            let slot = slot(&cp)?;
            let (address, rows) = (slot.2, checkpoint_epochs(epochs, recorded, slot));
            let name = format!("the checkpoint at seq {}", cp.seq);
            let digest = checkpoint_digest(&cp, domain)?;
            let found = verdict(&name, &select(epochs, &rows, address)?, keys, (address, digest), signed(&cp))?;
            debug!(entry = %name, ?found, "ML-DSA half checked");
            tally.add(found, Some((cp.seq, rows)));
        }
        LogEntry::Withdrawal(payout) if payout.authorization.is_some() => {
            let auth = payout.authorization.as_ref().context("a typed payout's authorization")?;
            let name = format!("the authorization of {}'s nonce {}", payout.account, payout.nonce);
            let digest = crate::withdrawals::digest(&payout)?.0;
            let signed = (payout.signature.as_str(), payout.pq_signature.as_deref());
            let ids = select(epochs, &[auth.signer_epoch], auth.signer)?;
            let found = verdict(&name, &ids, keys, (auth.signer, digest), signed)?;
            debug!(entry = %name, ?found, "ML-DSA half checked");
            tally.add(found, None);
        }
        _ => {}
    }
    Ok(())
}

/// The vault's signer epochs, every one of them, with their signers and PQ key ids, at one finalized block, which
/// it returns too.
/// Error cases:
/// - the observation, or a page of signers or ids, cannot be read
async fn read_epochs(chain: &impl CheckpointChain) -> anyhow::Result<(Observation, Epochs)> {
    let at = chain.observe(View::Finalized, &[]).await?;
    at.validate(&[])?;
    let evidence = at.lifecycle.as_ref().context("the vault's signer epochs need a pinned finalized block")?;
    let all: Vec<u64> = (1..=evidence.signer_epoch).collect();
    let mut rows = BTreeMap::new();
    for page in all.chunks(APPROVAL_PAGE_SIZE) {
        let signers = chain.epoch_signers(&at, page).await?;
        let ids = chain.epoch_pq_ids(&at, page).await?;
        ensure!(signers.len() == page.len() && ids.len() == page.len(), "the vault answered another page");
        rows.extend(page.iter().zip(signers.into_iter().zip(ids)).map(|(epoch, row)| (*epoch, row)));
    }
    let accepted = at.state.checkpoint.as_ref().map(|(seq, _)| *seq);
    let current = evidence.signer_epoch;
    Ok((at, Epochs { rows, current, accepted }))
}

/// The ids of `epochs`, each of which must be `address`'s.
/// Error cases:
/// - `epochs` is empty, or names an epoch the vault does not hold or holds for another signer
fn select(all: &Epochs, epochs: &[u64], address: AccountId) -> anyhow::Result<Vec<[u8; 32]>> {
    ensure!(!epochs.is_empty(), "{address} signed it, and no signer epoch of the vault is {address}'s");
    epochs
        .iter()
        .map(|epoch| match all.rows.get(epoch) {
            Some((signer, id)) if *signer == address => Ok(*id),
            _ => bail!("signer epoch {epoch} of the vault is not {address}'s"),
        })
        .collect()
}

/// The verdict on an entry signed by `address` over `digest`, with `signed`'s halves, under the PQ key ids
/// `ids` of the epochs it may be signed under: an epoch with no key admits ECDSA alone.
/// Error cases:
/// - an epoch requires an ML-DSA half and the entry has none
/// - its half verifies under none of the keys it may be signed under, all held, and no epoch admits ECDSA alone
fn verdict(
    name: &str,
    ids: &[[u8; 32]],
    keys: &BTreeMap<[u8; 32], PqPublicKey>,
    (address, digest): (AccountId, [u8; 32]),
    (ecdsa, pq): (&str, Option<&str>),
) -> anyhow::Result<Verdict> {
    let required: BTreeSet<[u8; 32]> = ids.iter().copied().filter(|id| *id != [0; 32]).collect();
    let ecdsa_alone = ids.contains(&[0; 32]);
    let Some(&first) = required.first() else { return Ok(Verdict::NoPqKey) };
    let Some(pq) = pq else {
        ensure!(ecdsa_alone, "{name} carries no ML-DSA half, which ML-DSA key id 0x{} requires", hex::encode(first));
        return Ok(Verdict::NoPqKey);
    };
    for id in &required {
        if let Some(key) = keys.get(id)
            && engine_wire::verify_hybrid(&Signer::hybrid(address.0, key.clone()), &digest, ecdsa, Some(pq)).is_ok()
        {
            return Ok(Verdict::Verified(*id));
        }
    }
    if let Some(unheld) = required.iter().find(|id| !keys.contains_key(*id)) {
        return Ok(Verdict::Unchecked(*unheld));
    }
    ensure!(ecdsa_alone, "{name}'s ML-DSA half does not verify under ML-DSA key id 0x{}", hex::encode(first));
    Ok(Verdict::NoPqKey)
}

/// A checkpoint's halves.
fn signed(cp: &Checkpoint) -> (&str, Option<&str>) {
    (cp.signature.as_str(), cp.pq_signature.as_deref())
}

/// The vault digest a v2 checkpoint's halves sign, in `domain`.
/// Error cases:
/// - the root is malformed
fn checkpoint_digest(cp: &Checkpoint, domain: CheckpointDomain) -> anyhow::Result<[u8; 32]> {
    let root: B256 = cp.root.parse().context("checkpoint root")?;
    let parent = cp.parent.context("a v2 checkpoint names its parent")?;
    Ok(crate::tee::checkpoint_digest_v2(domain.chain_id, &domain.vault.0, cp.seq, &root.0, parent))
}

/// What `keep` gives for each entry of the log at `path`, in log order: from a directory's segments several at once,
/// parsing only what are not commands (`log::try_uncommanded`), or from a single file. `keep`'s first refusal in log
/// order stops the scan.
/// Error cases:
/// - the log cannot be read, or `keep` refuses an entry
fn scan<T: Send>(path: &Path, keep: impl Fn(LogEntry) -> anyhow::Result<Option<T>> + Sync) -> anyhow::Result<Vec<T>> {
    if path.is_dir() {
        let jobs = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
        return log::try_uncommanded(path, jobs, keep);
    }
    // A refusal stops the read and is returned as it is, as a segment's is, not under the read's context.
    let (mut kept, mut refused) = (Vec::new(), None);
    let read = log::read_file(path, |entry| match keep(entry) {
        Ok(found) => {
            kept.extend(found);
            Ok(())
        }
        Err(refusal) => {
            refused = Some(refusal);
            bail!("refused")
        }
    });
    if let Some(refused) = refused {
        return Err(refused);
    }
    read?;
    Ok(kept)
}
