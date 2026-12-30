//! The watcher's read of its own checked copy of the log for the quotes to check: each `Prices` command's venue quotes,
//! with its market's asset class at its seq, and the listings the copy applies, as `engine vote` reads the same copy
//! (`vote::copy`). The read starts at the copy's end when the watcher starts, since its record holds nothing older, and
//! goes on from where the last read stopped within a budget of bytes; it reads the listings of the copy's last segment
//! itself, and a scan of the segments before it on a thread of its own finds theirs (`scan`). So the quotes logged
//! after the start are taken at once: one whose market's class only the scan can give waits until it reports, at most
//! `MAX_WAITING` of them, and the scan's listings go out ahead of the read's. A copy checked afresh, set aside or cut
//! back is read again from where it is then, its scan started again. The check reads from it the class a copy gives a
//! market at a seq once the scan has reported and the read has passed the seq (`class_of`), so a suspect is held to the
//! class the voters read in the copy that holds its quote.

mod scan;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read as _, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::Path;

use anyhow::Context;
use engine_core::command::Command;
use engine_core::market::MarketSpec;
use engine_core::price::SourceQuote;
use engine_core::types::{AssetClass, MarketId, Millis};
use tracing::{info, warn};

use crate::log::{CommandEntry, LogEntry, list_segments};
use crate::vote::copy::{Generation, LISTINGS, LineHead, applied, checked, length, listed, whole_lines};
use crate::watch::quotes::tail::scan::Scan;
use crate::watch::quotes::waiting::{Pending, Waiting};

/// The marker a `Prices` command's line holds: a line holding no marker this read takes is not parsed whole.
const PRICES: &[u8] = b"\"type\":\"prices\"";
/// The marker a command's line holds, by which a read finds the last command it took.
const COMMAND: &[u8] = b"\"entry\":\"command\"";

/// Each market's asset class, each from the seq of the applied listing that set it.
type Classes = BTreeMap<MarketId, Vec<(u64, AssetClass)>>;

/// One venue quote a `Prices` command logged, at its seq and stamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Logged {
    pub seq: u64,
    /// The command's sequenced time.
    pub stamp: Millis,
    pub market: MarketId,
    pub quote: SourceQuote,
}

/// What one read of the copy found.
#[derive(Debug, Default)]
pub(crate) struct Read {
    /// Each quote taken, with its market's asset class at its seq: none when no listing gives it one, or when it was let
    /// go before the scan reported, past the cap or with its copy replaced.
    pub quotes: Vec<Pending>,
    /// The listings the copy applied, in log order.
    pub listings: Vec<MarketSpec>,
}

/// Where the read of the copy stands, the classes its listings set, and the scan of the copy before it.
#[derive(Debug, Default)]
pub(crate) struct Tail {
    generation: Option<Generation>,
    segment: u64,
    offset: u64,
    /// The place of the copy's end at the read's start, by segment and offset: quotes before it are not taken, since the
    /// record holds nothing that old.
    quotes_from: (u64, u64),
    /// The seq of the last command the read took, past which it knows no listing.
    through: Option<u64>,
    /// The classes the listings this read took set.
    classes: Classes,
    /// The scan of the segments before the read's first, until it reports.
    scan: Option<Scan>,
    /// The classes the scan found.
    before: Classes,
    /// The quotes whose market's class only the scan can give, until it reports.
    waiting: Waiting,
    /// The listings this read took while the scan runs, which go out after the scan's.
    held: Vec<MarketSpec>,
    /// The quotes let go past `waiting`'s cap in the current read.
    dropped: usize,
    /// What the next scan waits on before it reads, so a test sees a quote wait for it.
    #[cfg(test)]
    gate: Option<std::sync::mpsc::Receiver<()>>,
}

impl Tail {
    /// Reads the checked copy in `dir` from where the last read stopped, until the line that takes the bytes read past
    /// `budget` or the copy's end, and takes what the scan found once it reports. The first read of a copy, the start's
    /// or that of a copy checked afresh, starts at its last segment and takes quotes only from the end it found then; a
    /// copy that no longer holds where the read stopped, as one cut back, is read again from its end then, and the
    /// quotes waiting for a scan of a copy no longer read are let go. A copy with no mark is not read, and a read of one
    /// whose mark changed during it is dropped.
    /// Error cases:
    /// - the mark or the copy cannot be read, a line does not parse, or the scan failed or could not start
    pub(crate) fn read(&mut self, dir: &Path, budget: u64) -> anyhow::Result<Read> {
        let Some(generation) = checked(dir)? else { return Ok(Read::default()) };
        let mut let_go = Vec::new();
        if self.generation != Some(generation) {
            let_go = self.restart(dir, generation)?;
        }
        let mut read = Read::default();
        let placed = self.read_checked(dir, budget, &mut read);
        if checked(dir)? != Some(generation) {
            // Read from a copy the watcher has since set aside or checked again: none of this pass is taken.
            let_go.extend(self.reset());
            return Ok(Read { quotes: let_go, listings: Vec::new() });
        }
        if !placed? {
            warn!("the copy no longer holds where the quote check's read stopped, so it is read again from its end");
            let_go.extend(self.restart(dir, generation)?);
        }
        self.collect(&mut read)?;
        let dropped = std::mem::take(&mut self.dropped);
        if dropped > 0 {
            warn!(
                "{dropped} logged quotes were let go unchecked: the most quotes that wait for the copy's listings to be \
                 read waited"
            );
        }
        let_go.append(&mut read.quotes);
        Ok(Read { quotes: let_go, listings: read.listings })
    }

    /// Starts the read of the copy in `dir`, marked as `generation`, at its last segment, quotes taken only from its end,
    /// with a scan of the segments before it. Returns the quotes that waited for an earlier scan, let go unchecked.
    /// Error cases:
    /// - the copy's segments cannot be listed or measured, or the scan's thread cannot start
    fn restart(&mut self, dir: &Path, generation: Generation) -> anyhow::Result<Vec<Pending>> {
        let let_go = self.reset();
        let segments = list_segments(dir)?;
        let (last, end) = match segments.last() {
            Some((first, path)) => (*first, length(path)?),
            None => (0, 0),
        };
        (self.generation, self.segment, self.offset, self.quotes_from) = (Some(generation), last, 0, (last, end));
        if segments.first().is_some_and(|(first, _)| *first < last) {
            self.scan = Some(Scan::start(dir, generation, last, self.gate())?);
        }
        Ok(let_go)
    }

    /// Forgets the copy read: its place, its classes and its listings, the scan stopped. Returns the quotes that waited
    /// for the scan, each let go with no class.
    fn reset(&mut self) -> Vec<Pending> {
        let let_go = self.waiting.take_due(|_| true).into_iter().map(|(logged, _)| (logged, None)).collect();
        (self.generation, self.segment, self.offset, self.quotes_from) = (None, 0, 0, (0, 0));
        (self.scan, self.held, self.dropped, self.through) = (None, Vec::new(), 0, None);
        self.classes.clear();
        self.before.clear();
        let_go
    }

    /// `read`'s pass over the copy in `dir` into `read`, taking quotes only from the place of the copy's end at the
    /// read's start. Returns whether the copy still held where the read stopped; it reads nothing when it does not.
    /// Error cases:
    /// - as `read`'s
    fn read_checked(&mut self, dir: &Path, budget: u64, read: &mut Read) -> anyhow::Result<bool> {
        let segments = list_segments(dir)?;
        let start = match segments.iter().position(|(first, _)| *first == self.segment) {
            Some(at) if length(&segments[at].1)? >= self.offset && starts_line(&segments[at].1, self.offset)? => at,
            // A read that has taken nothing of a copy that then held no segment goes on from its first.
            None if self.offset == 0 && segments.iter().all(|(first, _)| *first > self.segment) => 0,
            _ => return Ok(false),
        };
        let (mut left, quotes_from) = (budget, self.quotes_from);
        let mut last_command = Vec::new();
        for (at, (first, path)) in segments.iter().enumerate().skip(start) {
            let from = if at == start && *first == self.segment { self.offset } else { 0 };
            let mut offset = from;
            let end = whole_lines(path, from, |line| {
                let past_start = (*first, offset) >= quotes_from;
                offset += line.len() as u64;
                self.take(line, past_start, read)?;
                if holds(line, COMMAND) {
                    last_command.clear();
                    last_command.extend_from_slice(line);
                }
                left = left.saturating_sub(line.len() as u64);
                Ok(if left == 0 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
            })?;
            (self.segment, self.offset) = (*first, end);
            if left == 0 {
                break;
            }
        }
        if !last_command.is_empty() {
            let head: LineHead = serde_json::from_slice(&last_command).context("a line of the copy does not parse")?;
            if let (true, Some(seq)) = (head.entry == "command", head.seq) {
                self.through = Some(seq);
            }
        }
        Ok(true)
    }

    /// Takes one whole line into `read`: an applied listing sets its markets' classes and is handed on, after the scan's
    /// once it reports, and a `Prices` command's quotes are taken when `quotes` says the line is past where quotes are
    /// taken from.
    /// Error cases:
    /// - the line does not parse
    fn take(&mut self, line: &[u8], quotes: bool, read: &mut Read) -> anyhow::Result<()> {
        let lists = holds_listing(line);
        if !lists && !(quotes && holds(line, PRICES)) {
            return Ok(());
        }
        let Some((seq, entry)) = command(line)? else { return Ok(()) };
        if let Command::Prices { market, quotes: logged } = &entry.sequenced.cmd {
            if quotes {
                let stamp = entry.sequenced.ts;
                for quote in logged {
                    self.quote(Logged { seq, stamp, market: *market, quote: quote.clone() }, read);
                }
            }
            return Ok(());
        }
        if !lists || !applied(&entry) {
            return Ok(());
        }
        for spec in listed(&entry.sequenced.cmd) {
            note(&mut self.classes, seq, spec);
            if self.scan.is_some() { self.held.push(spec.clone()) } else { read.listings.push(spec.clone()) }
        }
        Ok(())
    }

    /// Takes `logged` into `read` with its market's class, or, while only the scan can give it, to wait for the scan; a
    /// quote past the waiting quotes' cap lets the soonest due go with no class.
    fn quote(&mut self, logged: Logged, read: &mut Read) {
        let known = class_in(&self.classes, logged.market, logged.seq);
        if known.is_some() || self.scan.is_none() {
            let class = known.or_else(|| class_in(&self.before, logged.market, logged.seq));
            read.quotes.push((logged, class));
        } else if let Some((let_go, _)) = self.waiting.push((logged, None)) {
            self.dropped += 1;
            read.quotes.push((let_go, None));
        }
    }

    /// Takes what the scan found into `read` once it reports: its listings, then those this read held for it, and each
    /// quote that waited for it, with its class. A scan of a copy replaced under it has the next read start again.
    /// Error cases:
    /// - the scan failed, or its thread ended without a report
    fn collect(&mut self, read: &mut Read) -> anyhow::Result<()> {
        let Some(reported) = self.scan.as_mut().and_then(Scan::reported) else { return Ok(()) };
        let elapsed = self.scan.take().expect("a scan reported").elapsed();
        let Some(found) = reported? else {
            self.generation = None;
            return Ok(());
        };
        let waited = self.waiting.take_due(|_| true);
        info!(
            listings = found.listings.len(),
            markets = found.classes.len(),
            waited = waited.len(),
            ?elapsed,
            "the copy's listings before the quote check's start are read, so the quotes that waited for them are checked"
        );
        self.before = found.classes;
        read.listings.extend(found.listings);
        read.listings.append(&mut self.held);
        for (logged, _) in waited {
            let class = self.class_at(logged.market, logged.seq);
            read.quotes.push((logged, class));
        }
        Ok(())
    }

    /// The asset class of `market` as the listings at or before `seq` set it; none when none the read or the scan took
    /// did.
    fn class_at(&self, market: MarketId, seq: u64) -> Option<AssetClass> {
        class_in(&self.classes, market, seq).or_else(|| class_in(&self.before, market, seq))
    }

    /// The asset class the checked copy marked as `generation` gives `market` at `seq`, as the voters read it, with
    /// none inside when no listing at or before the seq gives the market one; none at all while the read cannot say:
    /// it reads another copy, the scan of the segments before its first has not reported, or it has not passed the seq.
    pub(crate) fn class_of(&self, generation: Generation, market: MarketId, seq: u64) -> Option<Option<AssetClass>> {
        let passed = seq < self.quotes_from.0 || self.through.is_some_and(|through| through >= seq);
        (self.generation == Some(generation) && self.scan.is_none() && passed).then(|| self.class_at(market, seq))
    }

    /// What the next scan waits on before it reads: nothing outside a test.
    #[cfg(not(test))]
    fn gate(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        None
    }

    /// What the next scan waits on before it reads: the gate a test set (`gate_scan`).
    #[cfg(test)]
    fn gate(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.gate.take()
    }

    /// Has the next scan wait for `gate` to give or close before it reads.
    #[cfg(test)]
    fn gate_scan(&mut self, gate: std::sync::mpsc::Receiver<()>) {
        self.gate = Some(gate);
    }

    /// Waits for the running scan to report, so the next read takes what it found.
    #[cfg(test)]
    fn await_scan(&mut self) {
        if let Some(scan) = self.scan.as_mut() {
            scan.wait();
        }
    }
}

/// Whether a line of the file at `path` starts at `offset`: its start, or just after a line break. A copy cut back and
/// written again past where the read stopped may hold another line across that place, which the read must not resume
/// inside.
/// Error cases:
/// - the file cannot be opened or read
fn starts_line(path: &Path, offset: u64) -> anyhow::Result<bool> {
    let Some(before) = offset.checked_sub(1) else { return Ok(true) };
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut byte = [0_u8];
    file.seek(SeekFrom::Start(before))
        .and_then(|_| file.read_exact(&mut byte))
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(byte == *b"\n")
}

/// The class `classes` gives `market` at `seq`.
fn class_in(classes: &Classes, market: MarketId, seq: u64) -> Option<AssetClass> {
    classes.get(&market)?.iter().rev().find(|(at, _)| *at <= seq).map(|(_, class)| *class)
}

/// Notes in `classes` the class `spec` gives its market from `seq`.
fn note(classes: &mut Classes, seq: u64, spec: &MarketSpec) {
    let classes = classes.entry(spec.id).or_default();
    if classes.last().map(|(_, class)| *class) != Some(spec.asset_class) {
        classes.push((seq, spec.asset_class));
    }
}

/// Whether `line` holds a listing's marker (`holds`).
fn holds_listing(line: &[u8]) -> bool {
    LISTINGS.iter().any(|marker| holds(line, marker))
}

/// Whether `line` holds `marker`, found by `str::contains`, which searches with SIMD where the target has it, so a scan
/// of the whole copy keeps pace with its disk. A line that is not text counts as holding it, for its parse to refuse.
fn holds(line: &[u8], marker: &[u8]) -> bool {
    match (std::str::from_utf8(line), std::str::from_utf8(marker)) {
        (Ok(line), Ok(marker)) => line.contains(marker),
        _ => true,
    }
}

/// The seq and entry of `line` when it is a command.
/// Error cases:
/// - the line does not parse
fn command(line: &[u8]) -> anyhow::Result<Option<(u64, CommandEntry)>> {
    let head: LineHead = serde_json::from_slice(line).context("a line of the copy does not parse")?;
    let (true, Some(seq)) = (head.entry == "command", head.seq) else { return Ok(None) };
    let LogEntry::Command(entry) = serde_json::from_slice(line).context("a command in the copy does not parse")? else {
        return Ok(None);
    };
    Ok(Some((seq, entry)))
}

#[cfg(test)]
mod tests;
