//! `engine replay --snapshots`: a log replayed in ranges at once, split at the checkpoints its daily
//! snapshots name, those of a checkpoint past the log's last, or one the log does not hold at the snapshot's
//! offset, left out. The first range starts from an empty engine at the log's start; every other starts
//! from a snapshot (`daily_snapshots::load`), its resting-order index rebuilt from the accounts' orders, at
//! the checkpoint the log holds at the snapshot's offset, which must be the snapshot's own. Each range
//! applies that checkpoint first, which computes the snapshot's root over every key and compares it with
//! the checkpoint's (a fault naming the snapshot when they differ), checks its signature as any checkpoint's,
//! and restarts the seal chain there; then it replays strictly, as a whole-log replay does, through the
//! checkpoint where the next range starts, its seals checked as the caller says under the ML-DSA keys it names,
//! which the replay state a snapshot carries must meet (`Cover::resume`); only the range that ends the log requires
//! its signers' runs covered, so the cover across ranges is unchecked. The pass over the ranges then requires each
//! to start from the checkpoint the one before ended at and from the state it ended in, compared by the SHA-256 of
//! the whole state's encoding, which binds what the root leaves out too. A range from a snapshot that failed is
//! compared the same way before its own fault is reported, so a snapshot that differs from the state the
//! log reaches is blamed, not the fault it led its range to. So the ranges tile the log as one history, as
//! a whole-log replay applies it, and a snapshot's root check only fails a bad snapshot before its range
//! runs.
//!
//! Formats 3 and 4 of a daily snapshot also carry the replay state that a whole replay holds at the snapshot's
//! checkpoint (`daily_snapshots::carries_replay_state`). When any snapshot that can start a range is of one of those
//! formats, only such snapshots split the log. Each range is then an ordinary replay. A range from a snapshot goes on
//! from the snapshot's engine and replay state through `Replay::resume`, which checks the engine's root against the
//! checkpoint's. The range does not apply the checkpoint entry again. The pass also requires each range to start
//! from the replay state that the range before it ends with, and compares the two by `Carried::digest`. Each range
//! goes on from the state that the range before it ends in, so the last range's totals are the log's. The pass
//! therefore reads the command and checkpoint counts, the activations, the checkpoint signers and the deferred
//! approvals from the last range alone. In this mode, the pass checks no reference from a range's entries to an
//! earlier range. It checks no custody finality activation's legacy credits either.
//!
//! When no snapshot that can start a range carries the replay state, the ranges handle that state in another way.
//! Besides the engine, a sequential replay carries state across the checkpoint where a range starts. Each range
//! resets part of that state at the checkpoint:
//!
//! - the seal chain;
//! - the last command's unmatched approvals;
//! - under a trusted signer, the unauthenticated tail.
//!
//! The pass over the ranges' results in log order (`stitch`) handles the rest of that state. The pass applies
//! nothing and reads nothing from a snapshot. It combines the ranges' counts, checkpoint signers and activations.
//! It also checks what each range's entries refer to from before the range, which the range records in `Refs`:
//!
//! - The checkpoint that a typed payout in the range proves against must be a checkpoint of an earlier range, with
//!   the same root.
//! - A deferred approval that a withdrawal entry in the range releases must be one that an earlier range left
//!   unreleased.
//! - Each custody finality activation in the range must list the same legacy credits as the first range's ledger.
//!
//! The pass fails the replay when any of these checks fails.
//!
//! The ranges fold neither the command prefix nor checkpoint accounting, which only a node's start and checkpoint
//! work read; an audit's verdict reads neither.

#[cfg(test)]
pub(crate) mod fixture;
mod stitch;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod whole_tests;

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, ensure};
use engine_core::deposits::LegacyDeposit;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_core::{Engine, Fixed};

use crate::checkpoints::SignerHistory;
use crate::daily_snapshots;
use crate::log::SealChecks;
use crate::log::{self, Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, Offset, SegmentedLog, Stop};
pub use crate::sequencer::replay::ranges::stitch::Audited;
use crate::sequencer::replay::roots::RootMismatch;
use crate::sequencer::replay::{Identities, Replay, Replayed};

/// What a range's replay leaves to the pass over the ranges: entries that name what came before it.
#[derive(Debug, Default)]
pub(crate) struct Refs {
    /// The seq of the checkpoint the range starts at, or none for the range at the log's start.
    pub(crate) start: Option<u64>,
    /// The checkpoints typed payouts named from before the start: their seqs and roots.
    pub(crate) payouts: Vec<(u64, B256)>,
    /// The deferred approvals withdrawal entries released that a checkpoint at or before the start deferred.
    pub(crate) deferred: Vec<(u64, AccountId, Fixed, u64)>,
    /// The legacy credits each custody finality activation lists, which a whole replay checks against the
    /// ledger the commands before custody finality built.
    pub(crate) ledgers: Vec<Vec<LegacyDeposit>>,
}

/// Whom a replay trusts, as `engine replay`'s flags say.
pub(crate) enum Trust {
    /// One pinned signer, or none, in a deployment the log records or the caller names
    /// (`replay_path_with_trust`).
    Pinned { domain: Option<CheckpointDomain>, signer: Option<AccountId> },
    /// The independently attested signers, one per signer epoch (`replay_path_with_attested`).
    Attested { domain: Option<CheckpointDomain>, attested: BTreeSet<AccountId> },
    /// The vault's finalized anchor and signer history (`replay_path_with_authorities`): no range starts
    /// after the anchor, so the checkpoints a recovery chains by their signed parents fall in the last.
    Custody { domain: CheckpointDomain, signer: AccountId, parent: CheckpointParent, authorities: SignerHistory },
}

/// A range of the log: where it starts, a daily snapshot or the log's start, and the offset of the
/// checkpoint where the next range starts, if one does.
struct Range {
    start: Option<(Offset, PathBuf)>,
    end: Option<Offset>,
    /// Whether every range of the replay starts from a snapshot that carries the replay state: the range is
    /// then an ordinary replay, which folds the whole log's state, not one range's.
    whole: bool,
}

/// What one range's replay gives the pass.
pub(super) struct RangeReplayed {
    /// The range's replay, with the engine it ends in only for the range that ends the log: the pass reads
    /// no other, so each other's is dropped as its range ends.
    pub(super) replayed: Replayed,
    pub(super) refs: Option<Refs>,
    /// Whether the range held the vault's finalized anchor (custody trust only).
    pub(super) anchored: bool,
    /// Where a range from a snapshot starts: its checkpoint and the state the range applies the log to.
    pub(super) start: Option<Boundary>,
    /// The snapshot a range starts from.
    pub(super) file: Option<PathBuf>,
    /// Where a range the log goes on past ends: the checkpoint the next range starts at, and the state the
    /// range ends in there.
    pub(super) end: Option<Boundary>,
}

/// A checkpoint where one range ends and the next starts, and the SHA-256 of the whole state's encoding
/// there (`daily_snapshots::state_digest`), and, where the ranges are ordinary replays, the digest of the
/// replay state there (`Carried::digest`): the pass requires the two ranges to agree on all.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Boundary {
    pub(super) checkpoint: Checkpoint,
    pub(super) state: [u8; 32],
    pub(super) carried: Option<[u8; 32]>,
}

/// The context of a failed range from a daily snapshot: the snapshot and where it starts, so the pass can
/// check the start against where the range before ends before it reports the range's own fault.
#[derive(Debug)]
pub(super) struct FromSnapshot {
    pub(super) start: Boundary,
    pub(super) file: PathBuf,
}

impl std::fmt::Display for FromSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "from daily snapshot {}", self.file.display())
    }
}

impl Trust {
    /// A replay with this trust, expecting each of `identities`' ML-DSA keys (`Replay::expecting`), its roots computed
    /// ahead.
    /// Error cases:
    /// - the custody trust's signer history is invalid (`Replay::set_authorities`)
    fn replay(&self, identities: &Identities) -> anyhow::Result<Replay> {
        let replay = match self {
            Trust::Pinned { domain, signer } => Replay::with_trust(*domain, *signer),
            Trust::Attested { domain, attested } => Replay::with_attested(*domain, attested.clone()),
            Trust::Custody { domain, signer, parent, authorities } => {
                let mut replay = Replay::with_recovery(Some(*domain), Some(*signer), *parent);
                replay.set_authorities(authorities.clone())?;
                replay
            }
        };
        let mut replay = replay.expecting(identities);
        replay.check_roots_ahead();
        Ok(replay)
    }

    /// The checks a whole-log replay with this trust runs once it finishes, for one range of it.
    /// Error cases:
    /// - as the trust's whole-log replay: a checkpoint signer other than the pinned one, or a command
    ///   tail no trusted signer sealed
    fn check(&self, replayed: &Replayed) -> anyhow::Result<()> {
        match self {
            Trust::Pinned { signer: None, .. } => {}
            Trust::Pinned { signer: Some(signer), .. } => {
                replayed.origin.require_audit(*signer)?;
                ensure!(
                    replayed.checkpoint_signers.iter().all(|named| named == signer),
                    "checkpoint signer differs from trusted signer"
                );
            }
            Trust::Attested { attested, .. } => replayed.origin.require_attested(attested)?,
            Trust::Custody { domain, signer, .. } => replayed.origin.require_recovery(*domain, *signer)?,
        }
        Ok(())
    }

    /// The seq after which no range starts: the vault's finalized anchor under custody trust.
    fn last_start(&self) -> Option<u64> {
        match self {
            Trust::Custody { parent, .. } if parent.has_checkpoint => Some(parent.seq),
            Trust::Custody { .. } => Some(0),
            _ => None,
        }
    }
}

/// How many ranges `engine replay --snapshots` replays at once when not told: one for every two physical
/// cores, since a range keeps about one and a half busy (its apply, read and root threads) and holds an
/// engine of its own, and no more than one for every two cores this process may use; at least one.
pub fn default_jobs() -> NonZeroUsize {
    let usable = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    NonZeroUsize::new(num_cpus::get_physical().min(usable) / 2).unwrap_or(NonZeroUsize::MIN)
}

/// `engine replay --snapshots`: replays the log directory at `path` in ranges, from the daily snapshots in
/// `snapshots`, `jobs` at once, under one pinned signer or none, its seals checked as `checks` says and held to the
/// ML-DSA keys it names, as `replay_path_expecting` replays a whole log.
/// Error cases:
/// - as `replay_ranges`
pub fn replay_ranges_with_trust(
    path: &Path,
    snapshots: &Path,
    domain: Option<CheckpointDomain>,
    signer: Option<AccountId>,
    checks: (SealChecks, &Identities),
    jobs: NonZeroUsize,
) -> anyhow::Result<Audited> {
    replay_ranges(path, snapshots, Trust::Pinned { domain, signer }, checks, jobs)
}

/// `replay_ranges_with_trust` under the independently attested signers, one per signer epoch, as
/// `replay_path_with_attested_expecting` replays a whole log.
/// Error cases:
/// - as `replay_ranges`
pub fn replay_ranges_with_attested(
    path: &Path,
    snapshots: &Path,
    domain: Option<CheckpointDomain>,
    attested: BTreeSet<AccountId>,
    checks: (SealChecks, &Identities),
    jobs: NonZeroUsize,
) -> anyhow::Result<Audited> {
    replay_ranges(path, snapshots, Trust::Attested { domain, attested }, checks, jobs)
}

/// Replays the log directory at `path` in ranges at once, `jobs` at a time, split at the checkpoints of the daily
/// snapshots in `snapshots` that the log holds, as the module says, under `trust`, each range's seals checked as
/// `checks` says and held to the ML-DSA keys it names. A fault fails the replay as a whole-log replay would fail it:
/// the earliest range's, or the pass's at an entry before any later range's.
/// Error cases:
/// - `path` is not a log directory, its last checkpoint cannot be read (`log::last_checkpoint`), or
///   `snapshots` cannot be listed
/// - a range fails (`replay_range`), or the pass does (`stitch`)
/// - the log holds no command or no checkpoint, or, under custody trust, omits the finalized anchor
pub(crate) fn replay_ranges(
    path: &Path,
    snapshots: &Path,
    trust: Trust,
    checks: (SealChecks, &Identities),
    jobs: NonZeroUsize,
) -> anyhow::Result<Audited> {
    replay_ranges_from(&Engine::default, path, snapshots, trust, checks, jobs)
}

/// `replay_ranges` of a log whose first range starts from `base`'s engine, where a whole log's starts from
/// an empty one: a log a sequencer wrote after it took over a state no log holds (`Replay::seeded`), in a
/// test; `Engine::default` otherwise.
/// Error cases:
/// - as `replay_ranges`
pub(crate) fn replay_ranges_from(
    base: &(dyn Fn() -> Engine + Sync),
    path: &Path,
    snapshots: &Path,
    trust: Trust,
    checks: (SealChecks, &Identities),
    jobs: NonZeroUsize,
) -> anyhow::Result<Audited> {
    ensure!(path.is_dir(), "{} is not a log directory: a replay in ranges reads a segmented log", path.display());
    // A snapshot past the log's last checkpoint, as a node's newest is past an archive of its completed
    // segments, starts no range; nor does one of a checkpoint the log does not hold at its offset, as one a
    // node wrote in a tail it later set aside.
    let held = log::last_checkpoint(path)?.map(|checkpoint| checkpoint.seq);
    let bound = trust.last_start().map_or(held, |last| held.map(|held| held.min(last)));
    let candidates: Vec<(Offset, PathBuf)> = daily_snapshots::list(snapshots)?
        .into_iter()
        .filter(|(offset, _)| bound.is_some_and(|bound| offset.seq <= bound))
        .collect();
    let usable = run(&candidates, jobs, |(offset, file), _| holds(path, *offset, file));
    let (mut held, mut skipped): (Vec<(Offset, PathBuf, u32)>, Vec<PathBuf>) = (Vec::new(), Vec::new());
    for (usable, (offset, file)) in usable.into_iter().zip(candidates) {
        match usable? {
            None => skipped.push(file),
            Some(schema) => held.push((offset, file, schema)),
        }
    }
    // Snapshots of the formats that carry the replay state split the log alone when the directory holds any.
    let whole = held.iter().any(|(_, _, schema)| daily_snapshots::carries_replay_state(*schema));
    let mut starts: Vec<(Offset, PathBuf)> = Vec::new();
    for (offset, file, schema) in held {
        if (daily_snapshots::carries_replay_state(schema) || !whole)
            && starts.last().is_none_or(|(last, _)| offset.seq > last.seq)
        {
            starts.push((offset, file));
        }
    }
    let ends: Vec<Option<Offset>> = starts.iter().map(|(offset, _)| Some(*offset)).chain([None]).collect();
    let ranges: Vec<Range> = [None]
        .into_iter()
        .chain(starts.into_iter().map(Some))
        .zip(ends)
        .map(|(start, end)| Range { start, end, whole })
        .collect();
    let results = run(&ranges, jobs, |range, last| replay_range(path, (range, last), &trust, checks, base));
    let replayed = Audited { skipped, ..stitch::stitch(results, ranges.len(), &trust, whole)? };
    ensure!(replayed.commands > 0, "{} holds no command", path.display());
    ensure!(replayed.checkpoints > 0, "{} holds no checkpoint, so nothing in it is verified", path.display());
    Ok(replayed)
}

/// The format of the daily snapshot at `file` when the log directory at `path` holds at `offset` the
/// checkpoint it names; none when it holds another or the file's checkpoint does not read.
/// Error cases:
/// - the log cannot be read up to `offset` (`SegmentedLog::read_span_ahead`)
fn holds(path: &Path, offset: Offset, file: &Path) -> anyhow::Result<Option<u32>> {
    let Ok((schema, named)) = daily_snapshots::named(file) else { return Ok(None) };
    Ok(matches!(daily_snapshots::entry_at(path, offset)?, Some(LogEntry::Checkpoint(held)) if held == named)
        .then_some(schema))
}

/// Runs `replay` over each of `ranges`, told whether it is the last, on `jobs` threads, each taking the next
/// not yet taken, and gives their results in order, ending at the first that failed: once one fails, no
/// thread takes a later one, whose result the earlier fault makes moot.
fn run<R: Sync, T: Send>(
    ranges: &[R],
    jobs: NonZeroUsize,
    replay: impl Fn(&R, bool) -> anyhow::Result<T> + Sync,
) -> Vec<anyhow::Result<T>> {
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(usize::MAX);
    let results: Vec<Mutex<Option<anyhow::Result<T>>>> = ranges.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..jobs.get().min(ranges.len()) {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    if at >= ranges.len() || at > failed.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = replay(&ranges[at], at + 1 == ranges.len());
                    if result.is_err() {
                        failed.fetch_min(at, Ordering::Relaxed);
                    }
                    *results[at].lock().expect("no thread panics holding a result") = Some(result);
                }
            });
        }
    });
    let mut ordered = Vec::new();
    for result in
        results.into_iter().map_while(|result| result.into_inner().expect("no thread panics holding a result"))
    {
        let failed = result.is_err();
        ordered.push(result);
        if failed {
            break;
        }
    }
    ordered
}

/// Replays `range` of the log at `path` under `trust`, its seals checked as `checks` says and held to the ML-DSA keys
/// it names, `last` when it ends the log: from its snapshot's checkpoint, applied first over the snapshot's state, or
/// from the log's start, over `base`'s engine, through the checkpoint at its end, as the module says. A range from a
/// snapshot that fails once the snapshot has loaded carries `FromSnapshot` in its error.
/// Error cases:
/// - the snapshot does not load (`daily_snapshots::load`), or the log holds no checkpoint at its offset,
///   or another than the snapshot's, or its replay state carries another key than one `checks` names (`Replay::resume`)
/// - the log ends before the range's end checkpoint
/// - an entry fails replay (`Replay::apply`), or the range fails its trust's checks (`Trust::check`)
/// - a seal does not verify under its signer's key, or, when `last`, a run is not covered (`Replay::settled_through`)
fn replay_range(
    path: &Path,
    (range, last): (&Range, bool),
    trust: &Trust,
    checks: (SealChecks, &Identities),
    base: &(dyn Fn() -> Engine + Sync),
) -> anyhow::Result<RangeReplayed> {
    let mut started = None;
    let replayed = replay_span(path, (range, last), trust, checks, base, &mut started);
    replayed.map_err(|failed| match (started, &range.start) {
        (Some(start), Some((_, file))) => failed.context(FromSnapshot { start, file: file.clone() }),
        _ => failed,
    })
}

/// `replay_range`, setting `started` to the range's start once its snapshot has loaded.
/// Error cases:
/// - as `replay_range`
fn replay_span(
    path: &Path,
    (range, last): (&Range, bool),
    trust: &Trust,
    (seals, identities): (SealChecks, &Identities),
    base: &(dyn Fn() -> Engine + Sync),
    started: &mut Option<Boundary>,
) -> anyhow::Result<RangeReplayed> {
    let mut replay = trust.replay(identities)?;
    let from;
    let (mut first, mut start) = (None, None);
    match &range.start {
        None => {
            replay.engine = base();
            replay.range = (!range.whole).then(Refs::default);
            from = 0;
        }
        Some((offset, file)) => {
            let snapshot = daily_snapshots::load(file)?;
            let state = daily_snapshots::state_digest(&snapshot.engine)?;
            let carried = match (&snapshot.carried, range.whole) {
                (Some(carried), true) => Some(carried.digest()?),
                (None, true) => anyhow::bail!("daily snapshot {} carries no replay state", file.display()),
                (_, false) => None,
            };
            let boundary = Boundary { checkpoint: snapshot.checkpoint.clone(), state, carried };
            *started = Some(boundary.clone());
            if range.whole {
                let (engine, checkpoint) = (snapshot.engine, snapshot.checkpoint.clone());
                let carried = snapshot.carried.context("a snapshot of this range carries replay state")?;
                replay = replay
                    .resume(engine, carried, checkpoint, *offset)
                    .map_err(|failed| blame(failed, (offset, file)))?;
            } else {
                replay.engine = snapshot.engine;
                // A snapshot's commands all carry their events (`daily_snapshots::load` requires V27).
                replay.logs_events = true;
                replay.range = Some(Refs { start: Some(offset.seq), ..Refs::default() });
                // The checkpoint, applied first, restarts the seal chain at its link, where the checks ahead start.
                replay.origin.link = crate::log::command_seal::checkpoint_link(&snapshot.checkpoint)?;
                replay.origin.resume_cover(offset.seq, None, Default::default(), Default::default())?;
            }
            from = offset.seq;
            first = Some((*offset, snapshot.checkpoint, file.clone()));
            start = Some(boundary);
        }
    }
    replay.check_ahead(path, seals);
    // A range that goes on from a snapshot's replay state stands for the checkpoint, which it does not apply.
    let mut at_start = range.whole && range.start.is_some();
    let custody_anchor = match trust {
        Trust::Custody { parent, .. } if parent.has_checkpoint => Some(*parent),
        _ => None,
    };
    let (mut at, mut ended, mut anchored) = (None, None, false);
    let read = SegmentedLog::read_span_ahead(path, from, |entry| {
        let offset = log::offset_of(at, &entry)?;
        at = Some(offset);
        if let Some((start, checkpoint, file)) = &first {
            if offset != *start {
                return Ok(());
            }
            let held = matches!(&entry, LogEntry::Checkpoint(held) if held == checkpoint);
            ensure!(held, "the log holds another entry at {start} than daily snapshot {}'s checkpoint", file.display());
            first = None;
        }
        if let (Some(parent), LogEntry::Checkpoint(cp)) = (custody_anchor, &entry)
            && cp.seq == parent.seq
        {
            ensure!(cp.root.parse::<B256>()? == parent.root, "public log differs from the finalized vault anchor");
            anchored = true;
        }
        if std::mem::take(&mut at_start) {
            return Ok(());
        }
        replay.apply(&entry)?;
        if range.end == Some(offset) {
            ended = Some(entry);
            return Err(Stop.into());
        }
        Ok(())
    });
    if let Err(failed) = replay.settled_through(read, last) {
        return Err(match &range.start {
            Some(snapshot) => blame(failed, (&snapshot.0, &snapshot.1)),
            None => failed,
        });
    }
    if let Some((start, _, file)) = &first {
        anyhow::bail!("the log holds no checkpoint at {start}, which daily snapshot {} names", file.display());
    }
    let end = match (range.end, ended) {
        (None, _) => None,
        (Some(_), Some(LogEntry::Checkpoint(checkpoint))) => {
            let carried = if range.whole { Some(replay.carried()?.digest()?) } else { None };
            Some(Boundary { checkpoint, state: daily_snapshots::state_digest(&replay.engine)?, carried })
        }
        (Some(end), Some(_)) => anyhow::bail!("the log holds no checkpoint at {end}, where the next range starts"),
        (Some(end), None) => anyhow::bail!("the log ends before the checkpoint at {end} where the next range starts"),
    };
    if last && matches!(trust, Trust::Custody { .. }) {
        replay.ensure_superseded_continued()?;
    }
    let refs = replay.range.take();
    let mut replayed = replay.finish();
    trust.check(&replayed)?;
    if end.is_some() {
        drop(std::mem::take(&mut replayed.engine));
    }
    let file = range.start.as_ref().map(|(_, file)| file.clone());
    Ok(RangeReplayed { replayed, refs, anchored, start, file, end })
}

/// `failed`, a replay from the daily snapshot at `file` standing at `start`, naming the snapshot when the
/// fault is its state's root differing from its checkpoint's, which the range before verified.
fn blame(failed: anyhow::Error, (start, file): (&Offset, &Path)) -> anyhow::Error {
    match failed.downcast_ref::<RootMismatch>() {
        Some(mismatch) if mismatch.seq == start.seq => failed.context(format!(
            "daily snapshot {}'s state does not match the root of its checkpoint at {start}, which the log holds",
            file.display()
        )),
        _ => failed,
    }
}
