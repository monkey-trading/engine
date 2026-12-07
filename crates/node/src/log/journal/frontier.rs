//! The enclave's recovery of its own log's tail. Every batch it writes ends with a journal MAC, written before the
//! batch's sync and only after its entries, so the entries after the last MAC its key verifies are a batch a crash
//! cut short, never acknowledged, or entries the host appended, which a quantum forger could seal with valid ECDSA.
//! Before its replay, recovery finds that frontier in the log's last segments and cuts the entries past it, unless an
//! anchor outside the log names a later seq: the posted log head, the vault's checkpoint, or the final checkpoint a
//! handover's sealed keys carry. Then it changes nothing and fails closed, for the operator.
//!
//! The walk to the frontier starts where the seal chain's link and the lines since the last MAC are known: at the
//! log's start, at a checkpoint an outside anchor names with its root, or at the command one of this enclave's `pq`
//! seals names, whose signature nobody without its key can make. From there it chains each command's link as a replay
//! does and takes each line's bytes (`lines`), and checks each MAC at its own offset over the link before it and the
//! lines it binds, and each end the sealed keys name, at its offset with the link after it and the lines through it:
//! a promoted member's copy, which it verified before it wrote anything there. It starts at the earliest such place
//! in the segments it reads, so it checks every MAC after it, and its frontier is such a MAC or end, never the place it
//! started, whose lines since the MAC before it only the MAC after it binds. In a run of this enclave's writes (`Run`) every
//! MAC is its own, so one that does not verify there ends the walk: the host wrote it, and the lines from the one
//! before it may hold others a copy of a MAC line would leave the next one binding. The replay that follows checks
//! every seal, and every MAC in the enclave's runs again, in the bytes it reads.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::journal::lines::Lines;
use crate::log::segments::list_segments;
use crate::log::{CheckpointDomain, JournalKey, JournalMac, LogEntry, Offset, offset_of, parse_line, read_lines};
use crate::sequencer::origin::tail::Tail;

/// How many of the newest segments the walk reads for a place to start: a segment the enclave writes holds a seal a
/// second, so the newest two hold one unless the log is from a release before the journal.
pub(crate) const SEGMENTS: usize = 3;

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

    /// Whether `mac`, read at `at` after the seal link `link`, is this enclave's (`macs`).
    pub(crate) fn macs(&self, mac: &JournalMac, at: Offset, link: B256) -> bool {
        macs(self.key, self.domain, mac, at, link)
    }
}

/// Whether `mac`, read at `at` after the seal link `link`, is under `key` in `domain`: over the lines its read found
/// before it, or over none (`B256::ZERO`), as the enclave makes one when it could not know them, which binds its place
/// and link alone (`Sequencer::mac_at`). A MAC whose lines its read could not know verifies only so.
fn macs(key: &JournalKey, domain: CheckpointDomain, mac: &JournalMac, at: Offset, link: B256) -> bool {
    mac.lines.is_some_and(|lines| key.verifies(mac, domain, at, link, lines))
        || key.verifies(mac, domain, at, link, B256::ZERO)
}

/// This enclave's journal key, deployment and address, which its own recovery's replay holds the MACs in each run of
/// its writes to (`Run`), and the ends the sealed keys name, from which it writes.
#[derive(Clone, Debug)]
pub(crate) struct OwnJournal {
    pub key: JournalKey,
    pub domain: CheckpointDomain,
    pub signer: AccountId,
    /// Ends of the log, by the offset of their last entry and the seal link after it (`Anchors::ends`).
    pub ends: Vec<(Offset, B256)>,
}

impl OwnJournal {
    /// Whether `mac`, read at `at` after the seal link `link`, is this enclave's (`macs`).
    pub(crate) fn macs(&self, mac: &JournalMac, at: Offset, link: B256) -> bool {
        macs(&self.key, self.domain, mac, at, link)
    }
}

/// Where a read of the log stands in this enclave's writes: in a run of them from a command it sealed, a checkpoint it
/// signed, a MAC of its own or an end the sealed keys name, to a command or checkpoint of another's; and the first
/// `mac` line in such a run that did not verify. The enclave ends every batch it writes with a MAC, so every MAC in
/// its runs is its own, and one that does not verify is the host's: a copy of a MAC line it put after lines of its
/// own, from which the next MAC binds the lines.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Run {
    own: bool,
    broken: Option<Offset>,
}

impl Run {
    /// A run that `own` says stands in this enclave's writes, or not.
    pub(crate) fn starting(own: bool) -> Self {
        Self { own, broken: None }
    }

    /// Takes `entry`, read at `at`, in the runs of `signer`, `macs` saying whether a `mac` is its own. Returns whether
    /// it was a `mac` of its own (`Some(true)`), or one in its run that was not (`Some(false)`, the first noted).
    pub(crate) fn take(
        &mut self,
        entry: &LogEntry,
        at: Offset,
        signer: AccountId,
        macs: impl FnOnce(&JournalMac) -> bool,
    ) -> Option<bool> {
        match entry {
            LogEntry::Command(command) => self.own = command.seal.as_ref().is_some_and(|seal| seal.signer == signer),
            LogEntry::Checkpoint(checkpoint) => {
                self.own = checkpoint.signer.parse::<AccountId>().is_ok_and(|by| by == signer);
            }
            LogEntry::Mac(mac) if macs(mac) => {
                self.own = true;
                return Some(true);
            }
            // A MAC whose lines the read could not know, at the start of a read whose segments before it hold none,
            // binds nothing the read can check, and breaks nothing.
            LogEntry::Mac(mac) if self.own && mac.lines.is_some() => {
                self.broken = self.broken.or(Some(at));
                return Some(false);
            }
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
        None
    }

    /// Notes an end the sealed keys name: this enclave writes from it.
    pub(crate) fn at_end(&mut self) {
        self.own = true;
    }

    /// The first `mac` line in a run of this enclave's writes that did not verify.
    pub(crate) fn broken(&self) -> Option<Offset> {
        self.broken
    }
}

/// What outside the log vouches for in it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Anchors {
    /// Checkpoints, by seq and root: the vault's, and a handover's final one.
    pub checkpoints: Vec<(u64, B256)>,
    /// The highest seq an anchor names: those checkpoints', the posted log head's and those ends'.
    pub named: Option<u64>,
    /// Ends of the log the sealed keys name, by the offset of their last entry, the seal link after it and the digest
    /// of the lines through it (`journal::lines`): the copy a promoted member verified before its first write, which
    /// stands in for a MAC of its own there.
    pub ends: Vec<(Offset, B256, B256)>,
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
    /// The first `mac` line in a run of this enclave's writes that did not verify, if that is why.
    broken: Option<Offset>,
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
        if let Some(broken) = self.broken {
            return write!(
                f,
                "the replay's read of the log holds a journal MAC at {broken}, among this enclave's writes, that does not \
                 verify under its key over the lines before it: the host changed the log's lines"
            );
        }
        let ended = match self.tail.as_ref() {
            Tail::Mac { at, .. } => format!("a journal MAC at {at} that does not verify under this enclave's key"),
            Tail::Checkpoint { seq, .. } => format!("the checkpoint at seq {seq}, which no anchor names"),
            Tail::Seal(seal) => {
                format!("a pq seal of seq {}, which no journal MAC of this enclave's follows", seal.seq)
            }
            Tail::Start | Tail::Other => "an entry no journal MAC or seal follows".to_owned(),
        };
        write!(f, "the replay's read of the log ended at {ended}: the log changed after its tail was checked")
    }
}

impl std::error::Error for EndUnauthenticated {}

/// Where a replay's read of the log ended, as `authenticate_end` checks it.
pub(crate) struct ReadEnd<'a> {
    /// Its last entry.
    pub tail: &'a Tail,
    /// Its last entry's offset and the seal link after it.
    pub end: Option<(Offset, B256)>,
    /// The digest of the lines through its last one (`journal::lines`), if the read knew them.
    pub lines: Option<B256>,
    /// The first `mac` line in a run of this enclave's writes that did not verify (`Run`).
    pub broken: Option<Offset>,
}

/// Requires the end of a replay's read of the log, `read`, to bind every entry the replay applied to what `own` or
/// `anchors` authenticate, in the bytes the replay itself read: the log's start, or a snapshot's checkpoint, which its
/// signature binds; a MAC of `own`'s at its offset over the replay's seal link and the lines its read found before it;
/// an end the sealed keys name, at its offset with the replay's seal link and lines; or a checkpoint an anchor names
/// with its root, which the replay's state matched. The seal link chains every command since the last checkpoint, whose
/// root binds the state before it. A seal of `own`'s binds the commands before it but no line since the MAC before it,
/// so a read that ends on one does not stand. Every MAC in a run of `own`'s writes the read held must have verified,
/// so each binds the lines before it to the one before that. The read must also reach every end the sealed keys name:
/// a copy this enclave verified holds it, whatever the host cut after the start checked it.
/// Error cases:
/// - the read ended anywhere else, short of such an end, or held a MAC in `own`'s runs that does not verify
///   (`EndUnauthenticated`)
pub(crate) fn authenticate_end(read: &ReadEnd<'_>, own: &Own<'_>, anchors: &Anchors) -> Result<(), EndUnauthenticated> {
    let refused = |short_of, broken| EndUnauthenticated { tail: Box::new(read.tail.clone()), short_of, broken };
    let short_of = anchors.ends.iter().map(|(at, ..)| *at).find(|at| read.end.is_none_or(|(ended, _)| ended < *at));
    if short_of.is_some() {
        return Err(refused(short_of, None));
    }
    if read.broken.is_some() {
        return Err(refused(None, read.broken));
    }
    let named = read.end.zip(read.lines).is_some_and(|((at, link), lines)| anchors.ends.contains(&(at, link, lines)));
    let authenticated = named
        || match read.tail {
            Tail::Start => true,
            Tail::Mac { at, mac, link } => own.macs(mac, *at, *link),
            Tail::Checkpoint { seq, root } => anchors.names(*seq, root),
            // A seal binds the commands before it but not the lines since the MAC before it, which only the MAC after
            // it does: the walk stands at no seal, and a read that ends on one holds lines the host may have put there.
            Tail::Seal(_) | Tail::Other => false,
        };
    if authenticated { Ok(()) } else { Err(refused(None, None)) }
}

/// One complete line of the segments read: where it ends in its file, its offset, its entry, a `mac`'s with the digest
/// of the lines it binds (`JournalMac::lines`), and the digest of the lines through it, if the read knew them.
struct Line {
    file: usize,
    end: u64,
    offset: Offset,
    entry: LogEntry,
    through: Option<B256>,
}

/// Where the walk starts: the line whose link it knows, the link after it, and whether it stands in a run of this
/// enclave's writes (`Run`); `None` before the log's first line.
struct Start {
    line: Option<usize>,
    link: B256,
    own: bool,
}

/// Cuts the log in `dir` back to the last entry `own` wrote and verifies (see the module doc), unless an anchor names
/// a later seq. Returns the cut, if anything was past it.
/// Error cases:
/// - the log cannot be read, or the cut cannot be written
/// - a line read is no entry, an earlier segment ends mid-line, or an offset or a link does not follow
///   (`LogMalformed`), with nothing changed
/// - entries past the frontier and an anchor naming a seq after it or a checkpoint among them, or no MAC of `own`'s
///   that verifies after a place to start the walk in the segments here (`TailUnauthenticated`), with nothing changed
pub(crate) fn recover_tail(dir: &Path, own: &Own<'_>, anchors: &Anchors) -> anyhow::Result<Option<Cut>> {
    let files = list_segments(dir)?;
    let log_starts = files.first().is_some_and(|(seq, _)| *seq == 0);
    // The newest segments hold a place to start and a MAC after it but for small segments, or a quiet log's: the
    // window doubles back until it holds them, or every segment on this host.
    let mut window = SEGMENTS;
    let (first, lines, frontier) = loop {
        let first = files.len().saturating_sub(window);
        let before: Vec<&Path> = files[..first].iter().map(|(_, path)| path.as_path()).collect();
        let lines = read_window(&files[first..], Lines::before(&before, log_starts)).map_err(crate::log::classify)?;
        match find(&lines, own, anchors, first == 0 && log_starts).map_err(crate::log::classify)? {
            Some(frontier) => break (first, lines, Some(frontier)),
            None if first > 0 => window = window.saturating_mul(2),
            None => break (first, lines, None),
        }
    };
    let Some(last) = lines.last().map(|line| line.offset) else { return Ok(None) };
    let unauthenticated = |frontier| TailUnauthenticated { frontier, last, named: anchors.named };
    // A log none of whose entries this enclave wrote and verifies is no tail a crash left: one from a release before
    // the journal, unless an anchored checkpoint stands in it, or one whose MACs the host took away.
    let frontier = frontier.ok_or_else(|| unauthenticated(None))?;
    let after = lines[frontier].offset;
    // The log must hold every end the sealed keys name, a copy this enclave verified, even where it ends on a line the
    // walk binds and nothing past it needs a cut, as a host that cut it back to an anchored checkpoint leaves it.
    if let Some((end, ..)) = anchors.ends.iter().find(|(end, ..)| *end > after) {
        return Err(TailUnauthenticated { frontier: Some(after), last, named: Some(end.seq) }.into());
    }
    let entries = lines.len() - (frontier + 1);
    if entries == 0 {
        return Ok(None);
    }
    // A checkpoint an anchor names after the frontier, at its seq or later, is no tail to cut either: the host took the
    // MACs after it away.
    let anchored_after = lines[frontier + 1..].iter().any(|line| {
        matches!(&line.entry, LogEntry::Checkpoint(checkpoint) if anchors.names(checkpoint.seq, &checkpoint.root))
    });
    if anchored_after || anchors.named.is_some_and(|named| named > after.seq) {
        return Err(unauthenticated(Some(after)).into());
    }
    crate::log::truncate::cut_after(dir, &files, first + lines[frontier].file, lines[frontier].end)?;
    Ok(Some(Cut { after, through: last, entries }))
}

/// The complete lines of the segments in `window`, oldest first, with their offsets and the lines they bind, from
/// `seed`, the lines before the window; the last segment's torn last line, a write a crash cut short, is left out, as
/// `into_writer` drops it.
/// Error cases:
/// - a segment cannot be read, holds a line that is no entry, or an earlier one ends mid-line
fn read_window(window: &[(u64, PathBuf)], mut seed: Lines) -> anyhow::Result<Vec<Line>> {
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
            let mut entry = parse_line(n, line)?;
            let before = seed.take(line, matches!(entry, Some(LogEntry::Mac(_))));
            if let Some(LogEntry::Mac(mac)) = &mut entry {
                mac.lines = before;
            }
            if let Some(entry) = entry {
                let offset = offset_of(previous, &entry)?;
                previous = Some(offset);
                lines.push(Line { file, end, offset, entry, through: seed.digest() });
            }
            Ok(())
        })
        .with_context(|| format!("segment {}", path.display()))?;
    }
    Ok(lines)
}

/// The last line `own` verifies in the window `lines` (`walk`), from the earliest place to start in it whose lines
/// since the last MAC it knows, so every MAC after that place is checked; or, in a window that holds no seal of
/// `own`'s, a log from before the journal, the latest checkpoint an anchor names, when no MAC verifies after it. A
/// place to start is no frontier: the lines before a seal since the MAC before it are bound only by the MAC after it,
/// so the walk stands only where that MAC does, and a batch whose MAC is missing, never made durable, is cut back to
/// the MAC before it.
/// Error cases:
/// - a command's link cannot be computed
fn find(lines: &[Line], own: &Own<'_>, anchors: &Anchors, whole: bool) -> anyhow::Result<Option<usize>> {
    let log_start = whole.then_some(Start { line: None, link: B256::ZERO, own: false });
    let starts = (0..lines.len()).filter_map(|index| start_at(lines, index, own, anchors));
    let mut known =
        log_start.into_iter().chain(starts).filter(|start| start.line.is_none_or(|at| lines[at].through.is_some()));
    if let Some(start) = known.next()
        && let Some(frontier) = walk(lines, &start, own, anchors)?
    {
        return Ok(Some(frontier));
    }
    // A pq line naming `own`'s signer, verified or not, keeps the window from counting as one from before the journal.
    if lines.iter().any(|line| matches!(&line.entry, LogEntry::Pq(seal) if seal.signer == own.signer)) {
        return Ok(None);
    }
    Ok((0..lines.len()).rev().find(|at| {
        matches!(&lines[*at].entry, LogEntry::Checkpoint(checkpoint) if anchors.names(checkpoint.seq, &checkpoint.root))
    }))
}

/// A place the walk can start at `lines[index]`, whose line and every line before it the log's hash chains bind to
/// something outside the window's bytes: a checkpoint an anchor names with its root, or one of `own`'s seals that
/// follows the command it names with no command between, whose link and cumulative prefix the replay holds every
/// command before it to. A seal another command separates from the one it names starts nothing: the commands between
/// are covered by no seal.
fn start_at(lines: &[Line], index: usize, own: &Own<'_>, anchors: &Anchors) -> Option<Start> {
    match &lines[index].entry {
        LogEntry::Checkpoint(checkpoint) if anchors.names(checkpoint.seq, &checkpoint.root) => {
            let by_own = checkpoint.signer.parse::<AccountId>().is_ok_and(|by| by == own.signer);
            let link = checkpoint_link(checkpoint).ok()?;
            Some(Start { line: Some(index), link, own: by_own })
        }
        LogEntry::Pq(seal) if own.seals(seal) => {
            let before = lines[..index].iter().rev().find_map(|line| match &line.entry {
                LogEntry::Command(command) => Some(command.sequenced.seq),
                _ => None,
            });
            (before == Some(seal.seq)).then_some(Start { line: Some(index), link: seal.link, own: true })
        }
        _ => None,
    }
}

/// The last line after `start` the walk from it verifies: a MAC under `own`'s key over the link before it and the
/// lines since the MAC before it, at its offset, or a line at an end `anchors` names, with the link after it and the
/// lines through it; short of the first MAC in a run of `own`'s writes that does not verify (`Run`).
/// Error cases:
/// - a command's link cannot be computed
fn walk(lines: &[Line], start: &Start, own: &Own<'_>, anchors: &Anchors) -> anyhow::Result<Option<usize>> {
    let (mut frontier, mut link, mut run) = (None, start.link, Run::starting(start.own));
    let from = start.line.map_or(0, |line| line + 1);
    for (index, line) in lines.iter().enumerate().skip(from) {
        match &line.entry {
            LogEntry::Command(command) => link = command_link(link, command)?,
            LogEntry::Checkpoint(checkpoint) => link = checkpoint_link(checkpoint)?,
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
        match run.take(&line.entry, line.offset, own.signer, |mac| own.macs(mac, line.offset, link)) {
            Some(true) => frontier = Some(index),
            Some(false) => break,
            None => {}
        }
        if line.through.is_some_and(|through| anchors.ends.contains(&(line.offset, link, through))) {
            frontier = Some(index);
            run.at_end();
        }
    }
    Ok(frontier)
}

#[cfg(test)]
mod tests;
