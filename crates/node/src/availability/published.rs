//! A range published on chain, read back: the publisher's publish calls, replayed as `Availability.publish` replays
//! them from the range's first point, each entry rehashed and the prefix extended to the range's last command, and
//! each entry parsed as a command whose canonical bytes are the ones published. A range that rehashes to the
//! checkpoint's committed prefix is the log's canonical copy of those commands; bytes the archive or a stream serves
//! at the same seqs that differ from it are another history's.
//!
//! Each range keeps the posting it was published for: the checkpoint's seq, its points root and when the vault took
//! it. A strike can refuse that posting while it is unsettled, and the range then binds nothing: the log at those
//! seqs may be another's.
//!
//! The files a watcher keeps hold one published range each, a canonical command entry a line, named
//! `<first seq>-<last seq>-<checkpoint seq>-<posted at>-<points root>-<challenge>.jsonl` and written whole or not at
//! all; `engine replay --published` checks a log against them.

use std::path::Path;

use alloy::sol_types::SolCall;
use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;

use crate::availability::chain::{Challenge, publishCall};
use crate::availability::pieces::{Piece, parse};
use crate::log::{
    COMMAND_CHUNK, CommandEntry, LogEntry, SegmentedLog, canonical_entry, extend_command_prefix, identity_of_bytes,
};

/// A range read back from chain: its commands, from the one at `first_seq`, the posting it was published for and the
/// challenge whose answer it is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Published {
    pub first_seq: u64,
    pub entries: Vec<CommandEntry>,
    pub origin: Origin,
    pub challenge: u64,
}

/// A publication that stands on chain, its prefix the committed one, with an entry that is not the canonical command
/// at its seq: the checkpoint commits to a log that cannot replay.
#[derive(Debug)]
pub(crate) struct Unparsable {
    pub seq: u64,
    pub reason: String,
}

impl std::fmt::Display for Unparsable {
    /// The seq and why its entry does not parse.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the standing publication's entry at seq {} is not its command: {}", self.seq, self.reason)
    }
}

impl std::error::Error for Unparsable {}

/// The posting a range was published for: the checkpoint at `seq` with points root `points`, as the vault took it at
/// `posted_at`, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Origin {
    pub seq: u64,
    pub posted_at: u64,
    pub points: B256,
}

impl Origin {
    /// The posting `challenge` names.
    pub(crate) fn of(challenge: &Challenge) -> Self {
        Self { seq: challenge.seq, posted_at: challenge.postedAt, points: B256::from(challenge.points.0) }
    }
}

/// A publication being replayed: the prefix after its last whole entry, the bytes of the open entry and whether it
/// hashes whole, and the entries taken.
struct Replay {
    prefix: B256,
    open: Vec<u8>,
    whole: bool,
    chunks: usize,
    entries: Vec<Vec<u8>>,
}

impl Published {
    /// The last command's seq.
    pub(crate) fn last_seq(&self) -> u64 {
        self.first_seq + self.entries.len() as u64 - 1
    }

    /// The command at `seq`, if the range holds it.
    pub(crate) fn at(&self, seq: u64) -> Option<&CommandEntry> {
        seq.checked_sub(self.first_seq).and_then(|i| self.entries.get(i as usize))
    }

    /// The file the range is kept in, which names its seqs, its origin and its challenge.
    pub(crate) fn file_name(&self) -> String {
        let Origin { seq, posted_at, points } = self.origin;
        let (first, last, challenge) = (self.first_seq, self.last_seq(), self.challenge);
        format!("{first}-{last}-{seq}-{posted_at}-{}-{challenge}.jsonl", hex::encode(points.0))
    }

    /// Writes the range into `dir`, a canonical entry a line, through a temporary file synced and renamed into place,
    /// so a crash leaves the whole file or none.
    /// Error cases:
    /// - the directory or the file cannot be written, or an entry cannot be encoded
    pub(crate) fn write(&self, dir: &Path) -> anyhow::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let mut text = Vec::new();
        for entry in &self.entries {
            text.extend_from_slice(&canonical_entry(entry)?.0);
            text.push(b'\n');
        }
        let path = dir.join(self.file_name());
        let staged = path.with_extension("staged");
        let mut file = std::fs::File::create(&staged).with_context(|| format!("creating {}", staged.display()))?;
        file.write_all(&text)
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing {}", staged.display()))?;
        std::fs::rename(&staged, &path).with_context(|| format!("moving {} into place", staged.display()))
    }

    /// Removes the range's file from `dir`, if it is there.
    /// Error cases:
    /// - the file cannot be removed
    pub(crate) fn remove(&self, dir: &Path) -> anyhow::Result<()> {
        let path = dir.join(self.file_name());
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// The ranges published on chain a copy is held to, shared between the watcher that reads them back and the copy's
/// chain, which refuses a command at a published seq that differs from the published one.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ranges(std::sync::Arc<std::sync::RwLock<Vec<Published>>>);

impl Ranges {
    /// Adds `range`, unless it is held already.
    pub(crate) fn add(&self, range: Published) {
        let mut ranges = self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !ranges.iter().any(|held| held.first_seq == range.first_seq && held.origin == range.origin) {
            ranges.push(range);
        }
    }

    /// Whether a range from `first` published for `origin` is held.
    pub(crate) fn holds(&self, first: u64, origin: Origin) -> bool {
        let ranges = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        ranges.iter().any(|held| held.first_seq == first && held.origin == origin)
    }

    /// Whether a range kept in the file `name` is held.
    pub(crate) fn holds_file(&self, name: &str) -> bool {
        let ranges = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        ranges.iter().any(|held| held.file_name() == name)
    }

    /// The origins of the ranges held, each once.
    pub(crate) fn origins(&self) -> Vec<Origin> {
        let ranges = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut origins: Vec<Origin> = ranges.iter().map(|range| range.origin).collect();
        origins.sort();
        origins.dedup();
        origins
    }

    /// Takes out the ranges published for `origin`, returning them.
    pub(crate) fn retire(&self, origin: Origin) -> Vec<Published> {
        let mut ranges = self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (retired, kept) = std::mem::take(&mut *ranges).into_iter().partition(|range| range.origin == origin);
        *ranges = kept;
        retired
    }

    /// The published command at `seq`, if a range holds it.
    pub(crate) fn at(&self, seq: u64) -> Option<CommandEntry> {
        let ranges = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        ranges.iter().find_map(|range| range.at(seq).cloned())
    }

    /// The part from `seq` on of a range held that holds `seq`, which a copy holding the range's earlier commands
    /// goes on with.
    pub(crate) fn from(&self, seq: u64) -> Option<Published> {
        let ranges = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let range = ranges.iter().find(|range| range.at(seq).is_some())?;
        let skipped = usize::try_from(seq - range.first_seq).ok()?;
        Some(Published { first_seq: seq, entries: range.entries[skipped..].to_vec(), ..range.clone() })
    }

    /// Whether every seq from `first` through `last` is published.
    pub(crate) fn hold(&self, first: u64, last: u64) -> bool {
        let ranges = self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        (first..=last).all(|seq| ranges.iter().any(|range| range.at(seq).is_some()))
    }
}

/// Reads back the range challenge `id`, bounded as `challenge` holds it, from `inputs`, the publisher's calls to the
/// contract in chain order: calls for other challenges are passed over, a call the contract would refuse whole changes
/// nothing, a publication that ends on another prefix is discarded as the contract discards it, and the first that
/// stands is the range.
/// Error cases:
/// - no publication in `inputs` stands
/// - a standing one holds an entry that does not parse as the command at its seq or whose canonical bytes differ from
///   those published (`Unparsable`)
pub(crate) fn read_back(id: u64, challenge: &Challenge, inputs: &[impl AsRef<[u8]>]) -> anyhow::Result<Published> {
    let origin = Origin::of(challenge);
    ensure!(challenge.bounded, "challenge {id} names no range yet");
    let (first, last) = (challenge.firstSeq, challenge.endSeq);
    let (start, end) = (B256::from(challenge.startPrefix.0), B256::from(challenge.endPrefix.0));
    let count = last + 1 - first;
    let mut replay = Replay::from(start);
    for input in inputs {
        let Ok(call) = publishCall::abi_decode(input.as_ref()) else { continue };
        if call.id != alloy::primitives::U256::from(id) {
            continue;
        }
        let Ok(pieces) = parse(&call.pieces) else { continue };
        // The call applies whole or not at all, as a transaction does: it is checked whole before any piece is taken,
        // so a refused one hashes nothing and each byte is hashed once.
        if !replay.fits(&pieces, count) {
            continue;
        }
        for piece in &pieces {
            replay.take(piece.whole(), piece.ends(), piece.data)?;
        }
        if replay.entries.len() as u64 == count {
            if replay.prefix == end {
                return parsed(first, replay.entries, origin).map(|range| Published { challenge: id, ..range });
            }
            replay = Replay::from(start);
        }
    }
    bail!("no publication of challenge {id}'s range stands in its publisher's calls")
}

/// Checks the log at `path`, a directory or a single file, against the published ranges in `published`: each command
/// the log holds at a published seq must have the published canonical bytes. Returns how many commands it compared.
/// Error cases:
/// - a published file or the log cannot be read, or a command differs from the published one at its seq
pub(crate) fn check_log(path: &Path, published: &Path) -> anyhow::Result<usize> {
    let mut checker = Checker::new(read_dir(published)?);
    let mut visit = |entry: LogEntry| checker.check(&entry);
    if std::fs::metadata(path).with_context(|| format!("no readable log at {}", path.display()))?.is_dir() {
        // A segment the log lacks between two it holds is passed over: the replay before refused it unless a range
        // filled it.
        SegmentedLog::open_while_writing_paired(path, crate::log::Pairing::Withheld, &mut visit).map(drop)?;
    } else {
        crate::log::read_file(path, &mut visit)?;
    }
    Ok(checker.compared)
}

/// Holds a log's commands to the published ranges, one entry at a time.
pub(crate) struct Checker {
    ranges: Vec<Published>,
    pub compared: usize,
}

impl Checker {
    /// A checker against `ranges`.
    pub(crate) fn new(ranges: Vec<Published>) -> Self {
        Self { ranges, compared: 0 }
    }

    /// Checks `entry`: a command at a published seq must be the published one.
    /// Error cases:
    /// - it differs, naming its seq, or cannot be encoded
    pub(crate) fn check(&mut self, entry: &LogEntry) -> anyhow::Result<()> {
        let LogEntry::Command(command) = entry else { return Ok(()) };
        let seq = command.sequenced.seq;
        for range in &self.ranges {
            if let Some(canonical) = range.at(seq) {
                ensure!(
                    canonical_entry(command)?.0 == canonical_entry(canonical)?.0,
                    "the log's command at seq {seq} differs from the range published on chain"
                );
                self.compared += 1;
            }
        }
        Ok(())
    }
}

/// The published ranges the files in `dir` hold, each with the origin its name gives.
/// Error cases:
/// - the directory or a file cannot be read, a name does not give the range's seqs and origin, or a line is not the
///   canonical command at its seq
pub(crate) fn read_dir(dir: &Path) -> anyhow::Result<Vec<Published>> {
    let mut ranges = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()?;
    names.sort();
    for path in names.into_iter().filter(|path| path.extension().is_some_and(|ext| ext == "jsonl")) {
        let text = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let lines: Vec<Vec<u8>> =
            text.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()).map(<[u8]>::to_vec).collect();
        let first = lines
            .first()
            .map(|line| seq_of(line))
            .transpose()?
            .with_context(|| format!("{} is empty", path.display()))?;
        let (origin, challenge) =
            origin_of(&path).with_context(|| format!("{} names no range and origin", path.display()))?;
        let range = parsed(first, lines, origin).with_context(|| format!("reading {}", path.display()))?;
        let range = Published { challenge, ..range };
        ensure!(range.file_name() == file_name(&path), "{} does not hold the range its name gives", path.display());
        ranges.push(range);
    }
    Ok(ranges)
}

/// The origin and challenge a kept range's file name gives.
fn origin_of(path: &Path) -> Option<(Origin, u64)> {
    let stem = path.file_stem()?.to_str()?;
    let parts: Vec<&str> = stem.split('-').collect();
    let [_, _, seq, posted_at, points, challenge] = parts.as_slice() else { return None };
    let points: [u8; 32] = hex::decode(points).ok()?.try_into().ok()?;
    let origin = Origin { seq: seq.parse().ok()?, posted_at: posted_at.parse().ok()?, points: B256::from(points) };
    Some((origin, challenge.parse().ok()?))
}

/// `path`'s file name.
fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

impl Replay {
    /// A publication from the prefix `start`.
    fn from(start: B256) -> Self {
        Self { prefix: start, open: Vec::new(), whole: false, chunks: 0, entries: Vec::new() }
    }

    /// Whether `pieces`, one call's, apply whole where the publication stands, as `Availability.publish` takes them:
    /// each as `take` takes it, and none after the range's `count`th entry ends.
    fn fits(&self, pieces: &[Piece<'_>], count: u64) -> bool {
        let (mut chunks, mut entries) = (self.chunks, self.entries.len() as u64);
        for (i, piece) in pieces.iter().enumerate() {
            let (whole, ends, length) = (piece.whole(), piece.ends(), piece.data.len());
            if whole && (!ends || chunks != 0) || !whole && (length > COMMAND_CHUNK || !ends && length != COMMAND_CHUNK)
            {
                return false;
            }
            if !ends {
                chunks += 1;
                continue;
            }
            (chunks, entries) = (0, entries + 1);
            if entries == count && i + 1 != pieces.len() {
                return false;
            }
        }
        true
    }

    /// Takes one piece, as `Availability.publish` takes it.
    /// Error cases:
    /// - the piece is whole but not its entry's only piece, or a v2 chunk of the wrong length
    fn take(&mut self, whole: bool, ends: bool, data: &[u8]) -> anyhow::Result<()> {
        ensure!(!whole || (ends && self.chunks == 0), "a whole entry takes one piece");
        ensure!(whole || data.len() <= COMMAND_CHUNK, "a chunk is at most 64 KiB");
        ensure!(whole || ends || data.len() == COMMAND_CHUNK, "a chunk that is not the entry's last is 64 KiB");
        if self.chunks == 0 {
            self.whole = whole;
        }
        self.open.extend_from_slice(data);
        if !ends {
            self.chunks += 1;
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.open);
        let identity = identity_of_bytes(&bytes, !self.whole);
        self.prefix = B256::from(extend_command_prefix(self.prefix.0, identity.digest));
        self.chunks = 0;
        self.entries.push(bytes);
        Ok(())
    }
}

/// `entries`, the published bytes of the commands from `first`, published for `origin`, each parsed as the command at
/// its seq whose canonical bytes are the ones published.
/// Error cases:
/// - an entry does not parse as a command at its seq, or its canonical bytes differ
fn parsed(first: u64, entries: Vec<Vec<u8>>, origin: Origin) -> anyhow::Result<Published> {
    let mut commands = Vec::with_capacity(entries.len());
    for (i, bytes) in entries.into_iter().enumerate() {
        let seq = first + i as u64;
        let command = command_at(seq, &bytes).map_err(|e| Unparsable { seq, reason: format!("{e:#}") })?;
        commands.push(command);
    }
    Ok(Published { first_seq: first, entries: commands, origin, challenge: 0 })
}

/// `bytes` as the command at `seq`, in its canonical form.
/// Error cases:
/// - they do not parse as a command at `seq`, or are not its canonical bytes
fn command_at(seq: u64, bytes: &[u8]) -> anyhow::Result<CommandEntry> {
    let command: CommandEntry = serde_json::from_slice(bytes)
        .with_context(|| format!("the published entry at seq {seq} does not parse as a command"))?;
    ensure!(command.sequenced.seq == seq, "the published entry at seq {seq} names seq {}", command.sequenced.seq);
    ensure!(canonical_entry(&command)?.0 == bytes, "the published entry at seq {seq} is not in its canonical form");
    Ok(command)
}

/// The seq a canonical command entry's bytes name.
/// Error cases:
/// - they do not parse as a command
fn seq_of(bytes: &[u8]) -> anyhow::Result<u64> {
    let command: CommandEntry =
        serde_json::from_slice(bytes).context("a published line does not parse as a command")?;
    Ok(command.sequenced.seq)
}

#[cfg(test)]
mod tests;
