//! The archive's backlog: the whole ranges not yet confirmed, when each was first seen whole, the oldest tail
//! waiting, and the `archive_upload_lagging` episode their wait opens. A range waits for a checkpoint past it to leave
//! its challenge window, which its wait is allowed besides `lag_alert`; a tail and a resume wait for no window.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;
use tracing::{info, warn};

use crate::archive::whole_ranges;
use crate::log::Manifest;
use crate::metrics::Metrics;

/// The ranges waiting for the archive.
pub(super) struct Backlog {
    lag_alert: Duration,
    /// The vault's challenge window, which a range's wait is allowed besides `lag_alert`; none until it is read.
    pub(super) window: Option<Duration>,
    /// The first range not yet confirmed, or found in the bucket at a resume.
    pub(super) next: u64,
    /// The whole ranges counted so far.
    pub(super) whole: u64,
    /// Each count of whole ranges when it was first seen, oldest first: a range below an entry's count and at
    /// or above the one before it waits from that entry's time.
    seen: VecDeque<(u64, Instant)>,
    /// When the resume under way began: until it ends, the bucket's state is unknown.
    resuming: Option<Instant>,
    /// When the resume that just ended began, which the ranges whole at its end wait from.
    resumed_from: Option<Instant>,
    /// Since when the tails have waited: the oldest checkpoint whose tail waits, or none while the copy cannot be read
    /// for its checkpoints, and the time.
    pub(super) tail: Option<(Option<u64>, Instant)>,
    /// Whether `archive_upload_lagging` is raised.
    raised: bool,
}

impl Backlog {
    /// An empty backlog, warning once a range has waited `lag_alert`.
    pub(super) fn new(lag_alert: Duration) -> Self {
        let (seen, resuming, resumed_from, tail) = (VecDeque::new(), None, None, None);
        Self { lag_alert, window: None, next: 0, whole: 0, seen, resuming, resumed_from, tail, raised: false }
    }

    /// Starts the clock of a resume, unless one already runs: a resume that has not reached the bucket for
    /// `lag_alert` raises the alert as a waiting range would.
    pub(super) fn resuming(&mut self) {
        self.resuming.get_or_insert_with(Instant::now);
    }

    /// Ends the resume at `next`, the first range the bucket lacks, keeping when each later range was first seen
    /// whole, so a new source carries an episode on rather than ending it; the ranges first seen whole next wait
    /// from the resume's start.
    pub(super) fn restart(&mut self, next: u64) {
        self.resumed_from = self.resuming.take();
        (self.next, self.whole) = (next, self.whole.max(next));
        self.seen.retain(|(count, _)| *count > next);
    }

    /// Counts the ranges `view` has made whole since the last call as waiting from now, or, at the first call after
    /// a resume, from the resume's start, and returns how many ranges `view` holds whole.
    /// Error cases:
    /// - the view's last listing cannot be read
    pub(super) fn observe(&mut self, view: &Manifest) -> anyhow::Result<u64> {
        let whole = whole_ranges(view)?;
        let since = self.resumed_from.take();
        if whole > self.whole {
            self.whole = whole;
            self.seen.push_back((whole, since.unwrap_or_else(Instant::now)));
        }
        Ok(whole)
    }

    /// Moves past the range at `next`, confirmed.
    pub(super) fn passed(&mut self) {
        self.next += 1;
    }

    /// Sets the backlog's metrics, and raises `archive_upload_lagging` once a tail or a resume has waited `lag_alert`,
    /// or the oldest waiting range that and the challenge window, or resolves it once none has.
    pub(super) fn check(&mut self, metrics: &Metrics) {
        while self.seen.front().is_some_and(|(count, _)| *count <= self.next) {
            self.seen.pop_front();
        }
        let pending = self.whole.saturating_sub(self.next);
        let oldest = self.seen.front().map(|(_, since)| *since).filter(|_| pending > 0);
        let tail = self.tail.map(|(_, since)| since);
        let longest = [self.resuming, oldest, tail].into_iter().flatten().min().map(|since| since.elapsed());
        let archive = &metrics.archive;
        archive.confirmed_ranges.set(i64::try_from(self.next).unwrap_or(i64::MAX));
        archive.pending_ranges.set(i64::try_from(pending).unwrap_or(i64::MAX));
        archive.oldest_pending_seconds.set(longest.map_or(0.0, |waited| waited.as_secs_f64()));
        let window = self.window.unwrap_or_default();
        let range = oldest.map(|since| since.elapsed().saturating_sub(window));
        let (resume, tail) = (self.resuming.map(|since| since.elapsed()), tail.map(|since| since.elapsed()));
        let over = |wait: Option<Duration>| wait.is_some_and(|wait| wait >= self.lag_alert);
        match over(range) || over(tail) || over(resume) {
            true if !self.raised => {
                self.raised = true;
                let (what, waited) = match (over(range), self.tail) {
                    (true, _) => (
                        format!("{pending} whole ranges of the log wait for the archive, the oldest"),
                        oldest.map(|since| since.elapsed()),
                    ),
                    (false, Some((Some(seq), _))) if over(tail) => {
                        (format!("the tail of the checkpoint at seq {seq} waits for the archive"), tail)
                    }
                    (false, Some((None, _))) if over(tail) => {
                        ("the copy's checkpoints wait to be read for their tails".to_owned(), tail)
                    }
                    _ => ("the uploader has not reached the bucket to resume".to_owned(), resume),
                };
                warn!(
                    alert = "archive_upload_lagging",
                    "{what} for {:?}: the host keeps the log and sequencing goes on; check the bucket, its keys, \
                     the node's route to it and the vault's finality",
                    waited.unwrap_or_default()
                );
            }
            true => {}
            _ if self.raised => {
                self.raised = false;
                info!(alert_resolved = "archive_upload_lagging", "the archive holds every range and tail that waited");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A range lags only once it has waited the challenge window and `lag_alert`, and a tail once it has waited
    /// `lag_alert`.
    #[tokio::test(start_paused = true)]
    async fn a_range_is_allowed_the_challenge_window_and_a_tail_is_not() {
        let (metrics, lag, window) = (Metrics::new(), Duration::from_secs(60), Duration::from_secs(600));
        let mut range = Backlog::new(lag);
        range.window = Some(window);
        (range.whole, range.seen) = (1, VecDeque::from([(1, Instant::now())]));
        tokio::time::advance(lag + Duration::from_secs(1)).await;
        range.check(&metrics);
        assert!(!range.raised, "a range within the window and lag_alert");
        tokio::time::advance(window).await;
        range.check(&metrics);
        assert!(range.raised, "a range past both");

        let mut tail = Backlog::new(lag);
        tail.window = Some(window);
        tail.tail = Some((Some(7), Instant::now()));
        tokio::time::advance(lag + Duration::from_secs(1)).await;
        tail.check(&metrics);
        assert!(tail.raised, "a tail waits for no window");
    }
}
