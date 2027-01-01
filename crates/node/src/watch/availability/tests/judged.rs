//! The judgment of a posting the copy has not reached, taken through to the watcher's own challenge: a copy that the
//! operator's stream leaves short of the checkpoint at 2499, whether it stalls or takes commands too slowly, is found
//! missing and challenged inside the checkpoint's challenge window, and one that takes them fast enough to hold the
//! checkpoint in time raises nothing.
//!
//! Each poll judges the posting as `Watcher::judge` does, with the time by which the copy must hold its seq taken from
//! the vault's record and window (`judge::reach_by`), and hands the challenger the posting as missing when the verdict
//! says so, as `Watcher::availability` does.

use std::time::Instant;

use super::challenges::{challenger_watch, challenges_sent, postings};
use super::*;
use crate::watch::check::{Checks, Held, Judged, Shown, Verdict};

/// The launch config's `log_grace`, two minutes.
const LOG_GRACE: Duration = Duration::from_secs(120);
/// When the checkpoint at 2499 was posted, in seconds of chain time.
const POSTED: u64 = 1_000;
/// The time between polls, in seconds: a minute keeps a window's polls few.
const POLL: u64 = 60;

/// The copy as the judgment reads it: its last command's seq. It holds the checkpoint's root once it reaches its seq,
/// and its operator sends no heartbeat.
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

/// What polling the window found: the chain time of the first poll that judged the posting missing, and of the poll
/// that sent the first challenge.
#[derive(Debug, PartialEq, Eq)]
struct Found {
    missing: Option<u64>,
    challenged: Option<u64>,
}

/// Polls every `POLL` seconds from the posting of the checkpoint at 2499 until its challenge window closes. Before
/// each poll the copy's tip is `tip_at` the seconds since the posting, and never past the log's last command.
async fn poll_window(name: &str, tip_at: impl Fn(u64) -> u64) -> Found {
    let own = OwnLog::write(name);
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch(name);
    let posting = postings(&fake, &[(2499, POSTED)])[0];
    let record = fake.records.lock().unwrap()[&2499].clone();
    let lead = crate::watch::judge::lead(LOG_GRACE, Some(&section(None)));
    let mut checks = Checks::new(LOG_GRACE);
    let start = Instant::now();
    let mut found = Found { missing: None, challenged: None };
    for elapsed in (0..WINDOW).step_by(POLL as usize) {
        let (now, time) = (start + Duration::from_secs(elapsed), POSTED + elapsed);
        let tip = tip_at(elapsed).min(2509);
        let reach_by = crate::watch::judge::reach_by(Some(&record), posting.root, Some(WINDOW), lead, (now, time));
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

/// A copy the stream gives one command a minute, which would hold the checkpoint two hours on, is judged missing once
/// the grace has passed and challenged the `[availability] grace` after that, well inside the window.
#[tokio::test]
async fn a_trickled_stream_under_a_posting_ends_in_a_challenge_inside_the_window() {
    let found = poll_window("watch-judged-trickle", |elapsed| 2350 + elapsed / POLL).await;
    assert_eq!(found, Found { missing: Some(POSTED + 120), challenged: Some(POSTED + 420) });
}

/// A copy the stream stops giving commands is judged missing once the grace has passed, and challenged after the
/// `[availability] grace`.
#[tokio::test]
async fn a_stalled_stream_under_a_posting_ends_in_a_challenge() {
    let found = poll_window("watch-judged-stall", |_| 2350).await;
    assert_eq!(found, Found { missing: Some(POSTED + 120), challenged: Some(POSTED + 420) });
}

/// A copy that takes five commands a minute holds the checkpoint about half an hour on, before the time it must: it is
/// never judged missing and draws no challenge.
#[tokio::test]
async fn a_copy_catching_up_in_time_raises_nothing() {
    let found = poll_window("watch-judged-catching-up", |elapsed| 2350 + 5 * elapsed / POLL).await;
    assert_eq!(found, Found { missing: None, challenged: None });
}

/// A copy that takes 119 commands in its first half hour and then one a minute would hold the checkpoint only after
/// the window closes. The pace it has kept since the posting holds the checkpoint in time until 47 minutes on, when
/// the copy is judged missing. The challenge follows five minutes later, inside the window.
#[tokio::test]
async fn a_copy_that_catches_up_fast_and_then_trickles_is_challenged_inside_the_window() {
    let tip_at = |elapsed: u64| match elapsed {
        0..=1_800 => 2350 + 119 * elapsed / 1_800,
        _ => 2469 + (elapsed - 1_800) / POLL,
    };
    let found = poll_window("watch-judged-slowing", tip_at).await;
    assert_eq!(found, Found { missing: Some(POSTED + 2_820), challenged: Some(POSTED + 3_120) });
}
