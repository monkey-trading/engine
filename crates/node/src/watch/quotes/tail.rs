//! This module reads the watcher's own checked copy of the log, to find the quotes to check and the listings that the
//! copy applies.
//!
//! The read takes each `Prices` command's venue quotes, with the market's asset class at the command's seq. It also
//! takes the listings that the copy applies. `engine vote` reads the same copy in the same way (`vote::copy`).
//!
//! # Where the read starts
//!
//! When the watcher starts, the read starts at the copy's end, because the record holds nothing older. Each later read
//! goes on from where the last one stopped, within a budget of bytes. The read finds the listings of the copy's last
//! segment itself. A scan on a thread of its own finds the listings of the segments before that one (`scan`). The scan
//! parses only the lines that hold a listing's marker.
//!
//! The quotes logged after the start are therefore taken at once. A quote whose market's class only the scan can give
//! waits until the scan reports. At most `MAX_WAITING` quotes wait in this way. The scan's listings are handed on ahead
//! of the read's.
//!
//! A copy that is checked afresh, set aside or cut back is read again from its last segment, and quotes are taken only
//! from its end at that time. Its scan starts again.
//!
//! # The class at a seq
//!
//! The checker owns the read. It asks the read for the class that a copy gives a market at a seq (`class_of`). The read
//! answers once the scan has reported and the read has passed the seq. A suspect is therefore held to the class that
//! the voters read in the copy that holds its quote.
//!
//! The read does not decide when a quote's window has closed. The queue in `waiting` does that.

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

/// The marker that a `Prices` command's line holds. A line that holds no marker this read takes is not parsed whole.
const PRICES: &[u8] = b"\"type\":\"prices\"";
/// The marker that a command's line holds. A read finds the last command it took by this marker.
const COMMAND: &[u8] = b"\"entry\":\"command\"";

/// Each market's asset classes, each paired with the seq of the applied listing that set it.
type Classes = BTreeMap<MarketId, Vec<(u64, AssetClass)>>;

/// One venue quote that a `Prices` command logged, with the command's seq and timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Logged {
    pub seq: u64,
    /// The command's timestamp from the sequencer.
    pub stamp: Millis,
    pub market: MarketId,
    pub quote: SourceQuote,
}

/// What one read of the copy found.
#[derive(Debug, Default)]
pub(crate) struct Read {
    /// Each quote taken, with its market's asset class at its seq. The class is `None` when no listing gives the
    /// market one. It is also `None` for a quote let go before the scan reported, either past the cap or because its
    /// copy was replaced.
    pub quotes: Vec<Pending>,
    /// The listings the copy applied, in log order.
    pub listings: Vec<MarketSpec>,
}

/// Where the read of the copy stands, the classes that its listings set, and the scan of the copy before the read's
/// start.
#[derive(Debug, Default)]
pub(crate) struct Tail {
    generation: Option<Generation>,
    segment: u64,
    offset: u64,
    /// The place of the copy's end at the read's start, by segment and offset. Quotes before this place are not taken,
    /// because the record holds nothing that old.
    quotes_from: (u64, u64),
    /// The seq of the last command that the read took. The read knows no listing past this seq.
    through: Option<u64>,
    /// The classes that the listings taken by this read set.
    classes: Classes,
    /// The scan of the segments before the read's first segment, until the scan reports.
    scan: Option<Scan>,
    /// The classes that the scan found.
    before: Classes,
    /// The quotes whose market's class only the scan can give, until the scan reports.
    waiting: Waiting,
    /// The listings that this read took while the scan runs. They are handed on after the scan's listings.
    held: Vec<MarketSpec>,
    /// The number of quotes let go past `waiting`'s cap in the current read.
    dropped: usize,
    /// What the next scan waits on before it reads. A test uses it to see a quote wait for the scan.
    #[cfg(test)]
    gate: Option<std::sync::mpsc::Receiver<()>>,
}

impl Tail {
    /// Reads the checked copy in `dir` from where the last read stopped. The read ends at the copy's end, or at the
    /// line that takes the bytes read past `budget`. It also takes what the scan found, once the scan reports.
    ///
    /// The first read of a copy starts at its last segment, and takes quotes only from the end it found then. That is
    /// the case at the watcher's start, and for a copy checked afresh. A copy that does not hold the place where the
    /// read stopped, such as one cut back, is read again in the same way. The quotes that waited for a scan of a copy
    /// that the read has left are let go with no class.
    ///
    /// A copy with no mark is not read. A read of a copy whose mark changed during the read takes nothing.
    /// Error cases:
    /// - The mark or the copy cannot be read, or a line does not parse.
    /// - The scan failed, or could not start.
    pub(crate) fn read(&mut self, dir: &Path, budget: u64) -> anyhow::Result<Read> {
        let Some(generation) = checked(dir)? else { return Ok(Read::default()) };
        let mut let_go = Vec::new();
        if self.generation != Some(generation) {
            let_go = self.restart(dir, generation)?;
        }
        let mut read = Read::default();
        let placed = self.read_checked(dir, budget, &mut read);
        if checked(dir)? != Some(generation) {
            // The pass read a copy that the watcher has since set aside or checked again. None of the pass is taken.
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

    /// Starts the read of the copy in `dir`, marked as `generation`, at its last segment. The read takes quotes only
    /// from the copy's end. Starts a scan of the segments before the last one, when there are any. Returns the quotes
    /// that waited for an earlier scan, let go unchecked.
    /// Error cases:
    /// - The copy's segments cannot be listed or measured.
    /// - The scan's thread cannot start.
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

    /// Forgets the copy that was read, including its place, its classes and its listings, and stops the scan. Returns
    /// the quotes that waited for the scan, each let go with no class.
    fn reset(&mut self) -> Vec<Pending> {
        let let_go = self.waiting.take_due(|_| true).into_iter().map(|(logged, _)| (logged, None)).collect();
        (self.generation, self.segment, self.offset, self.quotes_from) = (None, 0, 0, (0, 0));
        (self.scan, self.held, self.dropped, self.through) = (None, Vec::new(), 0, None);
        self.classes.clear();
        self.before.clear();
        let_go
    }

    /// Runs `read`'s pass over the copy in `dir` into `read`, taking quotes only from the place of the copy's end at
    /// the read's start. Returns whether the copy still holds the place where the last read stopped. When it does not,
    /// the pass reads nothing.
    /// Error cases:
    /// - The copy cannot be read, or a line does not parse.
    fn read_checked(&mut self, dir: &Path, budget: u64, read: &mut Read) -> anyhow::Result<bool> {
        let segments = list_segments(dir)?;
        let start = match segments.iter().position(|(first, _)| *first == self.segment) {
            Some(at) if length(&segments[at].1)? >= self.offset && starts_line(&segments[at].1, self.offset)? => at,
            // A read that took nothing, from a copy that held no segment at the time, goes on from the copy's first
            // segment.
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

    /// Takes one whole line into `read`. An applied listing sets its markets' classes and is handed on. While the scan
    /// runs, the listing is held until after the scan's listings. A `Prices` command's quotes are taken when `quotes`
    /// says that the line is past the place where quotes are taken from.
    /// Error cases:
    /// - The line does not parse.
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

    /// Takes `logged` into `read` with its market's class. While only the scan can give the class, the quote waits for
    /// the scan instead. A quote past the waiting quotes' cap lets the soonest due quote go with no class.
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

    /// Takes what the scan found into `read`, once the scan reports. The scan's listings go first, then the listings
    /// that this read held for it. Each quote that waited for the scan follows, with its class. When the copy was
    /// replaced during the scan, the next read starts again.
    /// Error cases:
    /// - The scan failed, or its thread ended without a report.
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

    /// Returns the asset class of `market` that the listings at or before `seq` set. Returns `None` when no listing
    /// that the read or the scan took sets one.
    fn class_at(&self, market: MarketId, seq: u64) -> Option<AssetClass> {
        class_in(&self.classes, market, seq).or_else(|| class_in(&self.before, market, seq))
    }

    /// Returns the asset class that the checked copy marked as `generation` gives `market` at `seq`, as the voters read
    /// it. Returns `Some(None)` when no listing at or before the seq gives the market a class. Returns `None` while the
    /// read cannot say, which is the case when:
    ///
    /// - the read reads another copy;
    /// - the scan of the segments before the read's first segment has not reported;
    /// - the read has not passed the seq.
    pub(crate) fn class_of(&self, generation: Generation, market: MarketId, seq: u64) -> Option<Option<AssetClass>> {
        let passed = seq < self.quotes_from.0 || self.through.is_some_and(|through| through >= seq);
        (self.generation == Some(generation) && self.scan.is_none() && passed).then(|| self.class_at(market, seq))
    }

    /// Returns what the next scan waits on before it reads. Outside a test, that is nothing.
    #[cfg(not(test))]
    fn gate(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        None
    }

    /// Returns what the next scan waits on before it reads, which is the gate that a test set (`gate_scan`).
    #[cfg(test)]
    fn gate(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.gate.take()
    }

    /// Makes the next scan wait for `gate` to give a value or close before it reads.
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

/// Returns whether a line of the file at `path` starts at `offset`. That is the case at the file's start, and just
/// after a line break. A copy that was cut back and written again past where the read stopped may hold another line
/// across that place. The read must not resume inside such a line.
/// Error cases:
/// - The file cannot be opened or read.
fn starts_line(path: &Path, offset: u64) -> anyhow::Result<bool> {
    let Some(before) = offset.checked_sub(1) else { return Ok(true) };
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut byte = [0_u8];
    file.seek(SeekFrom::Start(before))
        .and_then(|_| file.read_exact(&mut byte))
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(byte == *b"\n")
}

/// Returns the class that `classes` gives `market` at `seq`.
fn class_in(classes: &Classes, market: MarketId, seq: u64) -> Option<AssetClass> {
    classes.get(&market)?.iter().rev().find(|(at, _)| *at <= seq).map(|(_, class)| *class)
}

/// Records in `classes` the class that `spec` gives its market from `seq` on. Records nothing when the class is the
/// market's latest one.
fn note(classes: &mut Classes, seq: u64, spec: &MarketSpec) {
    let classes = classes.entry(spec.id).or_default();
    if classes.last().map(|(_, class)| *class) != Some(spec.asset_class) {
        classes.push((seq, spec.asset_class));
    }
}

/// Returns whether `line` holds a listing's marker, found in the same way as `holds` finds one.
fn holds_listing(line: &[u8]) -> bool {
    LISTINGS.iter().any(|marker| holds(line, marker))
}

/// Returns whether `line` holds `marker`. The search uses `str::contains`, which searches with SIMD where the target
/// has it. A scan of the whole copy therefore keeps pace with its disk. A line that is not text counts as holding the
/// marker, so that its parse rejects it.
fn holds(line: &[u8], marker: &[u8]) -> bool {
    match (std::str::from_utf8(line), std::str::from_utf8(marker)) {
        (Ok(line), Ok(marker)) => line.contains(marker),
        _ => true,
    }
}

/// Returns the seq and entry of `line` when the line is a command, and `None` otherwise.
/// Error cases:
/// - The line does not parse.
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
