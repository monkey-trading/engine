//! The scan of the checked copy before the quote read's start, on a thread of its own: the listings every segment
//! before the read's first holds, and the classes they set, read whole, only a line holding a listing's marker parsed.
//! It reports once, by a channel the next read looks at; a scan whose copy the watcher replaced under it reports none,
//! and one the read no longer wants is stopped at its next line.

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

/// What a scan reports: what it found, or none when its copy was replaced during it.
type Report = anyhow::Result<Option<Found>>;

/// What the segments before the read's first hold.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// The listings they apply, in log order.
    pub listings: Vec<MarketSpec>,
    pub classes: Classes,
}

/// A running scan.
#[derive(Debug)]
pub(super) struct Scan {
    /// Set to stop the scan at its next line.
    stop: Arc<AtomicBool>,
    report: Receiver<Report>,
    /// The report once taken from the channel, before the read takes it (`wait`).
    taken: Option<Report>,
    started: Instant,
}

impl Scan {
    /// Starts the scan of the segments of the copy in `dir`, marked as `generation`, that start before seq `until`; it
    /// waits on `gate` first, when given, to give or close.
    /// Error cases:
    /// - the scan's thread cannot be started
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
                // A send fails only once the read has let the scan go, which wants no report.
                let _ = sender.send(scan(&dir, generation, until, &stopped));
            })
            .context("starting the scan of the copy's listings")?;
        Ok(Self { stop, report, taken: None, started: Instant::now() })
    }

    /// The scan's report, once it has made one.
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

    /// How long the scan has run.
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

/// What the segments of the copy in `dir` that start before seq `until` hold, taken only while `generation` marks the
/// copy checked across the scan; none when `stop` was set or the copy was replaced during it.
/// Error cases:
/// - the copy cannot be read, a listing does not parse, or a segment ends mid-line though a later one starts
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
/// - the segment cannot be read, a listing does not parse, or it ends mid-line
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
