//! The voter's reads of the copy of the log that `engine watch` keeps in `<data_dir>/copy`, never writing to it: the
//! command at a quote's seq, and the catalog of each market's asset class from the listings the log applied, genesis's
//! included, built by scans of the copy, each from where the last stopped and within a budget of bytes. A last line
//! with no line break is a write under way, read once it ends.
//!
//! It reads only a copy the watcher has checked. A cold start writes the archive's segments into the copy before its
//! replay checks them, and marks the copy checked (`standby::backfill::CHECKED`) only once every byte of it has replayed;
//! from then on the watcher appends an entry only once its seal chain and its replay take it, and sets a copy that does
//! not replay aside, checking a fresh one before it marks it. So the voter reads nothing of a copy with no mark, and
//! takes a read only while the mark it found before the read stands unchanged after it. The mark's identity, which
//! each check writes afresh, is the copy's generation (`Generation`): what was read from one copy is never taken as
//! another's.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use alloy::primitives::{B256, keccak256};
use anyhow::{Context, bail};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::types::{AssetClass, MarketId};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::log::{CommandEntry, LogEntry, list_segments};
use crate::standby::backfill::CHECKED;

/// The admin actions that list a market, as a log line spells them: a line holding neither is not parsed whole.
pub(crate) const LISTINGS: [&[u8]; 2] = [b"\"upsert_market\"", b"\"relist_markets\""];

/// What the voter reads of a log line before it parses it whole: its kind and, for a command, its seq.
#[derive(Deserialize)]
pub(crate) struct LineHead {
    pub entry: String,
    #[serde(default)]
    pub seq: Option<u64>,
}

/// Which checked copy a read was of: the identity of the copy's checked mark, which each check writes afresh, so a
/// copy set aside and replaced, or checked again, has another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Generation {
    pub device: u64,
    pub inode: u64,
    /// When the mark was written, in nanoseconds since the epoch.
    pub marked_ns: i128,
}

/// What the checked copy holds at a seq.
#[derive(Debug, PartialEq)]
pub(crate) enum Held {
    /// The watcher has not checked the copy, or replaced it during the read: nothing of it is taken.
    Unchecked,
    /// The checked copy has not reached the seq.
    Lacks(Generation),
    /// The checked copy's command at the seq.
    Command(Box<Sequenced>, Generation),
}

/// Each market's asset class by the listings the checked copy holds, and where the scan stopped: the copy's
/// generation, the segment it reads, by its first seq, the bytes of it already read, and the last command read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalog {
    /// None in a catalog kept before catalogs named it, which is scanned again.
    #[serde(default)]
    generation: Option<Generation>,
    segment: u64,
    offset: u64,
    /// The length and hash of the last line taken, which end at `offset`: a scan resumes only where the copy still
    /// holds those bytes, so a cut and refilled copy is scanned again. None in a catalog kept before it named them,
    /// which is scanned again from its start unless it has read nothing.
    #[serde(default)]
    last: Option<(u64, B256)>,
    through: Option<u64>,
    /// Each market's classes, each from the seq of the applied listing that set it.
    classes: BTreeMap<MarketId, Vec<(u64, AssetClass)>>,
}

impl Held {
    /// The generation of the checked copy read; none when no checked copy was.
    pub(crate) fn generation(&self) -> Option<Generation> {
        match self {
            Held::Unchecked => None,
            Held::Lacks(generation) | Held::Command(_, generation) => Some(*generation),
        }
    }
}

impl Catalog {
    /// Reads the checked copy in `dir` from where the last scan stopped, or from its start when the copy is another
    /// generation or no longer holds that place, until the line that takes the bytes read past `budget` or the copy's
    /// end, and says whether anything changed. A copy with no mark is not read; one replaced during the read leaves the
    /// catalog empty, to be scanned again.
    /// Error cases:
    /// - the mark or the copy cannot be read, a line does not parse, or a segment ends mid-line though a later one
    ///   starts
    pub(crate) fn scan(&mut self, dir: &Path, budget: u64) -> anyhow::Result<bool> {
        let before = self.clone();
        let Some(generation) = checked(dir)? else { return Ok(false) };
        let fresh = Self { generation: Some(generation), ..Self::default() };
        if self.generation != Some(generation) {
            if *self != Self::default() {
                warn!("the copy of the log was checked afresh, so the asset-class catalog is scanned again");
            }
            *self = fresh.clone();
        }
        let scanned = self.scan_checked(dir, budget, fresh);
        if checked(dir)? != Some(generation) {
            // Read from a copy the watcher has since set aside or checked again: none of it is taken.
            *self = Self::default();
            return Ok(*self != before);
        }
        scanned?;
        Ok(*self != before)
    }

    /// `scan`'s read of the checked copy in `dir` from where it stopped, or from `fresh` when the copy no longer holds
    /// that place, as after it was cut back.
    /// Error cases:
    /// - as `scan`'s
    fn scan_checked(&mut self, dir: &Path, budget: u64, fresh: Self) -> anyhow::Result<()> {
        let segments = list_segments(dir)?;
        let start = match segments.iter().position(|(first, _)| *first == self.segment) {
            Some(at) if length(&segments[at].1)? >= self.offset && self.holds_last(&segments[at].1)? => at,
            _ => {
                if *self != fresh {
                    warn!("the copy no longer holds where the asset-class catalog stopped, so it is scanned again");
                    *self = fresh;
                }
                0
            }
        };
        let mut left = budget;
        for (at, (first, path)) in segments.iter().enumerate().skip(start) {
            let from = if at == start && *first == self.segment { self.offset } else { 0 };
            let end = whole_lines(path, from, |line| {
                self.take(line)?;
                self.last = Some((line.len() as u64, keccak256(line)));
                left = left.saturating_sub(line.len() as u64);
                Ok(if left == 0 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
            })?;
            (self.segment, self.offset) = (*first, end);
            if left == 0 {
                break;
            }
            if at + 1 < segments.len() && end < length(path)? {
                bail!("{} ends mid-line though a later segment starts", path.display());
            }
        }
        Ok(())
    }

    /// Whether the segment at `path` still holds, ending at the offset the scan stopped at, the last line the scan took.
    /// Error cases:
    /// - the segment cannot be read
    fn holds_last(&self, path: &Path) -> anyhow::Result<bool> {
        let Some((len, hash)) = self.last else { return Ok(self.offset == 0) };
        let Some(from) = self.offset.checked_sub(len) else { return Ok(false) };
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        file.seek(SeekFrom::Start(from)).with_context(|| format!("reading {}", path.display()))?;
        let mut bytes = vec![0; usize::try_from(len).context("a line longer than memory")?];
        Ok(std::io::Read::read_exact(&mut file, &mut bytes).is_ok() && keccak256(&bytes) == hash)
    }

    /// The generation of the checked copy the catalog was read from.
    pub(crate) fn generation(&self) -> Option<Generation> {
        self.generation
    }

    /// The asset class of `market` as the listings at or before `seq` set it; none when none did.
    pub(crate) fn class_at(&self, market: MarketId, seq: u64) -> Option<AssetClass> {
        self.classes.get(&market)?.iter().rev().find(|(at, _)| *at <= seq).map(|(_, class)| *class)
    }

    /// The seq of the last command scanned.
    pub(crate) fn through(&self) -> Option<u64> {
        self.through
    }

    /// Takes one whole line: a command moves the scan's place, and an applied listing sets its markets' classes.
    /// Error cases:
    /// - the line does not parse
    fn take(&mut self, line: &[u8]) -> anyhow::Result<()> {
        let head: LineHead = serde_json::from_slice(line).context("a line of the copy does not parse")?;
        let (true, Some(seq)) = (head.entry == "command", head.seq) else { return Ok(()) };
        self.through = Some(seq);
        if !LISTINGS.iter().any(|marker| line.windows(marker.len()).any(|window| window == *marker)) {
            return Ok(());
        }
        let LogEntry::Command(entry) = serde_json::from_slice(line).context("a listing in the copy does not parse")?
        else {
            return Ok(());
        };
        if !applied(&entry) {
            return Ok(());
        }
        for spec in listed(&entry.sequenced.cmd) {
            let classes = self.classes.entry(spec.id).or_default();
            if classes.last().map(|(_, class)| *class) != Some(spec.asset_class) {
                classes.push((seq, spec.asset_class));
            }
        }
        Ok(())
    }
}

/// The generation of the checked copy in `dir`: none while the watcher has not marked it checked.
/// Error cases:
/// - the mark exists but its metadata cannot be read
pub(crate) fn checked(dir: &Path) -> anyhow::Result<Option<Generation>> {
    let mark = dir.join(CHECKED);
    match std::fs::metadata(&mark) {
        Ok(meta) => Ok(Some(Generation {
            device: meta.dev(),
            inode: meta.ino(),
            marked_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", mark.display())),
    }
}

/// What the checked copy in `dir` holds at `seq`, taken only while its mark stands unchanged across the read.
/// Error cases:
/// - the mark or the copy cannot be read, or the line at the seq does not parse
pub(crate) fn held_at(dir: &Path, seq: u64) -> anyhow::Result<Held> {
    let Some(generation) = checked(dir)? else { return Ok(Held::Unchecked) };
    let command = command_at(dir, seq);
    if checked(dir)? != Some(generation) {
        return Ok(Held::Unchecked);
    }
    Ok(match command? {
        Some(command) => Held::Command(Box::new(command), generation),
        None => Held::Lacks(generation),
    })
}

/// The command the copy in `dir` holds at `seq`; none while the copy has not reached it.
/// Error cases:
/// - the copy cannot be read, or the line at the seq does not parse
pub(super) fn command_at(dir: &Path, seq: u64) -> anyhow::Result<Option<Sequenced>> {
    let segments = list_segments(dir)?;
    let Some((_, path)) = segments.iter().rev().find(|(first, _)| *first <= seq) else { return Ok(None) };
    let mut found = None;
    whole_lines(path, 0, |line| {
        let head: LineHead = serde_json::from_slice(line).context("a line of the copy does not parse")?;
        match (head.entry == "command", head.seq) {
            (true, Some(at)) if at == seq => {
                let LogEntry::Command(entry) =
                    serde_json::from_slice(line).with_context(|| format!("command {seq} of the copy"))?
                else {
                    bail!("the copy's line at command {seq} holds another entry");
                };
                found = Some(entry.sequenced);
                Ok(ControlFlow::Break(()))
            }
            (true, Some(at)) if at > seq => Ok(ControlFlow::Break(())),
            _ => Ok(ControlFlow::Continue(())),
        }
    })?;
    Ok(found)
}

/// Whether the log applied `entry`'s admin command: its events name it applied, as every entry's have since events
/// were logged.
pub(crate) fn applied(entry: &CommandEntry) -> bool {
    entry.events.as_ref().is_none_or(|events| events.contains(&Event::AdminApplied))
}

/// The markets `cmd` lists: a listing or relisting by the operator, signed or not, or by a vote's applied change.
pub(crate) fn listed(cmd: &Command) -> Vec<&MarketSpec> {
    let admin = match cmd {
        Command::Admin(admin) => admin,
        Command::SignedAdmin(request) => &request.command,
        Command::ApplyProposal(change) => &change.command,
        _ => return Vec::new(),
    };
    match admin {
        AdminCommand::UpsertMarket(spec) => vec![spec],
        AdminCommand::RelistMarkets { specs } => specs.iter().collect(),
        _ => Vec::new(),
    }
}

/// The length of the file at `path`.
/// Error cases:
/// - its metadata cannot be read
pub(crate) fn length(path: &Path) -> anyhow::Result<u64> {
    Ok(std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len())
}

/// Hands each whole, non-blank line of the file at `path` from byte `offset` to `visit` until it breaks, and returns
/// the offset after the last line read.
/// Error cases:
/// - the file cannot be opened or read, or `visit` fails
pub(crate) fn whole_lines(
    path: &Path,
    offset: u64,
    mut visit: impl FnMut(&[u8]) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<u64> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    file.seek(SeekFrom::Start(offset)).with_context(|| format!("reading {}", path.display()))?;
    let (mut reader, mut line, mut at) = (BufReader::new(file), Vec::new(), offset);
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).with_context(|| format!("reading {}", path.display()))?;
        if read == 0 || line.last() != Some(&b'\n') {
            return Ok(at);
        }
        at += read as u64;
        if !line.trim_ascii().is_empty() && visit(&line)?.is_break() {
            return Ok(at);
        }
    }
}
