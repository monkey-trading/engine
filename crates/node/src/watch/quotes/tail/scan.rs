//! The scan of the checked copy before the quote read's start, which runs on a thread of its own.
//!
//! The read of the copy starts at its last segment, so it does not see the listings in the earlier segments. The scan
//! reads every segment before the read's first segment. It finds the listings that those segments hold, and the classes
//! that those listings set. The scan parses only the lines that hold a listing's marker.
//!
//! The scan reports once, through a channel that the next read looks at. A scan whose copy the watcher replaced during
//! the scan reports nothing. A scan that the read no longer wants stops at its next line.
//!
//! The scan takes no quotes. The read in `tail` takes them.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use engine_core::market::MarketSpec;

use crate::log::list_segments;
use crate::vote::copy::{Generation, applied, checked, length, listed, whole_lines};
use crate::watch::quotes::tail::{Classes, command, holds_listing, note};

/// What a scan reports. It is what the scan found, or `None` when its copy was replaced during the scan.
type Report = anyhow::Result<Option<Found>>;

/// What the segments before the read's first segment hold.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// The listings that the segments apply, in log order.
    pub listings: Vec<MarketSpec>,
    pub classes: Classes,
}

/// A running scan.
#[derive(Debug)]
pub(super) struct Scan {
    /// A flag that, once set, stops the scan at its next line.
    stop: Arc<AtomicBool>,
    report: Receiver<Report>,
    /// The report, once `wait` has taken it from the channel and before the read takes it.
    taken: Option<Report>,
    started: Instant,
}

impl Scan {
    /// Starts the scan of the segments of the copy in `dir`, marked as `generation`, that start before seq `until`.
    /// When `gate` is given, the scan first waits for it to give a value or close. Error cases:
    /// - The scan's thread cannot be started.
    pub(super) fn start(
        dir: &Path,
        generation: Generation,
        until: u64,
        gate: Option<Receiver<()>>,
    ) -> anyhow::Result<Self> {
        let (stop, (sender, report)) = (Arc::new(AtomicBool::new(false)), channel());
        let (dir, stopped) = (dir.to_path_buf(), stop.clone());
        std::thread::Builder::new()
            .name("quote-listings".into())
            .spawn(move || {
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                // A send fails only once the read has let the scan go. The read then wants no report.
                let _ = sender.send(scan(&dir, generation, until, &stopped));
            })
            .context("starting the scan of the copy's listings")?;
        Ok(Self { stop, report, taken: None, started: Instant::now() })
    }

    /// Returns the scan's report, once the scan has made one. Returns an error as the report when the scan's thread
    /// stopped without one.
    pub(super) fn reported(&mut self) -> Option<Report> {
        if let Some(report) = self.taken.take() {
            return Some(report);
        }
        match self.report.try_recv() {
            Ok(report) => Some(report),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("the scan of the copy's listings stopped"))),
        }
    }

    /// Waits for the scan's report, which `reported` then gives.
    #[cfg(test)]
    pub(super) fn wait(&mut self) {
        if self.taken.is_none() {
            self.taken = Some(self.report.recv().unwrap_or_else(|_| Err(anyhow::anyhow!("the scan stopped"))));
        }
    }

    /// Returns how long the scan has run.
    pub(super) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for Scan {
    /// Stops the scan, which the read no longer wants.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Returns what the segments of the copy in `dir` that start before seq `until` hold. The result counts only while
/// `generation` marks the copy as checked across the scan. Returns `None` when `stop` was set, or when the copy was
/// replaced during the scan.
/// Error cases:
/// - The copy cannot be read, or a listing does not parse.
/// - A segment ends mid-line, although a later segment starts.
fn scan(dir: &Path, generation: Generation, until: u64, stop: &AtomicBool) -> Report {
    let mut found = Found::default();
    let segments: Vec<(u64, PathBuf)> = list_segments(dir)?.into_iter().filter(|(first, _)| *first < until).collect();
    let read = segments.iter().try_for_each(|(_, path)| read_segment(path, &mut found, stop));
    if stop.load(Ordering::Relaxed) || checked(dir)? != Some(generation) {
        return Ok(None);
    }
    read?;
    Ok(Some(found))
}

/// Takes the listings of the segment at `path` into `found`, until `stop` is set.
/// Error cases:
/// - The segment cannot be read, or a listing does not parse.
/// - The segment ends mid-line.
fn read_segment(path: &Path, found: &mut Found, stop: &AtomicBool) -> anyhow::Result<()> {
    let end = whole_lines(path, 0, |line| {
        if stop.load(Ordering::Relaxed) {
            return Ok(ControlFlow::Break(()));
        }
        if holds_listing(line)
            && let Some((seq, entry)) = command(line)?
            && applied(&entry)
        {
            for spec in listed(&entry.sequenced.cmd) {
                note(&mut found.classes, seq, spec);
                found.listings.push(spec.clone());
            }
        }
        Ok(ControlFlow::Continue(()))
    })?;
    if !stop.load(Ordering::Relaxed) && end < length(path)? {
        bail!("{} ends mid-line though a later segment starts", path.display());
    }
    Ok(())
}
