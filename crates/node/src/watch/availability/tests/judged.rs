//! Tests that take the judgment of a posting the copy has not reached through to the watcher's own challenge.
//!
//! In each test, the operator's stream leaves the copy short of the checkpoint at 2499. A copy that stalls, or that
//! receives commands too slowly, is found missing and challenged inside the checkpoint's challenge window. So is one
//! whose watcher restarts between the judgment and the challenge, and one whose watcher first polls late in the
//! window. A copy that receives commands fast enough to hold the checkpoint in time raises nothing.
//!
//! Each poll judges the posting in the same way as `Watcher::judge_at`. The time by which the copy must hold the
//! checkpoint's seq comes from the vault's record and window (`judge::reach_by`). The poll then hands the challenger
//! the posting, marked missing when the verdict says so, in the same way as `Watcher::availability`.

use std::time::Instant;

use super::challenges::{challenger_watch, challenges_sent, postings};
use super::*;
use crate::watch::check::{Checks, Held, Judged, Shown, Verdict};

/// The launch config's `log_grace`, two minutes.
const LOG_GRACE: Duration = Duration::from_secs(120);
/// When the checkpoint at 2499 was posted, in seconds of chain time.
const POSTED: u64 = 1_000;
/// The time between polls, in seconds. A minute keeps the number of polls in a window small.
const POLL: u64 = 60;

/// The copy as the judgment reads it, given by the seq of its last command. It holds the checkpoint's root once it
/// reaches the checkpoint's seq. Its operator sends no heartbeat.
struct Tip(u64);

impl Held for Tip {
    fn last_seq(&self) -> Option<u64> {
        Some(self.0)
    }

    fn operator_head(&self) -> Option<u64> {
        None
    }

    fn root_at(&mut self, seq: u64) -> Shown {
        if self.0 >= seq { Shown::Is(B256::ZERO) } else { Shown::Coming }
    }

    fn link_at(&mut self, seq: u64) -> Shown {
        self.root_at(seq)
    }
}

/// What polling the window found. It holds the chain time of the first poll that judged the posting missing, and of the
/// poll that sent the first challenge.
#[derive(Debug, PartialEq, Eq)]
struct Found {
    missing: Option<u64>,
    challenged: Option<u64>,
}

/// Polls every `POLL` seconds until the challenge window of the checkpoint at 2499 closes, and returns what the polls
/// found. The first poll comes `first` seconds after the posting. Before each poll, the copy's tip is `tip_at` the
/// seconds since the posting, capped at the log's last command. At `restart`, seconds after the posting, the watcher
/// starts again with nothing held in memory.
async fn poll_window(name: &str, tip_at: impl Fn(u64) -> u64, first: u64, restart: Option<u64>) -> Found {
    let own = OwnLog::write(name);
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch(name).paced(Duration::from_secs(POLL));
    let posting = postings(&fake, &[(2499, POSTED)])[0];
    let record = fake.records.lock().unwrap()[&2499].clone();
    let lead = crate::watch::judge::lead(Duration::from_secs(POLL), Some(&section(None)));
    let mut checks = Checks::new(LOG_GRACE);
    let start = Instant::now();
    let mut found = Found { missing: None, challenged: None };
    for elapsed in (first..WINDOW).step_by(POLL as usize) {
        if restart == Some(elapsed) {
            checks = Checks::new(LOG_GRACE);
            watch = challenger_watch(&format!("{name}-restarted")).paced(Duration::from_secs(POLL));
        }
        let (now, time) = (start + Duration::from_secs(elapsed), POSTED + elapsed);
        let tip = tip_at(elapsed).min(2509);
        // The watcher holds a posting open once it has found it missing, across a restart too.
        let open = found.missing.is_some();
        let reach_by =
            crate::watch::judge::reach_by((Some(&record), posting.root, open), Some(WINDOW), lead, (now, time));
        let verdict = checks.judge_by(Judged::Checkpoint(2499, posting.root), &mut Tip(tip), now, reach_by);
        let missing = matches!(verdict, Verdict::Missing { .. });
        if missing {
            found.missing.get_or_insert(time);
        }
        watch.step(&fake, (AT, time), &[Posting { missing, ..posting }], Some(&copy(&own, Some(tip)))).await;
        if found.challenged.is_none() && !challenges_sent(&fake).is_empty() {
            found.challenged = Some(time);
        }
    }
    found
}

/// Returns the copy's tip at `elapsed` seconds after the posting, for a copy that receives 119 commands in the first
/// half hour and then one a minute. It would hold the checkpoint only as the window closes.
fn catching_up_then_trickling(elapsed: u64) -> u64 {
    match elapsed {
        0..=1_800 => 2350 + 119 * elapsed / 1_800,
        _ => 2469 + (elapsed - 1_800) / POLL,
    }
}

/// A copy that the stream gives one command a minute would hold the checkpoint about two and a half hours on. It is
/// judged missing once the grace has passed, and challenged the `[availability] grace` after that, well inside the
/// window.
#[tokio::test]
async fn a_trickled_stream_under_a_posting_ends_in_a_challenge_inside_the_window() {
    let found = poll_window("watch-judged-trickle", |elapsed| 2350 + elapsed / POLL, 0, None).await;
    assert_eq!(found, Found { missing: Some(POSTED + 120), challenged: Some(POSTED + 420) });
}

/// A copy that the stream stops giving commands is judged missing once the grace has passed. It is challenged after
/// the `[availability] grace`.
#[tokio::test]
async fn a_stalled_stream_under_a_posting_ends_in_a_challenge() {
    let found = poll_window("watch-judged-stall", |_| 2350, 0, None).await;
    assert_eq!(found, Found { missing: Some(POSTED + 120), challenged: Some(POSTED + 420) });
}

/// A copy that receives five commands a minute holds the checkpoint about half an hour on, before the time by which it
/// must. It is never judged missing, and draws no challenge.
#[tokio::test]
async fn a_copy_catching_up_in_time_raises_nothing() {
    let found = poll_window("watch-judged-catching-up", |elapsed| 2350 + 5 * elapsed / POLL, 0, None).await;
    assert_eq!(found, Found { missing: None, challenged: None });
}

/// A copy that catches up fast and then trickles keeps a pace that holds the checkpoint in time for most of the
/// window. Its pace no longer does 45 minutes on, when the copy is judged missing. The challenge follows five minutes
/// later, inside the window.
#[tokio::test]
async fn a_copy_that_catches_up_fast_and_then_trickles_is_challenged_inside_the_window() {
    let found = poll_window("watch-judged-slowing", catching_up_then_trickling, 0, None).await;
    assert_eq!(found, Found { missing: Some(POSTED + 2_700), challenged: Some(POSTED + 3_000) });
}

/// This test restarts the watcher of the same copy 49 minutes on, after the judgment and before the challenge.
/// The restarted watcher has no wait and no time found short in memory. At 50 minutes, the time by which the copy
/// must hold the checkpoint, the copy is judged missing at once. The challenge follows five minutes later, inside the
/// window.
#[tokio::test]
async fn a_watcher_restarted_between_the_judgment_and_the_challenge_still_challenges_inside_the_window() {
    let found = poll_window("watch-judged-restart", catching_up_then_trickling, 0, Some(2_940)).await;
    assert_eq!(found.challenged, Some(POSTED + 3_300));
}

/// This test starts a watcher of the same copy 55 minutes on, after the time by which the copy must hold the
/// checkpoint. The copy is judged missing at once. The full grace would end as the window closes. The challenger's
/// grace therefore ends `CHALLENGE_MARGIN` and two polls before the window closes, at 55 minutes. The challenge goes
/// out at the first poll.
#[tokio::test]
async fn a_watcher_started_late_in_the_window_challenges_before_it_closes() {
    let found = poll_window("watch-judged-late", catching_up_then_trickling, 3_300, None).await;
    assert_eq!(found, Found { missing: Some(POSTED + 3_300), challenged: Some(POSTED + 3_300) });
}
