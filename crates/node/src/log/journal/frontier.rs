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
//! at its own offset over the link before it, and each end the sealed keys name, at its offset with the link after
//! it: a promoted member's copy, which it verified before it wrote anything there. The replay that follows checks
//! every seal and MAC it keeps.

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
use crate::sequencer::origin::tail::Tail;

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

impl Own<'_> {
    /// Whether `seal` is one of this enclave's, in its deployment, under its ML-DSA key.
    pub(crate) fn seals(&self, seal: &crate::log::PqSeal) -> bool {
        seal.signer == self.signer && seal.domain == self.domain && seal.verify(self.pq).is_ok()
    }
}

/// What outside the log vouches for in it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Anchors {
    /// Checkpoints, by seq and root: the vault's, and a handover's final one.
    pub checkpoints: Vec<(u64, B256)>,
    /// The highest seq an anchor names: those checkpoints', the posted log head's and those ends'.
    pub named: Option<u64>,
    /// Ends of the log the sealed keys name, by the offset of their last entry and the seal link after it: the copy a
    /// promoted member verified before its first write, which stands in for a MAC of its own there.
    pub ends: Vec<(Offset, B256)>,
}

impl Anchors {
    /// Whether an anchor names the checkpoint at `seq` with `root`, however the log spells it.
    fn names(&self, seq: u64, root: &str) -> bool {
        root.parse::<B256>().is_ok_and(|root| self.checkpoints.contains(&(seq, root)))
    }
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
        if let (Some(frontier), Some(named)) = (self.frontier, self.named)
            && frontier == self.last
        {
            return write!(
                f,
                "the log ends at {frontier}, short of seq {named}, which the sealed keys name as the end of the copy \
                 this enclave verified: entries it verified were cut"
            );
        }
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

/// A replay's read of the log that ended where nothing this enclave holds authenticates it, or short of an end the
/// sealed keys name: the host wrote the log after the start cut its tail (`recover_tail`) and before the replay read
/// it.
#[derive(Debug)]
pub(crate) struct EndUnauthenticated {
    tail: Box<Tail>,
    /// The end the sealed keys name that the read stopped short of, if that is why.
    short_of: Option<Offset>,
}

impl std::fmt::Display for EndUnauthenticated {
    /// What the read ended at.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(end) = self.short_of {
            return write!(
                f,
                "the replay's read of the log ended short of {end}, which the sealed keys name as the end of the copy \
                 this enclave verified: the log changed after its tail was checked"
            );
        }
        let ended = match self.tail.as_ref() {
            Tail::Mac { at, .. } => format!("a journal MAC at {at} that does not verify under this enclave's key"),
            Tail::Checkpoint { seq, .. } => format!("the checkpoint at seq {seq}, which no anchor names"),
            Tail::Seal(seal) => format!("a pq seal of seq {} that is not this enclave's", seal.seq),
            Tail::Start | Tail::Other => "an entry no journal MAC or seal follows".to_owned(),
        };
        write!(f, "the replay's read of the log ended at {ended}: the log changed after its tail was checked")
    }
}

impl std::error::Error for EndUnauthenticated {}

/// Requires the end of a replay's read of the log, `tail`, its last entry's offset and the seal link after it being
/// `end`, to bind every entry the replay applied to what `own` or `anchors` authenticate, in the bytes the replay
/// itself read: the log's start, or a snapshot's checkpoint, which its signature binds; a MAC of `own`'s at its offset
/// over the replay's seal link; an end the sealed keys name, at its offset with the replay's seal link; a checkpoint an
/// anchor names with its root, which the replay's state matched; or a seal of `own`'s over the replay's last command,
/// whose seal link and cumulative prefix the replay matched. The seal link chains every command since the last
/// checkpoint, whose root binds the state before it, and the prefix every command. The read must also reach every end
/// the sealed keys name: a copy this enclave verified holds it, whatever the host cut after the start checked it.
/// Error cases:
/// - the read ended anywhere else, or short of such an end (`EndUnauthenticated`)
pub(crate) fn authenticate_end(
    tail: &Tail,
    end: Option<(Offset, B256)>,
    own: &Own<'_>,
    anchors: &Anchors,
) -> Result<(), EndUnauthenticated> {
    let short_of = anchors.ends.iter().map(|(at, _)| *at).find(|at| end.is_none_or(|(read, _)| read < *at));
    if short_of.is_some() {
        return Err(EndUnauthenticated { tail: Box::new(tail.clone()), short_of });
    }
    let authenticated = end.is_some_and(|end| anchors.ends.contains(&end))
        || match tail {
            Tail::Start => true,
            Tail::Mac { at, mac, link } => own.key.verifies(mac, own.domain, *at, *link),
            Tail::Checkpoint { seq, root } => anchors.names(*seq, root),
            Tail::Seal(seal) => own.seals(seal),
            Tail::Other => false,
        };
    if authenticated { Ok(()) } else { Err(EndUnauthenticated { tail: Box::new(tail.clone()), short_of: None }) }
}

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
/// - a line read is no entry, an earlier segment ends mid-line, or an offset or a link does not follow
///   (`LogMalformed`), with nothing changed
/// - entries past the frontier and an anchor naming a seq after it, or no place to start the walk in the newest
///   segments (`TailUnauthenticated`), with nothing changed
pub(crate) fn recover_tail(dir: &Path, own: &Own<'_>, anchors: &Anchors) -> anyhow::Result<Option<Cut>> {
    let files = list_segments(dir)?;
    // The newest segments hold a place to start but for small segments, or a quiet log's: the window doubles back
    // until one is found or it holds the whole log.
    let mut window = SEGMENTS;
    let (first, lines, start) = loop {
        let first = files.len().saturating_sub(window);
        let lines = read_window(&files[first..]).map_err(crate::log::classify)?;
        let whole = first == 0 && files.first().is_some_and(|(seq, _)| *seq == 0);
        match start(&lines, own, anchors, whole) {
            Some(start) => break (first, lines, Some(start)),
            None if first > 0 => window = window.saturating_mul(2),
            None => break (first, lines, None),
        }
    };
    let Some(last) = lines.last().map(|line| line.offset) else { return Ok(None) };
    let unauthenticated = |frontier| TailUnauthenticated { frontier, last, named: anchors.named };
    // A log none of whose entries this enclave wrote is no tail a crash left: one from a release before the journal,
    // unless an anchored checkpoint stands in it.
    let start = start.ok_or_else(|| unauthenticated(None))?;
    let frontier = walk(&lines, &start, own, anchors).map_err(crate::log::classify)?;
    let frontier = frontier.ok_or_else(|| unauthenticated(None))?;
    let after = lines[frontier].offset;
    // The log must hold every end the sealed keys name, a copy this enclave verified, even where it ends on a line the
    // walk binds and nothing past it needs a cut, as a host that cut it back to an anchored checkpoint leaves it.
    if let Some((end, _)) = anchors.ends.iter().find(|(end, _)| *end > after) {
        return Err(TailUnauthenticated { frontier: Some(after), last, named: Some(end.seq) }.into());
    }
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

/// The latest place the walk can start, whose line and every line before it the log's hash chains bind to something
/// outside the window's bytes: a checkpoint an anchor names with its root, or one of `own`'s seals that follows the
/// command it names with no command between, whose link and cumulative prefix the replay holds every command before
/// it to; or, for a window that is the `whole` log, its start. A seal another command separates from the one it names
/// starts nothing: the commands between are covered by no seal.
fn start(lines: &[Line], own: &Own<'_>, anchors: &Anchors, whole: bool) -> Option<Start> {
    for (index, line) in lines.iter().enumerate().rev() {
        let found = match &line.entry {
            LogEntry::Checkpoint(checkpoint) if anchors.names(checkpoint.seq, &checkpoint.root) => {
                checkpoint_link(checkpoint).ok().map(|link| Start { line: Some(index), link })
            }
            LogEntry::Pq(seal) if own.seals(seal) => {
                let before = lines[..index].iter().rev().find_map(|line| match &line.entry {
                    LogEntry::Command(command) => Some(command.sequenced.seq),
                    _ => None,
                });
                (before == Some(seal.seq)).then_some(Start { line: Some(index), link: seal.link })
            }
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    whole.then_some(Start { line: None, link: B256::ZERO })
}

/// The last line the walk from `start` verifies: `start`'s own, a later MAC under `own`'s key over the link before it,
/// at its offset, or a later line at an end `anchors` names, with the link after it.
/// Error cases:
/// - a command's link cannot be computed
fn walk(lines: &[Line], start: &Start, own: &Own<'_>, anchors: &Anchors) -> anyhow::Result<Option<usize>> {
    let (mut frontier, mut link) = (start.line, start.link);
    let from = start.line.map_or(0, |line| line + 1);
    for (index, line) in lines.iter().enumerate().skip(from) {
        match &line.entry {
            LogEntry::Command(command) => link = command_link(link, command)?,
            LogEntry::Checkpoint(checkpoint) => link = checkpoint_link(checkpoint)?,
            LogEntry::Mac(mac) if own.key.verifies(mac, own.domain, line.offset, link) => frontier = Some(index),
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
        if anchors.ends.contains(&(line.offset, link)) {
            frontier = Some(index);
        }
    }
    Ok(frontier)
}

#[cfg(test)]
mod tests;
