//! The challenger's grace under slow polls: a poll is timed by the chain time it acts at, and a poll cycle longer than
//! the interval is kept in hand.

use super::challenges::{challenger_watch, challenges_sent, postings};
use super::*;

/// The challenger times a challenge by the chain time now: the poll's chain time plus the time since its read. A poll
/// that acts 400 seconds after reading chain time 3,000 acts at 3,400. With a 60-second poll the grace ends at 3,300,
/// so the challenge goes out then, though the chain time the poll read is earlier. A poll that acts after the window
/// has closed sends nothing.
#[tokio::test]
async fn a_poll_that_acts_late_is_timed_by_the_chain_time_it_acts_at() {
    let own = OwnLog::write("watch-challenge-late-poll");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-late-poll").paced(Duration::from_secs(60));
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    watch.note_read(Instant::now() - Duration::from_secs(700));
    watch.step(&fake, (AT, 2_999), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "acting at 3,699, after the window closed");
    let mut watch = challenger_watch("watch-challenge-late-poll-b").paced(Duration::from_secs(60));
    watch.note_read(Instant::now() - Duration::from_secs(400));
    watch.step(&fake, (AT, 3_000), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}

/// A poll cycle longer than the poll interval is kept in hand in place of the second poll interval. The cycle is the
/// time between two polls' chain reads, here 300 seconds. With a 60-second poll, the grace then ends 540 seconds
/// before the window closes, at 3,060, where two poll intervals would end it at 3,300.
#[tokio::test]
async fn a_measured_poll_cycle_longer_than_the_interval_is_kept_in_hand() {
    let own = OwnLog::write("watch-challenge-cycle");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-cycle").paced(Duration::from_secs(60));
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    let first = Instant::now();
    watch.note_read(first);
    // The second read is in the future, so no time has passed since it.
    watch.note_read(first + Duration::from_secs(300));
    watch.step(&fake, (AT, 3_059), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "before the grace's end, a cycle before the margin");
    watch.step(&fake, (AT, 3_060), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}
