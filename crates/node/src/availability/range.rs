//! A checkpoint's prefix points and the command entries of one of its ranges, read from a log on disk, as an
//! availability challenge names them: the points the walk the sequencer makes gives (`log::points`), checked against
//! the points root and prefix the log's own checkpoint entry signs, and the canonical bytes of each command between
//! two neighbouring points, which the contract rehashes.
//!
//! A checkpoint over a parent the log holds an entry for walks from that entry, where the counter starts again. One
//! over a parent the log holds no entry for walks from the last checkpoint entry before it, found by reading back in
//! doubling steps, or from the log's start when there is none. Such a parent is a promotion's fixed checkpoint, or a
//! rebuilt link, however many links its run holds before it.

use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;
use tokio::sync::watch;

use crate::log::points::{Point, Points};
use crate::log::{
    CheckpointParent, CheckpointV3, LogEntry, LogReader, Manifest, Offset, canonical_entry, extend_command_prefix,
    identity_of_bytes,
};

/// The first step back from an unheld parent when looking for the checkpoint entry before it.
const FIRST_STEP_BACK: u64 = 1 << 10;

/// A checkpoint the log holds, with its interval's points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Interval {
    pub seq: u64,
    pub parent: CheckpointParent,
    pub v3: CheckpointV3,
    pub points: Vec<Point>,
}

/// One command entry of a range: its seq, its canonical bytes and whether they hash in 64 KiB chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RangeEntry {
    pub seq: u64,
    pub bytes: Vec<u8>,
    pub chunked: bool,
}

/// Where a walk to a checkpoint's points starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// From the log's first command, the prefix before it zero.
    Genesis,
    /// From the checkpoint entry at `seq`, after which the prefix is `prefix`.
    Checkpoint { seq: u64, prefix: B256 },
}

impl Interval {
    /// The seq of the first command of the range from point `index`, and the seq of its last: the range runs from the
    /// command after the point's, or from seq zero when it is the prefix before any command, to the next point's.
    pub(crate) fn range(&self, index: usize) -> Option<(u64, u64)> {
        let (start, end) = (self.points.get(index)?, self.points.get(index + 1)?);
        let first = if start.seq == 0 && start.prefix == B256::ZERO { 0 } else { start.seq + 1 };
        Some((first, end.seq))
    }
}

/// Returns the checkpoint the log in `dir` holds at `seq`, with its interval's points. The checkpoint is an entry at
/// `seq` or a rebuilt link after it. The log may hold several at `seq`, such as a checkpoint an older release signed
/// past the cap and the link rebuilt there. Then the one whose points root is `points` is returned, or the first when
/// none is. Returns `None` when the log holds no v3 checkpoint at `seq`.
/// Error cases:
/// - the log cannot be read, or holds no checkpoint entry to start the walk from that is local
/// - the walk's prefix or points root differs from what the checkpoint entry signs
pub(crate) fn interval(
    dir: &Path,
    manifest: &watch::Receiver<Manifest>,
    seq: u64,
    points: Option<B256>,
) -> anyhow::Result<Option<Interval>> {
    let Some((parent, v3, link)) = checkpoint_at(dir, manifest, seq, points)? else { return Ok(None) };
    let start = start_for(dir, manifest, parent)?;
    let from = match start {
        Start::Genesis => Offset::start_of(0),
        Start::Checkpoint { seq, .. } => Offset::start_of(seq),
    };
    let reader = LogReader::open(dir, from, manifest.clone()).context("reading the log for the checkpoint's points")?;
    walk(entries(reader), start, (seq, parent, v3), link).map(Some)
}

/// How far a read of the log has got for a checkpoint that holds none with the points root it wants: the offset of the
/// last entry read, and whether a checkpoint with another points root was seen. A later read goes on from there, so a
/// copy that has not grown is not read again (`holds`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Scanned {
    read: Option<Offset>,
    other: bool,
    /// The entries read in all, counted by the tests.
    #[cfg(test)]
    pub entries: u64,
}

/// Returns whether the log in `dir` holds a v3 checkpoint at `seq` whose points root is `points`. It is `None` when the
/// log holds no v3 checkpoint at `seq`, and `Some(false)` when it holds only others there. A copy that trails may log
/// the one with `points` later, as a rebuilt link after the commands since its seq. The read goes on from where
/// `scanned` says an earlier one ended, so it takes only the entries appended since.
/// Error cases:
/// - the log cannot be read
pub(crate) fn holds(
    dir: &Path,
    manifest: &watch::Receiver<Manifest>,
    seq: u64,
    points: B256,
    scanned: &mut Scanned,
) -> anyhow::Result<Option<bool>> {
    let from = scanned.read.unwrap_or(Offset::start_of(seq));
    let reader = LogReader::open(dir, from, manifest.clone())?;
    holds_in(entries(reader), seq, points, scanned)
}

/// `holds` over `read`, the log's entries from `scanned`'s last on, which may repeat entries already read.
/// Error cases:
/// - `read` fails
fn holds_in(
    read: impl Iterator<Item = anyhow::Result<(Offset, LogEntry)>>,
    seq: u64,
    points: B256,
    scanned: &mut Scanned,
) -> anyhow::Result<Option<bool>> {
    for entry in read {
        let (offset, entry) = entry?;
        if scanned.read.is_some_and(|read| offset <= read) {
            continue;
        }
        scanned.read = Some(offset);
        #[cfg(test)]
        {
            scanned.entries += 1;
        }
        let checkpoint = match entry {
            LogEntry::Checkpoint(checkpoint) if offset.seq == seq && checkpoint.seq == seq => checkpoint,
            LogEntry::Link(link) if link.work.checkpoint.seq == seq => link.work.checkpoint,
            _ => continue,
        };
        let Some(v3) = checkpoint.v3 else { continue };
        if v3.points == points {
            return Ok(Some(true));
        }
        scanned.other = true;
    }
    Ok(scanned.other.then_some(false))
}

/// The entries of `interval`'s range from point `index`, read from the log in `dir`.
/// Error cases:
/// - the index names no range, the log cannot be read, or it lacks a command of the range
pub(crate) fn entries_of(
    dir: &Path,
    manifest: &watch::Receiver<Manifest>,
    interval: &Interval,
    index: usize,
) -> anyhow::Result<Vec<RangeEntry>> {
    let (first, last) = interval.range(index).context("the index names no range of the checkpoint")?;
    let reader = LogReader::open(dir, Offset::start_of(first), manifest.clone()).context("reading the range")?;
    let mut range = Vec::new();
    for entry in entries(reader) {
        let (offset, entry) = entry?;
        if offset.seq > last {
            break;
        }
        if let LogEntry::Command(command) = entry
            && command.sequenced.seq >= first
        {
            let (bytes, chunked) = canonical_entry(&command)?;
            range.push(RangeEntry { seq: command.sequenced.seq, bytes, chunked });
        }
    }
    let expected = last + 1 - first;
    ensure!(range.len() as u64 == expected, "the log holds {} of the range's {expected} commands", range.len());
    Ok(range)
}

/// The first range a copy holding the log in `dir` through `head` lacks of a checkpoint over the one at `parent`, or
/// over none: the points the copy's entries place after the parent and through `head`, counted as the sequencer
/// places them, every checkpoint entry among them, from the parent's point at index zero. When the copy's last entry
/// through `head` is a command at `head` with no point there, a checkpoint entry the copy lacks yet may still place
/// one, so it counts one more: the index errs only towards a later range, which the copy lacks too, and the second
/// value says it did. With `parent` at or past `head`, the first range.
/// Error cases:
/// - the copy cannot be read or a command encoded
pub(crate) fn first_missing(
    dir: &Path,
    manifest: &watch::Receiver<Manifest>,
    parent: Option<u64>,
    head: u64,
) -> anyhow::Result<(u32, bool)> {
    let low = parent.map_or(0, |parent| parent + 1);
    if head < low {
        return Ok((0, false));
    }
    let held = CheckpointParent { has_checkpoint: parent.is_some(), seq: parent.unwrap_or(0), root: B256::ZERO };
    let start = start_for(dir, manifest, held)?;
    let (mut points, mut prefix, after) = match start {
        Start::Genesis => (Points::from_start(), B256::ZERO, None),
        Start::Checkpoint { seq, prefix } => (Points::from_checkpoint(seq, prefix), prefix, Some(seq)),
    };
    let from = Offset::start_of(after.unwrap_or(0));
    let reader = LogReader::open(dir, from, manifest.clone()).context("reading the copy for the range it lacks")?;
    // The seq of the last command through `head`, while no checkpoint entry has followed it.
    let mut last_command = None;
    for entry in entries(reader) {
        let (offset, entry) = entry?;
        if offset.seq > head {
            break;
        }
        match entry {
            LogEntry::Command(command) if after.is_none_or(|after| command.sequenced.seq > after) => {
                let (bytes, chunked) = canonical_entry(&command)?;
                let identity = identity_of_bytes(&bytes, chunked);
                prefix = B256::from(extend_command_prefix(prefix.0, identity.digest));
                points.command(command.sequenced.seq, prefix, identity.len);
                last_command = Some(command.sequenced.seq);
            }
            LogEntry::Checkpoint(checkpoint) if after.is_none_or(|after| offset.seq > after) => {
                points.checkpoint(checkpoint.seq, prefix);
                last_command = None;
            }
            _ => {}
        }
    }
    let placed = points.count_between(low, head);
    let unsure = last_command == Some(head) && points.latest() != Some(head);
    Ok((u32::try_from(placed + usize::from(unsure)).unwrap_or(u32::MAX), unsure))
}

/// Walks `entries`, which begin at `start`, to the checkpoint `target` names: its seq, its parent and the v3 fields
/// its entry signs. Every command extends the prefix and counts towards the next point, and every checkpoint entry
/// is a point, as the sequencer counts them. A rebuilt link, `link`, which the log holds after the commands since its
/// seq, stands right after its command.
/// Error cases:
/// - an entry cannot be read or encoded, the walk ends before the checkpoint, or its prefix or points root differs
///   from the entry's
pub(crate) fn walk(
    entries: impl Iterator<Item = anyhow::Result<(Offset, LogEntry)>>,
    start: Start,
    (seq, parent, v3): (u64, CheckpointParent, CheckpointV3),
    link: bool,
) -> anyhow::Result<Interval> {
    let (mut points, mut prefix, after) = match start {
        Start::Genesis => (Points::from_start(), B256::ZERO, None),
        Start::Checkpoint { seq, prefix } => (Points::from_checkpoint(seq, prefix), prefix, Some(seq)),
    };
    // The prefix at the parent's seq, which an unheld parent's point takes.
    let mut at_parent = None;
    for entry in entries {
        let (offset, entry) = entry?;
        match entry {
            LogEntry::Command(command) => {
                let at = command.sequenced.seq;
                if after.is_some_and(|after| at <= after) {
                    continue;
                }
                let (bytes, chunked) = canonical_entry(&command)?;
                let identity = identity_of_bytes(&bytes, chunked);
                prefix = B256::from(extend_command_prefix(prefix.0, identity.digest));
                points.command(at, prefix, identity.len);
                if parent.has_checkpoint && at == parent.seq {
                    at_parent = Some(prefix);
                }
                if link && at == seq {
                    return interval_at(&points, (seq, parent, v3), prefix, at_parent);
                }
            }
            LogEntry::Checkpoint(checkpoint) if after.is_none_or(|after| offset.seq > after) => {
                if checkpoint.seq == seq && !link {
                    return interval_at(&points, (seq, parent, v3), prefix, at_parent);
                }
                points.checkpoint(checkpoint.seq, prefix);
            }
            _ => {}
        }
    }
    bail!("the log ends before the checkpoint at seq {seq}")
}

/// The interval of the checkpoint `(seq, parent, v3)` from the points a walk holds where it stands, at the checkpoint's
/// seq with the prefix `prefix`, `at_parent` being the prefix the walk passed at the parent's seq.
/// Error cases:
/// - the prefix or the points root differs from the checkpoint's, or the points are not held
fn interval_at(
    points: &Points,
    (seq, parent, v3): (u64, CheckpointParent, CheckpointV3),
    prefix: B256,
    at_parent: Option<B256>,
) -> anyhow::Result<Interval> {
    ensure!(prefix == v3.prefix, "the walk's prefix at the checkpoint differs from the one it signs");
    let found = points.of(parent, seq, prefix, |at| (at == parent.seq).then_some(at_parent).flatten())?;
    ensure!(
        crate::log::points::root(&found) == v3.points,
        "the walk's points root differs from the one the checkpoint signs"
    );
    Ok(Interval { seq, parent, v3, points: found })
}

/// Returns the parent and v3 fields of the v3 checkpoint the log holds at `seq`, and whether it is a rebuilt link. A
/// link stands later in the log, where the gate took it. Of several at `seq`, the one whose points root is `points` is
/// returned, or the first when none is. Returns `None` when the log holds none.
/// Error cases:
/// - the log cannot be read
fn checkpoint_at(
    dir: &Path,
    manifest: &watch::Receiver<Manifest>,
    seq: u64,
    points: Option<B256>,
) -> anyhow::Result<Option<(CheckpointParent, CheckpointV3, bool)>> {
    let reader = LogReader::open(dir, Offset::start_of(seq), manifest.clone())?;
    let fields = |checkpoint: crate::log::Checkpoint, link: bool| {
        let parent = checkpoint.parent.unwrap_or(CheckpointParent { has_checkpoint: false, seq: 0, root: B256::ZERO });
        checkpoint.v3.map(|v3| (parent, v3, link))
    };
    let mut first = None;
    for entry in entries(reader) {
        let (offset, entry) = entry?;
        let found = match entry {
            LogEntry::Checkpoint(checkpoint) if offset.seq == seq && checkpoint.seq == seq => fields(checkpoint, false),
            LogEntry::Link(link) if link.work.checkpoint.seq == seq => fields(link.work.checkpoint, true),
            _ => continue,
        };
        if points.is_none() || found.as_ref().is_some_and(|(_, v3, _)| Some(v3.points) == points) {
            return Ok(found);
        }
        first = first.or(found);
    }
    Ok(first)
}

/// Where the walk to a checkpoint over `parent` starts: the log's start with no parent, the parent's own entry, or the
/// last checkpoint entry before an unheld parent, read back in doubling steps. A run of rebuilt links can reach far
/// past any fixed step back from its entry, so the steps go on until they find one or reach the log's start.
/// Error cases:
/// - the log cannot be read, or a checkpoint entry to start from carries no prefix
fn start_for(dir: &Path, manifest: &watch::Receiver<Manifest>, parent: CheckpointParent) -> anyhow::Result<Start> {
    start_back_from(parent, |from| Ok(entries(LogReader::open(dir, Offset::start_of(from), manifest.clone())?)))
}

/// `start_for` over `read`, which gives the log's entries from the command at a seq on.
/// Error cases:
/// - as `start_for`
fn start_back_from<I: Iterator<Item = anyhow::Result<(Offset, LogEntry)>>>(
    parent: CheckpointParent,
    mut read: impl FnMut(u64) -> anyhow::Result<I>,
) -> anyhow::Result<Start> {
    if !parent.has_checkpoint {
        return Ok(Start::Genesis);
    }
    let mut step = 0;
    loop {
        let from = parent.seq.saturating_sub(step);
        let mut last = None;
        for entry in read(from)? {
            let (offset, entry) = entry?;
            if offset.seq > parent.seq {
                break;
            }
            if let LogEntry::Checkpoint(checkpoint) = entry {
                let v3 = checkpoint
                    .v3
                    .with_context(|| format!("the checkpoint entry at {} carries no prefix", offset.seq))?;
                last = Some(Start::Checkpoint { seq: checkpoint.seq, prefix: v3.prefix });
            }
        }
        if let Some(start) = last {
            return Ok(start);
        }
        if from == 0 {
            return Ok(Start::Genesis);
        }
        step = if step == 0 { FIRST_STEP_BACK } else { step * 2 };
    }
}

/// `reader`'s entries, until the writer's flush frontier.
fn entries(mut reader: LogReader) -> impl Iterator<Item = anyhow::Result<(Offset, LogEntry)>> {
    std::iter::from_fn(move || reader.next_entry().transpose())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tests_support;
