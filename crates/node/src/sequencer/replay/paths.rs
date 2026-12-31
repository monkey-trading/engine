//! The public replay entry points: whole logs and signed audit paths.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, ensure};
use tracing::warn;

use engine_core::types::AccountId;

use crate::daily_snapshots::Signed;
use crate::log::{self, CheckpointDomain, LogEntry, ReplayWorkers, SealChecks, SegmentedLog};
use crate::sequencer::replay::resumed::SnapshotRefused;
use crate::sequencer::replay::{Identities, Replay, Replayed};

#[cfg(test)]
impl Replay {
    /// A replay pinned to `signer` in `domain`, as `with_trust` builds one, that starts from `engine`, a
    /// state no log holds (`Sequencer::take_over`), where a whole log's replay starts from an empty one.
    pub(in crate::sequencer) fn seeded(
        engine: engine_core::Engine,
        domain: Option<CheckpointDomain>,
        signer: AccountId,
    ) -> Self {
        let mut replay = Self::with_trust(domain, Some(signer));
        replay.engine = engine;
        replay
    }
}

/// Replays with an independently trusted signer for withdrawal completion evidence, its command seals
/// checked at the end of each run (`SealChecks::RunEnds`).
/// Error cases:
/// - any entry, signature, or authorization fails replay
pub fn replay_with_signer(
    entries: &[LogEntry],
    domain: CheckpointDomain,
    signer: AccountId,
) -> anyhow::Result<Replayed> {
    let mut replay = Replay::with_trust(Some(domain), Some(signer));
    replay.check_run_ends();
    replay.check_roots_ahead();
    let applied = entries.iter().try_for_each(|entry| replay.apply(entry));
    replay.settled(applied)?;
    let replayed = replay.finish();
    replayed.origin.require_audit(signer)?;
    ensure!(
        replayed.checkpoint_signers.iter().all(|named| *named == signer),
        "checkpoint signer differs from trusted signer"
    );
    Ok(replayed)
}

/// Replays the log at `path`, a single log file or a directory of segments with their manifest, as
/// it reads it, for `engine replay`, its command seals checked at the end of each run
/// (`SealChecks::RunEnds`). A log that holds no checkpoint verifies nothing, so it fails.
/// Error cases:
/// - nothing is at `path`, or it cannot be read
/// - the log fails its manifest check (see `SegmentedLog::open`) or replay (see `Replay::apply`)
/// - the log holds no command, or no checkpoint
pub fn replay_path(path: &Path) -> anyhow::Result<Replayed> {
    replay_path_in_domain(path, None)
}

/// Replays signatures in an explicit deployment, including logs that predate domain recording.
/// Error cases:
/// - the log fails replay or conflicts with `domain` (see `replay_path`)
pub fn replay_path_in_domain(path: &Path, domain: Option<CheckpointDomain>) -> anyhow::Result<Replayed> {
    replay_path_with_trust(path, domain, None, SealChecks::RunEnds)
}

/// Replays a published log with explicit authority for authenticating withdrawal releases, its command
/// seals checked as `seals` says.
/// Error cases:
/// - log, root, signature, domain or trusted signer validation fails
pub fn replay_path_with_trust(
    path: &Path,
    domain: Option<CheckpointDomain>,
    signer: Option<AccountId>,
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    replay_path_expecting(path, domain, signer, seals, &Identities::new())
}

/// `replay_path_with_trust`, requiring the ML-DSA seals of each signer `identities` names a key for (`origin::pq`).
/// Error cases:
/// - as `replay_path_with_trust`, or the log's seals do not cover it
pub fn replay_path_expecting(
    path: &Path,
    domain: Option<CheckpointDomain>,
    signer: Option<AccountId>,
    seals: SealChecks,
    identities: &Identities,
) -> anyhow::Result<Replayed> {
    replay_path_filling(path, domain, signer, seals, identities, Vec::new())
}

/// `replay_path_expecting`, taking the commands the log lacks from `fill`, ranges published on chain, each part a gap
/// whose missing entries the replay names (`Replay::fill_from`), and those that go on from its end
/// (`Replay::fill_after_end`).
/// Error cases:
/// - as `replay_path_expecting`, or the log lacks a command no range holds
pub(crate) fn replay_path_filling(
    path: &Path,
    domain: Option<CheckpointDomain>,
    signer: Option<AccountId>,
    seals: SealChecks,
    identities: &Identities,
    fill: Vec<crate::availability::published::Published>,
) -> anyhow::Result<Replayed> {
    let found = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?;
    let mut replay = Replay::with_trust(domain, signer).expecting(identities);
    replay.fill_from(fill);
    replay.check_ahead(path, seals);
    let read = if found.is_dir() {
        SegmentedLog::open_ahead_paired(path, replay.pairing(), |entry| replay.apply(&entry)).map(drop)
    } else {
        log::read_file_ahead(path, |entry| replay.apply(&entry))
    };
    let read = read.and_then(|()| replay.fill_after_end());
    replay.settled(read)?;
    let replayed = replay.finish();
    if let Some(signer) = signer {
        replayed.origin.require_audit(signer)?;
        ensure!(
            replayed.checkpoint_signers.iter().all(|named| *named == signer),
            "checkpoint signer differs from trusted signer"
        );
    }
    ensure!(replayed.commands > 0, "{} holds no command", path.display());
    ensure!(replayed.checkpoints > 0, "{} holds no checkpoint, so nothing in it is verified", path.display());
    Ok(replayed)
}

/// Replays the log directory at `path`, written by a sequencer that took over `engine`, a state no log
/// holds, from that state, as `replay_path_with_trust` replays a whole log under `signer`: every
/// command's events, every checkpoint's root and signature, and the command seals, checked as `seals`
/// says.
/// Error cases:
/// - as `replay_path_with_trust`
#[cfg(test)]
pub(crate) fn replay_path_from(
    engine: engine_core::Engine,
    path: &Path,
    signer: AccountId,
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    replay_path_from_observing(engine, path, signer, seals, |_| {})
}

/// `replay_path_from`, with `observe` seeing each entry before it is applied.
/// Error cases:
/// - as `replay_path_with_trust`
#[cfg(test)]
pub(crate) fn replay_path_from_observing(
    engine: engine_core::Engine,
    path: &Path,
    signer: AccountId,
    seals: SealChecks,
    mut observe: impl FnMut(&LogEntry),
) -> anyhow::Result<Replayed> {
    let mut replay = Replay::seeded(engine, None, signer);
    replay.check_ahead(path, seals);
    let read = SegmentedLog::open_ahead(path, |entry| {
        observe(&entry);
        replay.apply(&entry)
    });
    replay.settled(read)?;
    let replayed = replay.finish();
    replayed.origin.require_audit(signer)?;
    ensure!(
        replayed.checkpoint_signers.iter().all(|named| *named == signer),
        "checkpoint signer differs from trusted signer"
    );
    ensure!(replayed.commands > 0, "{} holds no command", path.display());
    ensure!(replayed.checkpoints > 0, "{} holds no checkpoint, so nothing in it is verified", path.display());
    Ok(replayed)
}

/// Publishes into `snapshots`, signed by `signing`, the daily snapshot a node writes of the log in `dir` at the
/// checkpoint `pick` names among its checkpoints of a state with custody finality, given their seqs: the engine and
/// the replay state a whole replay under `signing`'s key holds there, with no history anchors. Its listing.
#[cfg(test)]
pub(crate) fn publish_daily_snapshot(
    dir: &Path,
    snapshots: &Path,
    signing: crate::daily_snapshots::Signing,
    pick: impl FnOnce(&[u64]) -> usize,
) -> crate::daily_snapshots::Listed {
    use crate::snapshot::sealing::Encoding;
    let signer = AccountId(signing.key.address());
    let mut replay = Replay::with_trust(Some(signing.domain), Some(signer));
    let mut held = Vec::new();
    SegmentedLog::open(dir, |entry| {
        replay.apply(&entry)?;
        if let LogEntry::Checkpoint(checkpoint) = &entry
            && replay.engine.deposit_finality_enabled()
        {
            let (engine, carried) =
                (serde_json::to_string(&replay.engine)?, serde_json::to_string(&replay.carried()?)?);
            let offset = replay.last_offset.expect("the checkpoint's offset");
            held.push((offset, checkpoint.clone(), replay.engine.now(), engine, carried));
        }
        Ok(())
    })
    .expect("the log replays");
    let seqs: Vec<u64> = held.iter().map(|(_, checkpoint, ..)| checkpoint.seq).collect();
    let (offset, checkpoint, ts, engine, carried) = held.swap_remove(pick(&seqs));
    let (engine, carried, history) =
        (Encoding::Encoded(engine), Encoding::Encoded(carried), crate::daily_snapshots::Pending::none());
    let job = crate::daily_snapshots::Job { offset, checkpoint, ts, engine, carried, history, signing };
    crate::daily_snapshots::publish_now(snapshots, job).expect("the snapshot publishes")
}

/// `publish_daily_snapshot` at the middle one of the checkpoints a `pq` seal follows in their own segment with no
/// `signer` entry between (`sealed_after_in_segment`): a replay that goes on from it reads that seal with no
/// `signer` entry before it, as one from a checkpoint in the middle of a segment of a node's log does.
#[cfg(test)]
pub(crate) fn publish_mid_segment_snapshot(
    dir: &Path,
    snapshots: &Path,
    signing: crate::daily_snapshots::Signing,
) -> crate::daily_snapshots::Listed {
    let sealed = sealed_after_in_segment(dir);
    publish_daily_snapshot(dir, snapshots, signing, |held| {
        let fit: Vec<usize> = (0..held.len()).filter(|at| sealed.contains(&held[*at])).collect();
        assert!(!fit.is_empty(), "no checkpoint of the log is followed by a seal in its own segment");
        fit[fit.len() / 2]
    })
}

/// The seqs of the checkpoints in the completed segments of the log in `dir` that a `pq` seal follows in their own
/// segment with no `signer` entry between.
#[cfg(test)]
fn sealed_after_in_segment(dir: &Path) -> BTreeSet<u64> {
    let mut sealed = BTreeSet::new();
    for listed in crate::log::Manifest::load(dir).expect("the manifest").segments.iter() {
        let mut after = None;
        let bytes = fs::read(dir.join(&listed.file)).expect("a segment file");
        for line in bytes.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
            match serde_json::from_slice(line).expect("a log entry") {
                LogEntry::Checkpoint(checkpoint) => after = Some(checkpoint.seq),
                LogEntry::Signer(_) => after = None,
                LogEntry::Pq(_) => sealed.extend(after.take()),
                LogEntry::Command(_) | LogEntry::Withdrawal(_) | LogEntry::Mac(_) | LogEntry::Link(_) => {}
            }
        }
    }
    sealed
}

/// Removes from the log directory `dir` every segment file before the one holding seq `seq`, leaving the manifest
/// listing them, as a host that keeps only the segments from a daily snapshot's on does. How many it removed.
#[cfg(test)]
pub(crate) fn remove_segments_before(dir: &Path, seq: u64) -> usize {
    let listed = crate::log::Manifest::load(dir).expect("the manifest").segments;
    let held = listed.iter().rposition(|segment| segment.first_seq <= seq).expect("a segment holds the seq");
    listed[..held].iter().for_each(|segment| fs::remove_file(dir.join(&segment.file)).expect("a segment file"));
    held
}

/// Replays a published log whose checkpoint signer changes at signer epochs the vault records,
/// given an independently verified attestation for each signer: every checkpoint and every typed
/// withdrawal must be one of `attested`, unlike `replay_path_with_trust`'s single pinned signer. The
/// command seals are checked as `seals` says.
/// Error cases:
/// - log, root, signature, or domain validation fails, or a checkpoint or typed withdrawal names
///   no attested signer
pub fn replay_path_with_attested(
    path: &Path,
    domain: Option<CheckpointDomain>,
    attested: BTreeSet<AccountId>,
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    replay_path_with_attested_expecting(path, domain, attested, (seals, Vec::new()), &Identities::new())
}

/// `replay_path_with_attested`, requiring the ML-DSA seals of each signer `identities` names a key for.
/// Error cases:
/// - as `replay_path_with_attested`, or the log's seals do not cover it
pub(crate) fn replay_path_with_attested_expecting(
    path: &Path,
    domain: Option<CheckpointDomain>,
    attested: BTreeSet<AccountId>,
    (seals, fill): (SealChecks, Vec<crate::availability::published::Published>),
    identities: &Identities,
) -> anyhow::Result<Replayed> {
    let mut replay = Replay::with_attested(domain, attested.clone()).expecting(identities);
    replay.fill_from(fill);
    replay_attested(path, replay, attested, seals)
}

/// Replays a copy of another node's log, which an archive or a predecessor supplied, as
/// `replay_path_with_attested` does in `domain`, and every command must carry a seal by one of
/// `attested` (`Replay::copy`, and `require_attested` for the tail no checkpoint covers): a copy that
/// dropped or replaced a seal is refused, so a copy that replays commits to its writer's cumulative
/// command prefix. Every seal is checked in full, ahead of the replay by `workers`, since the prefix
/// reads each seal's bytes. The signers `identities` names have their `pq` seals required under the keys it gives,
/// from outside the copy (`Replay::expecting`).
/// Error cases:
/// - as `replay_path_with_attested`, or a command carries no seal by one of `attested`
pub(crate) fn replay_copy(
    path: &Path,
    domain: CheckpointDomain,
    attested: BTreeSet<AccountId>,
    (workers, identities): (ReplayWorkers, &Identities),
) -> anyhow::Result<Replayed> {
    let replay = Replay::copy(domain, attested.clone()).expecting(identities);
    replay_attested(path, replay, attested, SealChecks::Every(workers))
}

/// `replay_copy` of the copy in the log directory at `path`, going on from `start`, a daily snapshot whose
/// checkpoint the copy holds, when one is given: the copy is read only from that checkpoint on
/// (`Replay::replay_after`), so its segments before it need not be on this host, and what follows is checked as
/// `replay_copy` checks a whole copy. A snapshot the replay cannot go on from at all (`SnapshotRefused`) is paged
/// as Warning `snapshot_start_refused`, and the whole copy replays instead. With the seq of the snapshot's
/// checkpoint the replay went on from, or none for a replay of the whole copy.
/// Error cases:
/// - as `replay_copy`, or the copy holds another entry than the snapshot's checkpoint at its offset
pub(crate) fn replay_copy_from(
    start: Option<Signed>,
    path: &Path,
    domain: CheckpointDomain,
    attested: BTreeSet<AccountId>,
    (workers, identities): (ReplayWorkers, &Identities),
) -> anyhow::Result<(Replayed, Option<u64>)> {
    let Some(start) = start else {
        return replay_copy(path, domain, attested, (workers, identities)).map(|replayed| (replayed, None));
    };
    let (file, seq) = (start.path.clone(), start.snapshot.offset.seq);
    let replay = Replay::copy(domain, attested.clone()).expecting(identities);
    match replay.replay_after(start, path, SealChecks::Every(workers), |_| Ok(())) {
        Ok((replay, _)) => Ok((attested_end(replay.finish(), path, &attested)?, Some(seq))),
        Err(refused) if refused.is::<SnapshotRefused>() => {
            warn!(
                alert = "snapshot_start_refused",
                seq,
                "the replay of the copy does not go on from daily snapshot {}: {refused:#}; the whole copy replays",
                file.display()
            );
            replay_copy(path, domain, attested, (workers, identities)).map(|replayed| (replayed, None))
        }
        Err(refused) => Err(refused),
    }
}

/// Runs `replay`, an attested replay of `attested`, over the log at `path`, its command seals checked
/// as `seals` says.
/// Error cases:
/// - as `replay_path_with_attested`
fn replay_attested(
    path: &Path,
    mut replay: Replay,
    attested_set: BTreeSet<AccountId>,
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    let found = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?;
    replay.check_ahead(path, seals);
    let read = if found.is_dir() {
        SegmentedLog::open_ahead_paired(path, replay.pairing(), |entry| replay.apply(&entry)).map(drop)
    } else {
        log::read_file_ahead(path, |entry| replay.apply(&entry))
    };
    let read = read.and_then(|()| replay.fill_after_end());
    replay.settled(read)?;
    attested_end(replay.finish(), path, &attested_set)
}

/// `replayed`, an attested replay of `attested` over the log at `path`, once it holds a command and a
/// checkpoint, and no command after its last checkpoint lacks a seal by one of `attested`.
/// Error cases:
/// - it holds no command or no checkpoint, or its tail is not sealed by one of `attested` (`require_attested`)
fn attested_end(replayed: Replayed, path: &Path, attested: &BTreeSet<AccountId>) -> anyhow::Result<Replayed> {
    ensure!(replayed.commands > 0, "{} holds no command", path.display());
    ensure!(replayed.checkpoints > 0, "{} holds no checkpoint, so nothing in it is verified", path.display());
    // No attested key authenticated a command tail after the last checkpoint: an unsealed
    // append must not pass as verified.
    replayed.origin.require_attested(attested)?;
    Ok(replayed)
}

/// Replays one exact finalized prefix with independently authenticated historical authorities, its
/// command seals checked as `seals` says.
/// Error cases:
/// - log, root, signature, authority, parent continuity, or finalized anchor validation fails
#[cfg(test)]
pub(crate) fn replay_path_with_authorities(
    path: &Path,
    domain: CheckpointDomain,
    trusted: (AccountId, &Identities),
    parent: crate::log::CheckpointParent,
    authorities: crate::checkpoints::SignerHistory,
    seals: SealChecks,
) -> anyhow::Result<Replayed> {
    let fill = (Vec::new(), Default::default(), None);
    replay_path_with_authorities_filling(path, domain, trusted, (parent, authorities), seals, fill)
}

/// `replay_path_with_authorities`, taking the commands the log lacks from `fill`, ranges published on chain
/// (`Replay::fill_from`), and those that go on from its end (`Replay::fill_after_end`): an anchor whose checkpoint entry
/// a gap lacks stands where the next command's seal proved its root, or where the replay ends at its root. A checkpoint
/// the log lacks is held to the prefix and stamp `recorded` holds for it, the store's (`Replay::hold_to_records`), and
/// one covering exactly the store's interval cap `max_interval` over an earlier checkpoint may be a fallback link
/// (`Replay::hold_to_cap`).
/// Error cases:
/// - as `replay_path_with_authorities`, or the log lacks a command no range holds
pub(crate) fn replay_path_with_authorities_filling(
    path: &Path,
    domain: CheckpointDomain,
    (signer, identities): (AccountId, &Identities),
    (parent, authorities): (crate::log::CheckpointParent, crate::checkpoints::SignerHistory),
    seals: SealChecks,
    (fill, recorded, max_interval): (Vec<crate::availability::published::Published>, Recorded, Option<u64>),
) -> anyhow::Result<Replayed> {
    let found = fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?;
    let mut replay = Replay::with_recovery(Some(domain), Some(signer), parent).expecting(identities);
    replay.set_authorities(authorities)?;
    replay.fill_from(fill);
    replay.hold_to_records(recorded);
    replay.hold_to_cap(max_interval);
    replay.check_ahead(path, seals);
    let pairing = replay.pairing();
    let mut anchored = !parent.has_checkpoint;
    let mut visit = |entry: LogEntry| {
        // The anchor may be a rebuilt link, which the log holds after the commands since its seq.
        if let LogEntry::Checkpoint(cp)
        | LogEntry::Link(crate::log::LinkEntry { work: crate::checkpoints::Work { checkpoint: cp, .. }, .. }) =
            &entry
            && parent.has_checkpoint
            && cp.seq == parent.seq
        {
            ensure!(
                cp.root.parse::<engine_core::eip712::B256>()? == parent.root,
                "public log differs from the finalized vault anchor"
            );
            anchored = true;
        }
        replay.apply(&entry)
    };
    let read = if found.is_dir() {
        SegmentedLog::open_ahead_paired(path, pairing, &mut visit).map(drop)
    } else {
        log::read_file_ahead(path, &mut visit)
    };
    let read = read.and_then(|()| replay.fill_after_end());
    replay.settled(read)?;
    // An anchor whose checkpoint entry a gap lacks: the next command's seal proved its root, or the replay ends there
    // with the gap, at the store's record of it.
    let ended = replay.in_gap(parent.seq)
        && replay.engine.last_seq() == Some(parent.seq)
        && engine_core::eip712::B256::from(replay.engine.state_root()) == parent.root;
    if ended {
        replay.matches_record(parent.seq)?;
        replay.ended_at_anchor(parent.seq, parent.root)?;
    }
    anchored |= ended || replay.proved_checkpoint(parent.seq) == Some(parent.root);
    ensure!(anchored, "public log is shorter than or omits the finalized vault anchor");
    replay.ensure_superseded_continued()?;
    let replayed = replay.finish();
    replayed.origin.require_recovery(domain, signer)?;
    ensure!(replayed.commands > 0 && replayed.checkpoints > 0, "public log has no verified command/checkpoint");
    Ok(replayed)
}

/// The cumulative command prefix and stamp the checkpoint store records for each checkpoint a log lacks, by seq.
pub(crate) type Recorded = std::collections::BTreeMap<u64, (engine_core::eip712::B256, u64)>;

#[cfg(test)]
mod tests;
