//! The archive's backlog: the whole ranges not yet confirmed, when each was first seen whole, the oldest tail
//! waiting, and the `archive_upload_lagging` episode their wait opens. A range waits for a checkpoint past it to leave
//! its challenge window, which its wait is allowed besides `lag_alert` once the window is read; a tail and a resume wait
//! for no window, and nor does a range left waiting by a resume that itself waited `lag_alert`.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::archive::whole_ranges;
use crate::log::Manifest;
use crate::metrics::Metrics;

/// The ranges waiting for the archive.
pub(super) struct Backlog {
    lag_alert: Duration,
    /// The vault's challenge window, which a range's wait is allowed besides `lag_alert`; none until it is read, and
    /// meanwhile no range is allowed any.
    pub(super) window: Option<Duration>,
    /// Whether a failed read of the window has been logged at warn.
    window_unread: bool,
    /// Whether the resume that ended last had waited `lag_alert`, past which the ranges it left wait for their upload
    /// with no window allowed.
    overran: bool,
    /// The first range not yet confirmed, or found in the bucket at a resume.
    pub(super) next: u64,
    /// The whole ranges counted so far.
    pub(super) whole: u64,
    /// Each count of whole ranges when it was first seen, oldest first: a range below an entry's count and at
    /// or above the one before it waits from that entry's time, and is allowed the challenge window unless a resume
    /// that waited `lag_alert` left it waiting, as it may then have waited for its upload alone.
    seen: VecDeque<(u64, Instant, bool)>,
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
        let (window, window_unread, overran, raised) = (None, false, false, false);
        let (next, whole) = (0, 0);
        Self { lag_alert, window, window_unread, overran, next, whole, seen, resuming, resumed_from, tail, raised }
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
        self.overran = self.resumed_from.is_some_and(|since| since.elapsed() >= self.lag_alert);
        (self.next, self.whole) = (next, self.whole.max(next));
        self.seen.retain(|(count, ..)| *count > next);
        if self.overran {
            self.seen.iter_mut().for_each(|(.., allowed)| *allowed = false);
        }
    }

    /// Counts the ranges `view` has made whole since the last call as waiting from now, or, at the first call after
    /// a resume, from the resume's start, and returns how many ranges `view` holds whole.
    /// Error cases:
    /// - the view's last listing cannot be read
    pub(super) fn observe(&mut self, view: &Manifest) -> anyhow::Result<u64> {
        let whole = whole_ranges(view)?;
        self.saw(whole);
        Ok(whole)
    }

    /// Counts the ranges up to `whole` not counted yet as waiting from now, or, at the first count after a resume,
    /// from the resume's start, with no challenge window allowed when that resume waited `lag_alert`.
    fn saw(&mut self, whole: u64) {
        let since = self.resumed_from.take();
        if whole > self.whole {
            self.whole = whole;
            let allowed = since.is_none() || !self.overran;
            self.seen.push_back((whole, since.unwrap_or_else(Instant::now), allowed));
        }
    }

    /// Takes the vault's challenge window once a read of it succeeds; a failed read is logged, at warn the first time,
    /// and tried again at the next read of the vault, no range being allowed any window meanwhile.
    pub(super) fn take_window(&mut self, read: anyhow::Result<Duration>) {
        match read {
            Ok(window) => self.window = Some(window),
            Err(e) if !std::mem::replace(&mut self.window_unread, true) => warn!(
                error = %e,
                "the vault's challenge window is unread: a range waiting for the archive is allowed none of it until \
                 a read succeeds"
            ),
            Err(e) => debug!(error = %e, "the vault's challenge window is still unread"),
        }
    }

    /// Moves past the range at `next`, confirmed.
    pub(super) fn passed(&mut self) {
        self.next += 1;
    }

    /// Sets the backlog's metrics, and raises `archive_upload_lagging` once a tail or a resume has waited `lag_alert`,
    /// or the oldest waiting range that and the challenge window, or resolves it once none has.
    pub(super) fn check(&mut self, metrics: &Metrics) {
        while self.seen.front().is_some_and(|(count, ..)| *count <= self.next) {
            self.seen.pop_front();
        }
        let pending = self.whole.saturating_sub(self.next);
        let front = self.seen.front().copied().filter(|_| pending > 0);
        let oldest = front.map(|(_, since, _)| since);
        let tail = self.tail.map(|(_, since)| since);
        let longest = [self.resuming, oldest, tail].into_iter().flatten().min().map(|since| since.elapsed());
        let archive = &metrics.archive;
        archive.confirmed_ranges.set(i64::try_from(self.next).unwrap_or(i64::MAX));
        archive.pending_ranges.set(i64::try_from(pending).unwrap_or(i64::MAX));
        archive.oldest_pending_seconds.set(longest.map_or(0.0, |waited| waited.as_secs_f64()));
        let window = self.window.unwrap_or_default();
        let range = front
            .map(|(_, since, allowed)| since.elapsed().saturating_sub(if allowed { window } else { Duration::ZERO }));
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
        range.saw(1);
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

    /// A range a resume that waited `lag_alert` left waiting is allowed no window, so the lag the resume raised does not
    /// resolve while the range waits for its upload; one a quick resume left keeps the window.
    #[tokio::test(start_paused = true)]
    async fn a_range_an_overrun_resume_left_is_allowed_no_window() {
        let (metrics, lag) = (Metrics::new(), Duration::from_secs(60));
        let mut backlog = Backlog::new(lag);
        backlog.window = Some(Duration::from_secs(600));
        backlog.resuming();
        tokio::time::advance(lag + Duration::from_secs(1)).await;
        backlog.check(&metrics);
        assert!(backlog.raised, "a resume that has not reached the bucket");
        backlog.restart(0);
        backlog.saw(1);
        backlog.check(&metrics);
        assert!(backlog.raised, "the range left by the resume still lags");

        let mut quick = Backlog::new(lag);
        quick.window = Some(Duration::from_secs(600));
        quick.resuming();
        tokio::time::advance(Duration::from_secs(1)).await;
        quick.restart(0);
        quick.saw(1);
        tokio::time::advance(lag).await;
        quick.check(&metrics);
        assert!(!quick.raised, "a quick resume's range keeps the window");
    }

    /// A failed read of the window allows no range any, and a later read sets it.
    #[test]
    fn an_unread_window_allows_none_until_a_read_succeeds() {
        let mut backlog = Backlog::new(Duration::from_secs(60));
        backlog.take_window(Err(anyhow::anyhow!("the vault is unreachable")));
        backlog.take_window(Err(anyhow::anyhow!("the vault is unreachable")));
        assert_eq!(backlog.window, None);
        backlog.take_window(Ok(Duration::from_secs(600)));
        assert_eq!(backlog.window, Some(Duration::from_secs(600)));
    }
}
