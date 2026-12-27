//! Whether a poll read every kept range's posting standing, which a range must be before it fills the copy.

use std::collections::BTreeSet;

use super::*;

/// A poll that reads the kept range's posting standing says so; one whose read of it fails does not, so the copy takes
/// nothing from the range then.
#[tokio::test]
async fn a_poll_says_whether_it_read_every_kept_postings_standing() {
    let own = OwnLog::write("watch-availability-standing");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-standing-kept");
    let mut watch = Watch::open(&section(None), &dir, 31_337, Ranges::default()).unwrap();
    assert!(!watch.standing(), "nothing read before the first poll");
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(watch.standing(), "the kept range's posting was read standing");
    *fake.fail_records.lock().unwrap() = 64;
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(!watch.standing(), "its posting could not be read");
}

/// The postings whose ranges may fill the copy: those the copy is held short of, and none after a poll that could not
/// read a kept range's posting.
#[tokio::test]
async fn a_range_fills_the_copy_only_for_a_missing_posting_after_a_standing_read() {
    let own = OwnLog::write("watch-availability-fillable");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let mut watch =
        Watch::open(&section(None), &scratch_dir("watch-fillable-kept"), 31_337, Ranges::default()).unwrap();
    let postings = [
        Posting { seq: 2499, root: B256::ZERO, missing: true },
        Posting { seq: 1199, root: B256::ZERO, missing: false },
    ];
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert_eq!(fillable(&watch, &postings), Some(BTreeSet::from([2499])), "only the posting held missing");
    *fake.fail_records.lock().unwrap() = 64;
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert_eq!(fillable(&watch, &postings), None, "nothing after a poll that could not read its posting");
}

/// The chain's ranges a custody replay takes: a published range whose posting stands, and neither one whose posting
/// the vault no longer holds nor one no provider gives.
#[tokio::test]
async fn the_chain_gives_a_replay_only_the_readable_ranges_whose_postings_stand() {
    let own = OwnLog::write("watch-availability-standing-ranges");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 0);
    publish(&fake, &own, 1);
    let firsts = |ranges: Vec<crate::availability::published::Published>| -> Vec<u64> {
        ranges.iter().map(|range| range.first_seq).collect()
    };
    assert_eq!(firsts(standing_ranges(&fake, CONTRACT, AT).await.unwrap()), [1200, 2200]);
    *fake.fail_calls.lock().unwrap() = 1;
    assert_eq!(firsts(standing_ranges(&fake, CONTRACT, AT).await.unwrap()), [2200], "the unreadable one is left out");
    // Both ranges answer challenges to the checkpoint at seq 2499, struck and posted again there with other points.
    fake.records.lock().unwrap().get_mut(&2499).unwrap().points = FixedBytes::from([8; 32]);
    let struck = firsts(standing_ranges(&fake, CONTRACT, AT).await.unwrap());
    assert!(struck.is_empty(), "a struck posting's ranges are left out: {struck:?}");
}
