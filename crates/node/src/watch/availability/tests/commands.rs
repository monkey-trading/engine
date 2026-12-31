//! A replay dispute's command requests, which share the contract's challenge ids with range challenges.

use super::challenges::{challenger_watch, challenges_sent, posted_2499, postings};
use super::*;

/// A command request of the posting the copy lacks, at the index of the range the watcher will challenge, open and then
/// answered: it stands in the way of no range challenge and queues no read-back.
#[tokio::test]
async fn a_command_request_challenges_no_range_and_is_read_back_as_none() {
    let own = OwnLog::write("watch-command-request");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-command-request");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let mut request = own.challenge(2);
    (request.challenger, request.epoch, request.postedAt, request.command) =
        (Address::repeat_byte(0xdd), 1, 1_000, true);
    fake.challenges.lock().unwrap().push(request);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    assert!(!watch.is_challenged(&posted_2499(&own, 2)), "the open request challenges no range");
    fake.challenges.lock().unwrap()[0].status = PUBLISHED;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert!(!watch.is_challenged(&posted_2499(&own, 2)) && watch.unread.is_empty(), "the answered one publishes none");
    assert_eq!(challenges_sent(&fake), [(2499, 2)], "the range is challenged in its own right");
}

/// A replay takes no range from an answered command request.
#[tokio::test]
async fn a_replay_takes_no_range_from_a_command_request() {
    let own = OwnLog::write("watch-command-standing");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let mut request = own.challenge(0);
    (request.status, request.command) = (PUBLISHED, true);
    fake.challenges.lock().unwrap().push(request);
    let ranges = standing_ranges(&fake, CONTRACT, AT).await.unwrap();
    assert_eq!(ranges.iter().map(|range| range.first_seq).collect::<Vec<_>>(), [2200]);
}
