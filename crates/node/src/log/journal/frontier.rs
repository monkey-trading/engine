//! The enclave's recovery of its own log's tail. Every batch it writes ends with a journal MAC, written before the
//! batch's sync and only after its entries, so the entries after the last MAC its key verifies are a batch a crash
//! cut short, never acknowledged, or entries the host appended, which a quantum forger could seal with valid ECDSA.
//! Before its replay, recovery finds that frontier in the log's last segments and cuts the entries past it, unless an
//! anchor outside the log names a later seq: the posted log head, the vault's checkpoint, or the final checkpoint a
//! handover's sealed keys carry. Then it changes nothing and fails closed, for the operator.
//!
//! The walk to the frontier starts where the seal chain's link is known: at the log's start, at a checkpoint an
//! outside anchor names with its root, or at the command one of this enclave's `pq` seals names, whose signature
//! nobody without its key can make. From there it chains each command's link as a replay does and checks each MAC
//! at its own offset over the link before it. The replay that follows checks every seal and MAC it keeps.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::segments::list_segments;
use crate::log::{CheckpointDomain, JournalKey, LogEntry, Offset, offset_of, parse_line, read_lines};

/// How many of the newest segments the walk reads for a place to start: a segment the enclave writes holds a seal a
/// second, so the newest two hold one unless the log is from a release before the journal.
pub(super) const SEGMENTS: usize = 3;

/// The enclave's keys and deployment, which its own MACs and seals verify under.
pub(crate) struct Own<'a> {
    pub key: &'a JournalKey,
    pub signer: AccountId,
    pub pq: &'a PqPublicKey,
    pub domain: CheckpointDomain,
}

/// What outside the log vouches for in it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Anchors {
    /// Checkpoints, by seq and root as the log writes it: the vault's, and a handover's final one.
    pub checkpoints: Vec<(u64, String)>,
    /// The highest seq an anchor names: those checkpoints' and the posted log head's.
    pub named: Option<u64>,
}

/// The tail recovery cut: the entries after `after`, which recovery verified, through `through`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    pub after: Offset,
    pub through: Offset,
    pub entries: usize,
}

/// A tail the enclave cannot tell from its own writes that an anchor outside the log names: recovery changes nothing.
#[derive(Debug)]
pub(crate) struct TailUnauthenticated {
    /// The last entry recovery verified, if any.
    pub frontier: Option<Offset>,
    /// The log's last entry.
    pub last: Offset,
    /// The highest seq an anchor names.
    pub named: Option<u64>,
}

impl std::fmt::Display for TailUnauthenticated {
    /// The range and the anchor.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.frontier {
            Some(frontier) => write!(f, "the log's entries after {frontier} through {}", self.last)?,
            None => write!(f, "the log's entries through {}", self.last)?,
        }
        f.write_str(" carry no journal MAC or seal of this enclave's")?;
        match self.named {
            Some(named) => write!(f, ", and an anchor outside the log names seq {named} among them"),
            None => f.write_str(", and no anchored checkpoint precedes them: a log from a release before the journal"),
        }
    }
}

impl std::error::Error for TailUnauthenticated {}

/// One complete line of the segments read: where it ends in its file, its offset and its entry.
struct Line {
    file: usize,
    end: u64,
    offset: Offset,
    entry: LogEntry,
}

/// Where the walk starts: the line whose link it knows, and the link after it; `None` before the log's first line.
struct Start {
    line: Option<usize>,
    link: B256,
}

/// Cuts the log in `dir` back to the last entry `own` wrote and verifies (see the module doc), unless an anchor names
/// a later seq. Returns the cut, if anything was past it.
/// Error cases:
/// - the log cannot be read, or the cut cannot be written
/// - entries past the frontier and an anchor naming a seq after it, or no place to start the walk in the newest
///   segments (`TailUnauthenticated`), with nothing changed
pub(crate) fn recover_tail(dir: &Path, own: &Own<'_>, anchors: &Anchors) -> anyhow::Result<Option<Cut>> {
    let files = list_segments(dir)?;
    let first = files.len().saturating_sub(SEGMENTS);
    let lines = read_window(&files[first..])?;
    let Some(last) = lines.last().map(|line| line.offset) else { return Ok(None) };
    let whole = first == 0 && files.first().is_some_and(|(seq, _)| *seq == 0);
    let unauthenticated = |frontier| TailUnauthenticated { frontier, last, named: anchors.named };
    // A log none of whose last entries this enclave wrote is no tail a crash left: one from a release before the
    // journal, unless an anchored checkpoint stands among them.
    let start = start(&lines, own, anchors, whole).ok_or_else(|| unauthenticated(None))?;
    let frontier = walk(&lines, &start, own)?.ok_or_else(|| unauthenticated(None))?;
    let after = lines[frontier].offset;
    let entries = lines.len() - (frontier + 1);
    if entries == 0 {
        return Ok(None);
    }
    if anchors.named.is_some_and(|named| named > after.seq) {
        return Err(unauthenticated(Some(after)).into());
    }
    crate::log::truncate::cut_after(dir, &files, first + lines[frontier].file, lines[frontier].end)?;
    Ok(Some(Cut { after, through: last, entries }))
}

/// The complete lines of the segments in `window`, oldest first, with their offsets; the last segment's torn last
/// line, a write a crash cut short, is left out, as `into_writer` drops it.
/// Error cases:
/// - a segment cannot be read, holds a line that is no entry, or an earlier one ends mid-line
fn read_window(window: &[(u64, PathBuf)]) -> anyhow::Result<Vec<Line>> {
    let mut lines = Vec::new();
    let mut previous = None;
    for (file, (_, path)) in window.iter().enumerate() {
        let newest = file + 1 == window.len();
        let input = BufReader::new(File::open(path).with_context(|| format!("opening {}", path.display()))?);
        let mut end = 0u64;
        read_lines(input, |n, line| {
            if !line.ends_with(b"\n") {
                ensure!(newest, "{} ends mid-line", path.display());
                return Ok(());
            }
            end += line.len() as u64;
            if let Some(entry) = parse_line(n, line)? {
                let offset = offset_of(previous, &entry)?;
                previous = Some(offset);
                lines.push(Line { file, end, offset, entry });
            }
            Ok(())
        })
        .with_context(|| format!("segment {}", path.display()))?;
    }
    Ok(lines)
}

/// The latest place the walk can start: a checkpoint an anchor names with its root, the command one of `own`'s seals
/// names, or, for a window that is the `whole` log, its start.
fn start(lines: &[Line], own: &Own<'_>, anchors: &Anchors, whole: bool) -> Option<Start> {
    let mut best: Option<Start> = None;
    for (index, line) in lines.iter().enumerate().rev() {
        if best.as_ref().is_some_and(|best| best.line.is_some_and(|start| index < start)) {
            break;
        }
        let found = match &line.entry {
            LogEntry::Checkpoint(checkpoint)
                if anchors.checkpoints.iter().any(|(seq, root)| *seq == checkpoint.seq && *root == checkpoint.root) =>
            {
                checkpoint_link(checkpoint).ok().map(|link| Start { line: Some(index), link })
            }
            LogEntry::Pq(seal)
                if seal.signer == own.signer && seal.domain == own.domain && seal.verify(own.pq).is_ok() =>
            {
                let command = lines[..index]
                    .iter()
                    .rposition(|line| matches!(&line.entry, LogEntry::Command(c) if c.sequenced.seq == seal.seq));
                command.map(|command| Start { line: Some(command), link: seal.link })
            }
            _ => None,
        };
        if let Some(found) = found
            && best.as_ref().is_none_or(|best| found.line > best.line)
        {
            best = Some(found);
        }
    }
    best.or_else(|| whole.then_some(Start { line: None, link: B256::ZERO }))
}

/// The last line the walk from `start` verifies: `start`'s own, or a later MAC under `own`'s key over the link before
/// it, at its offset.
/// Error cases:
/// - a command's link cannot be computed
fn walk(lines: &[Line], start: &Start, own: &Own<'_>) -> anyhow::Result<Option<usize>> {
    let (mut frontier, mut link) = (start.line, start.link);
    let from = start.line.map_or(0, |line| line + 1);
    for (index, line) in lines.iter().enumerate().skip(from) {
        match &line.entry {
            LogEntry::Command(command) => link = command_link(link, command)?,
            LogEntry::Checkpoint(checkpoint) => link = checkpoint_link(checkpoint)?,
            LogEntry::Mac(mac) if own.key.verifies(mac, own.domain, line.offset, link) => frontier = Some(index),
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
    }
    Ok(frontier)
}

#[cfg(test)]
mod tests;
