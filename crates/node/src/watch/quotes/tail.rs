//! The watcher's read of its own checked copy of the log for the quotes to check: each `Prices` command's venue quotes,
//! with each market's asset class and the listings the copy applies, read from where the last read stopped and within
//! a budget of bytes, as `engine vote` reads the same copy (`vote::copy`). It starts at the copy's end when the watcher
//! starts, since its record holds nothing older; a copy checked afresh, set aside or cut back is read again from where
//! it is then.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::Path;

use anyhow::Context;
use engine_core::command::Command;
use engine_core::market::MarketSpec;
use engine_core::price::SourceQuote;
use engine_core::types::{AssetClass, MarketId, Millis};

use crate::log::{LogEntry, list_segments};
use crate::vote::copy::{Generation, LISTINGS, LineHead, applied, checked, length, listed, whole_lines};

/// The marker a `Prices` command's line holds: a line holding no marker this read takes is not parsed whole.
const PRICES: &[u8] = b"\"type\":\"prices\"";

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
    pub quotes: Vec<Logged>,
    /// The listings the copy applied, in log order.
    pub listings: Vec<MarketSpec>,
}

/// Where the read of the copy stands, and each market's asset class by the listings it has read.
#[derive(Debug, Default)]
pub(crate) struct Tail {
    generation: Option<Generation>,
    segment: u64,
    offset: u64,
    /// The place of the copy's end at its first read, by segment and offset: quotes before it are not taken, since the
    /// record holds nothing that old.
    quotes_from: (u64, u64),
    classes: BTreeMap<MarketId, Vec<(u64, AssetClass)>>,
}

impl Tail {
    /// The asset class of `market` as the listings at or before `seq` set it; none when none the read took did.
    pub(crate) fn class_at(&self, market: MarketId, seq: u64) -> Option<AssetClass> {
        self.classes.get(&market)?.iter().rev().find(|(at, _)| *at <= seq).map(|(_, class)| *class)
    }

    /// Reads the checked copy in `dir` from where the last read stopped, until the line that takes the bytes read past
    /// `budget` or the copy's end. The first read of a copy, the start's or that of a copy checked afresh, takes its
    /// listings from the start and its quotes only from the end it found then; a copy that no longer holds where the
    /// read stopped is read again from its start, quotes included. A copy with no mark is not read, and a read of one
    /// whose mark changed during it is dropped.
    /// Error cases:
    /// - the mark or the copy cannot be read, or a line does not parse
    pub(crate) fn read(&mut self, dir: &Path, budget: u64) -> anyhow::Result<Read> {
        let Some(generation) = checked(dir)? else { return Ok(Read::default()) };
        if self.generation != Some(generation) {
            *self = Self { generation: Some(generation), quotes_from: end_of(dir)?, ..Self::default() };
        }
        let read = self.read_checked(dir, budget);
        if checked(dir)? != Some(generation) {
            *self = Self::default();
            return Ok(Read::default());
        }
        read
    }

    /// `read`'s pass over the copy in `dir`, taking quotes only from the place of the copy's end at its first read.
    /// Error cases:
    /// - as `read`'s
    fn read_checked(&mut self, dir: &Path, budget: u64) -> anyhow::Result<Read> {
        let segments = list_segments(dir)?;
        let start = match segments.iter().position(|(first, _)| *first == self.segment) {
            Some(at) if length(&segments[at].1)? >= self.offset => at,
            _ => {
                (self.segment, self.offset) = (0, 0);
                0
            }
        };
        let (mut out, mut left) = (Read::default(), budget);
        let quotes_from = self.quotes_from;
        for (at, (first, path)) in segments.iter().enumerate().skip(start) {
            let from = if at == start && *first == self.segment { self.offset } else { 0 };
            let mut offset = from;
            let end = whole_lines(path, from, |line| {
                let past_start = (*first, offset) >= quotes_from;
                offset += line.len() as u64;
                self.take(line, past_start, &mut out)?;
                left = left.saturating_sub(line.len() as u64);
                Ok(if left == 0 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
            })?;
            (self.segment, self.offset) = (*first, end);
            if left == 0 {
                break;
            }
        }
        Ok(out)
    }

    /// Takes one whole line: an applied listing sets its markets' classes and is handed on, and a `Prices` command's
    /// quotes are handed on when `quotes` says the line is past where quotes are taken from.
    /// Error cases:
    /// - the line does not parse
    fn take(&mut self, line: &[u8], quotes: bool, out: &mut Read) -> anyhow::Result<()> {
        let holds = |marker: &[u8]| line.windows(marker.len()).any(|window| window == marker);
        let lists = LISTINGS.iter().any(|marker| holds(marker));
        if !lists && !(quotes && holds(PRICES)) {
            return Ok(());
        }
        let head: LineHead = serde_json::from_slice(line).context("a line of the copy does not parse")?;
        let (true, Some(seq)) = (head.entry == "command", head.seq) else { return Ok(()) };
        let LogEntry::Command(entry) = serde_json::from_slice(line).context("a command in the copy does not parse")?
        else {
            return Ok(());
        };
        if let Command::Prices { market, quotes: logged } = &entry.sequenced.cmd {
            if quotes {
                let stamp = entry.sequenced.ts;
                out.quotes.extend(logged.iter().map(|quote| Logged {
                    seq,
                    stamp,
                    market: *market,
                    quote: quote.clone(),
                }));
            }
            return Ok(());
        }
        if !lists || !applied(&entry) {
            return Ok(());
        }
        for spec in listed(&entry.sequenced.cmd) {
            let classes = self.classes.entry(spec.id).or_default();
            if classes.last().map(|(_, class)| *class) != Some(spec.asset_class) {
                classes.push((seq, spec.asset_class));
            }
            out.listings.push(spec.clone());
        }
        Ok(())
    }
}

/// The place of the copy's end in `dir`: its last segment's first seq and length.
/// Error cases:
/// - the copy's segments cannot be listed or measured
fn end_of(dir: &Path) -> anyhow::Result<(u64, u64)> {
    match list_segments(dir)?.last() {
        Some((first, path)) => Ok((*first, length(path)?)),
        None => Ok((0, 0)),
    }
}

#[cfg(test)]
mod tests;
