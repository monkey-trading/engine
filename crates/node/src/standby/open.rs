//! This module opens a copy of the log for appends, as the standby and a member's follower do.

use anyhow::ensure;

use super::chain::Chain;
use super::cut;
use crate::log::{LogEntry, LogWriter, Manifest, Offset, SegmentedLog};

/// Opens the copy for appends, with `empty` taking its entries as the copy's chain, finishing an
/// interrupted cut first: a crash during a takeover's or a replica's cut leaves a `takeover.json`
/// marker (`cut`), and re-running the truncation is idempotent, so the next start finishes the
/// surgery before following again. The copy is read from its last checkpoint, which its checks replayed, from a
/// daily snapshot or whole, so a start reads none of it before; one with no checkpoint is read whole, and one
/// whose oldest segments are only in the archive from the first command the segments on this host hold.
/// Error cases:
/// - the copy cannot be opened, or its links computed, or a marked cut cannot be finished
/// - the segments on this host hold no checkpoint, from which the copy's link is computed
pub(super) fn open_copy(
    dir: &std::path::Path,
    segment_commands: u64,
    empty: Chain,
) -> anyhow::Result<(LogWriter, Chain)> {
    cut::finish(dir)?;
    // A last checkpoint the segments here cannot give leaves the open below to read what they hold and say why.
    let last = crate::log::last_checkpoint(dir).ok().flatten().map(|checkpoint| Offset::start_of(checkpoint.seq));
    let open =
        |from: Option<Offset>| open_copy_replayed(dir, segment_commands, empty.clone(), from, || (), |_, _| Ok(()));
    let opened = open(last).or_else(|e| match e.downcast_ref::<crate::log::NotLocal>() {
        Some(crate::log::NotLocal { first_local: Some(first), .. }) => open(Some(Offset::start_of(*first))),
        _ => Err(e),
    });
    opened.map(|(writer, copied, ())| (writer, copied))
}

/// `open_copy`, also handing each entry to `apply` on what `fresh` starts each attempt with, and
/// reading the copy from the command at `from` when given, from its start otherwise: a replica
/// replays the copy as it is opened, with no second read. A read from a command takes the copy's
/// link from the first checkpoint after it, as the link restarts at each.
/// Error cases:
/// - as `open_copy`, or `apply` refuses an entry
/// - the copy holds no segment from `from` on (`SegmentedLog::open_from`), or no checkpoint after it
pub(super) fn open_copy_replayed<R>(
    dir: &std::path::Path,
    segment_commands: u64,
    empty: Chain,
    from: Option<Offset>,
    fresh: impl Fn() -> R,
    mut apply: impl FnMut(&mut R, &LogEntry) -> anyhow::Result<()>,
) -> anyhow::Result<(LogWriter, Chain, R)> {
    let mut open = |dir: &std::path::Path| {
        let (manifest_tx, _) = tokio::sync::watch::channel(Manifest::default());
        let mut copied = empty.clone();
        let mut replayed = fresh();
        let mut linked = false;
        let visit = |entry: LogEntry| {
            linked |= matches!(entry, LogEntry::Checkpoint(_));
            apply(&mut replayed, &entry)?;
            copied.record(entry)
        };
        let log = match from {
            Some(from) => SegmentedLog::open_from(dir, from, visit)?,
            None => SegmentedLog::open(dir, visit)?,
        };
        if let Some(from) = from {
            ensure!(linked, "the copy holds no checkpoint from {from} on, from which its link is computed");
        }
        anyhow::Ok((log.into_writer(segment_commands, manifest_tx)?, copied, replayed))
    };
    cut::finish(dir)?;
    open(dir)
}
