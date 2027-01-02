//! The daily snapshot a start takes: the newest, among those in the node's own directory of them whose file its host
//! holds and, for a member whose copy is new, those its origins list, from their disk or the archive's bucket, whose
//! checkpoint the log on this host holds and the vault has finalized, of the format that carries the hybrid
//! signature, signed over its state and what it carries by the pair the vault records for that checkpoint: the
//! address that signed it and the PQ key id of the signer epoch it was taken under (`open_signed`); a snapshot of a
//! checkpoint in an epoch the vault records no ML-DSA key for is refused. Offsets are tried
//! newest first, and at
//! each the sources that list it in turn: the node's own directory, then each origin's in order. A fetched one
//! is used only once its file is whole, and one that is refused is passed over, a fetched one's file removed,
//! since only its signature and root make it usable. A snapshot of a format before that is passed over without
//! a warning: it carries no hybrid signature, and a replay in ranges still reads it. One the vault has not yet
//! finalized is not a candidate, so the checkpoint the vault finalizes next, which a start anchors at, is one the
//! start replays; nor, for a member, is one from the turns of the member in office, whose commands the member's
//! own log check at its first take must have replayed (`log_check::own_check`); nor one after a seq the start
//! must keep (`keep`). Where the vault accepted a checkpoint at a candidate's seq, the candidate's root must be
//! the one it accepted, so an orphan fork's snapshot is refused before it is fetched or decoded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::{AccountId, Millis};
use tracing::{debug, info, warn};

use crate::daily_snapshots::fetch::{EarlierFormat, Takes, canonical, download, offered};
use crate::daily_snapshots::writer::write_manifest;
use crate::daily_snapshots::{
    FORMAT_BYTES, Listed, Signed, SnapshotBucket, earlier_format, open_signed, read_manifest,
};
use crate::log::{self, CheckpointDomain, LogEntry, Offset, SegmentedLog, Stop};
use crate::standby::archive::ArchiveClient;
use crate::tee::SignerPair;

/// How many of the newest offsets are tried, each from every source that lists it, before the start replays the
/// whole log.
const ATTEMPTS: usize = 3;

/// The roots of the checkpoints the vault accepted, as a start reads them, and the key it names at a seq.
pub(crate) trait AcceptedRoots {
    /// The root of the checkpoint the vault accepted at `seq`; none where it accepted none there, or the read
    /// fails, which leaves the candidate to the checks after it.
    async fn root_at(&self, seq: u64) -> Option<B256>;

    /// The pair the checkpoint at `seq`, and so its snapshot, must be signed by: the signer of the checkpoint the vault
    /// accepted there with the PQ key id of the signer epoch it took it under, or, where it accepted none, those of the
    /// one it finalized, which the snapshot rests on.
    /// Error cases:
    /// - the vault's record of the pair cannot be read, which refuses the candidate
    async fn signer_at(&self, seq: u64) -> anyhow::Result<SignerPair>;
}

/// No vault read: each candidate must be signed by this pair, as the node's own key under mock custody, and rests on
/// the checks after it.
pub(crate) struct NoRoots(pub SignerPair);

impl AcceptedRoots for NoRoots {
    /// None.
    async fn root_at(&self, _seq: u64) -> Option<B256> {
        None
    }

    /// The pair it holds.
    async fn signer_at(&self, _seq: u64) -> anyhow::Result<SignerPair> {
        Ok(self.0)
    }
}

/// Where a candidate snapshot is: in the member's own directory, or listed by an origin.
#[derive(PartialEq, Eq)]
enum Source {
    Held,
    Offered(String),
}

/// Where a start fetches the snapshots its origins list: with `client`, from `origins`, following an origin's
/// redirect to the archive's bucket only to `bucket`, the one the node's own `[archive]` names, where it names one.
#[derive(Clone, Copy)]
pub(crate) struct Fetching<'a> {
    pub client: &'a ArchiveClient,
    pub origins: &'a [String],
    pub bucket: Option<&'a SnapshotBucket>,
}

/// Where a start looks for its snapshot, and what bounds it.
#[derive(Clone, Copy)]
pub(crate) struct Bounds {
    /// The vault's finalized checkpoint's seq: no snapshot after it is a candidate.
    pub finalized: u64,
    /// When the turns of the member in office began, for a member's start: no snapshot stamped then or after.
    pub before: Option<Millis>,
    /// The first seq the start must replay, as a promotion's fixed head: no snapshot at it or after.
    pub keep_from: Option<u64>,
}

/// The daily snapshot the replica of the copy in `copy` starts from, from the member's directory of them at `dir`
/// or fetched with `client` from `origins` into it and listed there once it passes: of a checkpoint at or before
/// seq `bound`, the vault's finalized checkpoint, and stamped before `before`, when the turns of the member in
/// office began, that the copy holds at the snapshot's offset, and signed over its state by `signer`, which signed
/// its checkpoint, in `domain`. Each candidate refused, and no origin answering, is paged as Warning
/// `snapshot_start_refused`; none passing gives none.
#[cfg(test)]
pub(crate) async fn snapshot_start(
    client: &ArchiveClient,
    origins: &[String],
    (dir, copy): (&Path, &Path),
    domain: CheckpointDomain,
    signer: SignerPair,
    (finalized, before): (u64, Option<Millis>),
) -> Option<Signed> {
    let bounds = Bounds { finalized, before, keep_from: None };
    let fetching = Fetching { client, origins, bucket: None };
    let signers = BTreeSet::from([signer.address]);
    snapshot_start_against(Some(fetching), (dir, copy), (domain, &signers), bounds, &NoRoots(signer)).await
}

/// `snapshot_start`, from the node's own directory alone when `fetching` names no origins, refusing a candidate
/// whose root is not the one the vault accepted at its seq, where `roots` names one, or whose checkpoint is not signed
/// by the pair `roots` names at its seq, one of `signers`, before fetching or decoding it, and passing over one after
/// `bounds.keep_from`. A snapshot the directory lists whose file its host no longer holds, which the bucket keeps, is
/// a candidate only where an origin lists it. It tries the `ATTEMPTS` newest offsets.
pub(crate) async fn snapshot_start_against(
    fetching: Option<Fetching<'_>>,
    (dir, copy): (&Path, &Path),
    (domain, signers): (CheckpointDomain, &BTreeSet<AccountId>),
    bounds: Bounds,
    roots: &impl AcceptedRoots,
) -> Option<Signed> {
    let tried = snapshot_start_trying(fetching, (dir, copy), (domain, signers), bounds, roots, ATTEMPTS).await;
    if !tried.answered {
        warn!(alert = "snapshot_start_refused", "no origin's daily snapshot manifest could be read");
    }
    tried.found.map(|(signed, _)| signed)
}

/// What `snapshot_start_trying` found, and how far it went.
pub(crate) struct Tried {
    /// The snapshot that passed, with its listing, or none.
    pub found: Option<(Signed, Listed)>,
    /// The number of offsets at which every candidate was tried and none passed. The offset found is not among them,
    /// nor one that a failed read stopped.
    pub offsets: usize,
    /// The seq of the oldest of those offsets. A later search that starts below it tries none of them again.
    pub passed: Option<u64>,
    /// The listings of the snapshots in the node's own directory that the search rejected.
    pub refused: Vec<Listed>,
    /// The failed read of the chain that stopped the search, marked `Unread`, if one did. It rejects no snapshot.
    pub unread: Option<anyhow::Error>,
    /// Whether an origin answered, with its manifest or with a `404`. It is true when the search has no origins.
    pub answered: bool,
}

/// The mark on a candidate's error when a read of the chain failed, not a check of the snapshot. A search stops at
/// such an error without paging it, so its caller can try again later.
#[derive(Debug)]
pub(crate) struct Unread;

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a read of the chain failed")
    }
}

impl std::error::Error for Unread {}

/// Returns what `snapshot_start_against` returns, but tries the `attempts` newest offsets in place of `ATTEMPTS`. It
/// also returns the listing of the snapshot found and how far the search went (`Tried`). A candidate whose error is
/// marked `Unread` ends the search, and no alert is raised for it. No alert is raised when no origin answers either.
/// An origin that lists one snapshot more than once gives one candidate for it.
pub(crate) async fn snapshot_start_trying(
    fetching: Option<Fetching<'_>>,
    (dir, copy): (&Path, &Path),
    (domain, signers): (CheckpointDomain, &BTreeSet<AccountId>),
    bounds: Bounds,
    roots: &impl AcceptedRoots,
    attempts: usize,
) -> Tried {
    let mut tried = Tried { found: None, offsets: 0, passed: None, refused: Vec::new(), unread: None, answered: true };
    let held = match read_manifest(dir) {
        Ok(held) => held,
        Err(e) => {
            warn!(alert = "snapshot_start_refused", "the daily snapshots this node holds cannot be listed: {e:#}");
            return tried;
        }
    };
    let (offers, answered) = match fetching {
        Some(Fetching { client, origins, .. }) if !origins.is_empty() => {
            offered(client, origins, bounds.finalized).await
        }
        _ => (Vec::new(), true),
    };
    tried.answered = answered;
    // By offset, the node's own first, then each origin that lists it in order, each giving way to the next.
    let fits = |listing: &Listed| {
        listing.seq <= bounds.finalized
            && bounds.before.is_none_or(|before| listing.ts < before)
            && bounds.keep_from.is_none_or(|keep| listing.seq < keep)
    };
    let mut candidates: BTreeMap<(u64, u32), Vec<(Source, Listed)>> = BTreeMap::new();
    // A source that lists an offset more than once names one snapshot there, so the later lines are passed over.
    let mut add = |source: Source, listing: Listed| {
        let group = candidates.entry((listing.seq, listing.index)).or_default();
        if group.iter().all(|(listed, _)| *listed != source) {
            group.push((source, listing));
        }
    };
    let holds = |listing: &&Listed| canonical(listing) && of_this_format(&dir.join(&listing.file)) == Some(true);
    for listing in held.iter().filter(|listing| fits(listing) && holds(listing)) {
        add(Source::Held, listing.clone());
    }
    for (origin, listing) in offers.into_iter().filter(|(_, listing)| fits(listing)) {
        add(Source::Offered(origin), listing);
    }
    let ids = (domain, signers, bounds.before);
    for ((seq, _), group) in candidates.into_iter().rev().take(attempts) {
        for (source, listing) in group {
            let listed = (&source, &listing, held.as_slice());
            if let Some(signed) = try_one(fetching, (dir, copy), listed, ids, roots, &mut tried).await {
                tried.found = Some((signed, listing));
                return tried;
            }
            if tried.unread.is_some() {
                return tried;
            }
        }
        tried.offsets += 1;
        tried.passed = Some(seq);
    }
    tried
}

/// Returns the snapshot `listing` names from `source`, when it passes its checks (`candidate`). A fetched snapshot
/// that passes is listed beside those in `held`. A candidate that fails raises Warning `snapshot_start_refused`,
/// unless it is of an earlier format or its error is marked `Unread`. An `Unread` error is stored in `tried.unread`
/// instead. The listing of a snapshot in the node's own directory that fails is added to `tried.refused`.
async fn try_one(
    fetching: Option<Fetching<'_>>,
    (dir, copy): (&Path, &Path),
    (source, listing, held): (&Source, &Listed, &[Listed]),
    ids: (CheckpointDomain, &BTreeSet<AccountId>, Option<Millis>),
    roots: &impl AcceptedRoots,
    tried: &mut Tried,
) -> Option<Signed> {
    match candidate(fetching, (dir, copy), source, listing, ids, roots).await {
        Ok(signed) => {
            if matches!(source, Source::Offered(_)) {
                let offset = (listing.seq, listing.index);
                let mut listed: Vec<Listed> =
                    held.iter().filter(|held| (held.seq, held.index) != offset).cloned().collect();
                listed.push(listing.clone());
                listed.sort_by_key(|listing| (listing.seq, listing.index));
                if let Err(e) = write_manifest(dir, &listed) {
                    warn!(
                        alert = "snapshot_start_refused",
                        seq = listing.seq,
                        "listing a fetched snapshot failed: {e:#}"
                    );
                }
                info!(seq = listing.seq, bytes = listing.bytes, "fetched a daily snapshot to start from");
            }
            Some(signed)
        }
        // As one this node holds, a snapshot of an earlier format carries no hybrid signature, and is passed over.
        Err(e) if e.is::<EarlierFormat>() => {
            debug!(seq = listing.seq, "daily snapshot {} offered: {e:#}", listing.file);
            None
        }
        Err(e) if e.is::<Unread>() => {
            debug!(seq = listing.seq, "daily snapshot {} not checked: {e:#}", listing.file);
            tried.unread = Some(e);
            None
        }
        Err(e) => {
            warn!(
                alert = "snapshot_start_refused",
                seq = listing.seq,
                "the start does not take daily snapshot {}: {e:#}",
                listing.file
            );
            if *source == Source::Held {
                tried.refused.push(listing.clone());
            }
            None
        }
    }
}

/// Removes from the directory `dir` every daily snapshot but the one that `kept` lists. Only a caller that owns the
/// whole directory calls it, such as the watcher. The manifest then lists `kept` alone, even where a fetch could not
/// list it. The function removes each file whose name an offset gives, listed or not, and each file that a fetch
/// stages under such a name. It removes no other file, so a listing under another name loses only its line.
/// Error cases:
/// - the directory or its manifest cannot be read, the manifest cannot be written, or a file cannot be removed
pub(crate) fn keep_only(dir: &Path, kept: &Listed) -> anyhow::Result<()> {
    if read_manifest(dir)? != std::slice::from_ref(kept) {
        write_manifest(dir, std::slice::from_ref(kept))?;
    }
    let entries = std::fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))?;
    for entry in entries {
        let name = entry.with_context(|| format!("listing {}", dir.display()))?.file_name();
        let Some(name) = name.to_str() else { continue };
        // A fetch stages a snapshot as its name with `.tmp` appended (`download`).
        let staged = name.strip_suffix(".tmp");
        if crate::daily_snapshots::offset_named(staged.unwrap_or(name)).is_none()
            || (staged.is_none() && name == kept.file)
        {
            continue;
        }
        remove(&dir.join(name))?;
    }
    Ok(())
}

/// Removes the snapshot that `listing` lists from the directory `dir`, with its line. A caller removes a snapshot this
/// way once it rejects it. A listing under a name that no offset gives loses only its line.
/// Error cases:
/// - the manifest cannot be read or written, or the file cannot be removed
pub(crate) fn drop_listed(dir: &Path, listing: &Listed) -> anyhow::Result<()> {
    let listed = read_manifest(dir)?;
    if listed.contains(listing) {
        let kept: Vec<Listed> = listed.into_iter().filter(|held| held != listing).collect();
        write_manifest(dir, &kept)?;
    }
    if canonical(listing) { remove(&dir.join(&listing.file)) } else { Ok(()) }
}

/// Removes the file at `path`, which may already be gone.
/// Error cases:
/// - the file is there and cannot be removed
fn remove(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The seqs of the newest daily snapshots in `dir` at or before `finalized` that a start from them without origins
/// tries (`snapshot_start_against`), newest first.
pub(super) fn candidate_seqs(dir: &Path, finalized: u64) -> Vec<u64> {
    let held = read_manifest(dir).unwrap_or_default();
    let fits = |listing: &&Listed| {
        listing.seq <= finalized && canonical(listing) && of_this_format(&dir.join(&listing.file)) == Some(true)
    };
    let seqs: BTreeSet<u64> = held.iter().filter(fits).map(|listing| listing.seq).collect();
    seqs.into_iter().rev().take(ATTEMPTS).collect()
}

/// The checkpoint seq of the newest daily snapshot in `dir` a start without origins may go on from now, at or before
/// `bound` (`candidate_seqs`); none when it holds none there. The log's local window removes no segment holding a seq
/// from it on (`archive::window`).
pub(crate) fn newest_candidate(dir: &Path, bound: u64) -> Option<u64> {
    candidate_seqs(dir, bound).into_iter().max()
}

/// The seq of the newest daily snapshot in `snapshots` whose frozen marks copy this node holds in `history`, which a
/// start then goes on from no later than: one fetched from another node, as a member keeps them, has no copy here,
/// and a start from it would set the chart history before it aside. None when this node holds no copy.
pub(crate) fn framed(snapshots: &Path, history: &Path) -> Option<u64> {
    let listed = crate::daily_snapshots::read_manifest(snapshots).ok()?;
    let copied = |listing: &&Listed| {
        let offset = Offset { seq: listing.seq, index: listing.index };
        crate::history::marks::store::frozen_path(history, offset).exists()
    };
    listed.iter().rev().find(copied).map(|listing| listing.seq)
}

/// Whether the held snapshot at `path` may be of the format a start takes: its first bytes, where every writer puts its
/// format, name no earlier format (`earlier_format`); one that cannot be read, or names none, is left for its
/// check to refuse. None when the host no longer holds the file, as once the bucket keeps it.
pub(crate) fn of_this_format(path: &Path) -> Option<bool> {
    let mut head = [0u8; FORMAT_BYTES];
    let read = match File::open(path) {
        Ok(mut file) => file.read(&mut head),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => Err(e),
    };
    let Ok(read) = read else { return Some(true) };
    let carries = !earlier_format(&head[..read]);
    if !carries {
        let snapshot = path.display();
        debug!(%snapshot, "a daily snapshot of an earlier format carries no hybrid signature for a start");
    }
    Some(carries)
}

/// The snapshot `listing` names, from `source`, checked as `snapshot_start` checks it: an offered one fetched into
/// `dir` first, and its file removed when it is refused.
/// Error cases:
/// - the copy at `copy` holds no checkpoint at its offset with the listed root
/// - `roots` names another root at its seq, or cannot read the pair at its seq, or names a pair with no ML-DSA key
///   there, or the checkpoint's signature does not verify, or it is signed by another key than the pair `roots` names
///   at its seq, or by one `signers` does not hold
/// - the fetch fails (`download`), or the snapshot is refused (`open_signed`)
/// - its checkpoint is not the one the copy holds, or its state is stamped at or after `before`
/// - its replay state says a journal MAC is the entry right before its checkpoint, and the copy holds none there
async fn candidate(
    fetching: Option<Fetching<'_>>,
    (dir, copy): (&Path, &Path),
    source: &Source,
    listing: &Listed,
    (domain, signers, before): (CheckpointDomain, &BTreeSet<AccountId>, Option<Millis>),
    roots: &impl AcceptedRoots,
) -> anyhow::Result<Signed> {
    let offset = Offset { seq: listing.seq, index: listing.index };
    let (before_checkpoint, held) = entry_and_before(copy, offset)?;
    let Some(LogEntry::Checkpoint(held)) = held.filter(|held| match held {
        LogEntry::Checkpoint(held) => held.root == listing.root,
        _ => false,
    }) else {
        anyhow::bail!("the copy holds no checkpoint at {offset} with the listed root");
    };
    if let Some(accepted) = roots.root_at(listing.seq).await {
        let listed: B256 = listing.root.parse().context("the listed root")?;
        ensure!(
            listed == accepted,
            "the vault accepted root {accepted} at seq {}, not the listed {listed}",
            listing.seq
        );
    }
    // Only the pair the vault names at the checkpoint's seq vouches for the state a snapshot of it carries, and the
    // snapshot is signed by that pair (`open_signed`): its checkpoint must be one that pair's address signed.
    crate::checkpoints::signature::verify_domain(&held, domain).context("the checkpoint the copy holds there")?;
    let required = roots.signer_at(listing.seq).await.context("the pair the vault names at its seq")?;
    // A start takes a snapshot only on both halves: an epoch the vault records no ML-DSA key for vouches for none.
    ensure!(
        !required.pq_key_id.is_zero(),
        "the vault records no ML-DSA key for its checkpoint's signer epoch, so it carries no post-quantum guarantee"
    );
    let named: AccountId = held.signer.parse().context("the checkpoint's signer")?;
    ensure!(
        named == required.address,
        "its checkpoint is signed by {named}, not {}, the vault's signer at its seq",
        required.address
    );
    ensure!(signers.contains(&named), "its checkpoint is signed by {named}, which the vault has not recorded");
    let path = match source {
        Source::Held => dir.join(&listing.file),
        Source::Offered(origin) => {
            let fetching = fetching.context("an offered snapshot needs a client")?;
            let takes = Takes { bucket: fetching.bucket, this_format: true };
            download(fetching.client, origin, dir, listing, takes).await?
        }
    };
    // The file is read and decoded on a blocking thread, as it takes seconds at launch scale.
    let opened = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || open_signed(&path, domain, required)).await
    };
    let opened = opened.map_err(|e| anyhow::anyhow!("reading daily snapshot {} did not finish: {e}", path.display()));
    let checked = opened.and_then(|opened| opened).and_then(|signed| {
        ensure!(signed.snapshot.checkpoint == held, "its checkpoint is not the one the copy holds at {offset}");
        // Without the MAC its writer put there, the read from the checkpoint would not know the lines the first MAC
        // after it binds when the host holds no segment before it, so lines put after the checkpoint would stand.
        let mac_before = signed.snapshot.carried.as_ref().is_some_and(|carried| carried.mac_before);
        ensure!(
            !mac_before || matches!(before_checkpoint, Some(LogEntry::Mac(_))),
            "the copy holds no journal MAC right before the checkpoint at {offset}, where its writer put one"
        );
        let stamped = signed.snapshot.engine.now();
        ensure!(
            before.is_none_or(|before| stamped < before),
            "its state, stamped {stamped}, is from the turns of the member in office, which began at {before:?}"
        );
        Ok(signed)
    });
    checked.inspect_err(|_| {
        if matches!(source, Source::Offered(_)) {
            let _ = std::fs::remove_file(&path);
        }
    })
}

/// The entry the log directory at `path` holds at `offset`, if it holds one.
/// Error cases:
/// - the log cannot be read up to `offset` (`SegmentedLog::read_span_ahead`)
pub(crate) fn entry_at(path: &Path, offset: Offset) -> anyhow::Result<Option<LogEntry>> {
    Ok(entry_and_before(path, offset)?.1)
}

/// The entry the log directory at `path` holds right before `offset`, in a read from the start of the segment that
/// holds the command at its seq, and the one it holds at `offset`, if it holds them.
/// Error cases:
/// - the log cannot be read up to `offset` (`SegmentedLog::read_span_ahead`)
fn entry_and_before(path: &Path, offset: Offset) -> anyhow::Result<(Option<LogEntry>, Option<LogEntry>)> {
    let (mut at, mut before, mut found) = (None, None, None);
    SegmentedLog::read_span_ahead(path, offset.seq, |entry| {
        let here = log::offset_of(at, &entry)?;
        at = Some(here);
        if here < offset {
            before = Some(entry);
            return Ok(());
        }
        found = (here == offset).then_some(entry);
        Err(Stop.into())
    })?;
    Ok((before, found))
}
