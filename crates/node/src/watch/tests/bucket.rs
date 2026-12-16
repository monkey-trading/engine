//! A watcher that starts when no operator serves reads the log from the archive's bucket alone, through the newest
//! posted checkpoint the bucket holds, and judges what the vault posted over what the bucket does not hold.

use std::time::{Duration, Instant};

use engine_core::eip712::B256;

use super::copy::{checkpoints, open};
use crate::archive::origin::{bucket_of, log_of, upload};
use crate::archive::range_seqs;
use crate::archive::stand_in::StandIn;
use crate::standby::archive::ArchiveClient;
use crate::test_support::{SEGMENT_COMMANDS, scratch_dir};
use crate::watch::bucket::fill;
use crate::watch::check::{Checks, Held, Judged, Verdict};

#[tokio::test]
async fn the_log_is_read_from_the_bucket_through_the_newest_posted_checkpoint_it_holds() {
    let (bucket, (operator, view)) = (StandIn::start().await, log_of("watch-bucket-operator", 2).await);
    upload(&bucket, &operator, &view, 2);
    let held = checkpoints(&operator);
    let (through, root) =
        *held.iter().rev().find(|(seq, _)| *seq < 2 * range_seqs()).expect("a checkpoint in the ranges");
    // The vault's newest checkpoint is one the operator never published: its seq is past the bucket's ranges, and
    // the root is not one of the log's.
    let false_post = (3 * range_seqs(), B256::from([0x66; 32]));
    let archive = ArchiveClient::of(bucket.client.clone());
    let copy = scratch_dir("watch-bucket-copy");
    let read = fill(&archive, &bucket_of(&bucket), &copy, &[(through, root), false_post], SEGMENT_COMMANDS)
        .await
        .expect("the bucket holds the log through the honest checkpoint");
    assert_eq!(read, through, "the false checkpoint the bucket cannot serve is skipped for the one before it");

    let mut follower = open(&copy);
    assert_eq!(follower.last_seq(), Some(through), "the copy ends at the checkpoint it was read through");
    let mut checks = Checks::new(Duration::from_secs(60));
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Checkpoint(through, root), &mut follower, now), Verdict::Matches);
    // A false checkpoint at a seq inside the copy, with no entry of its own, holds no root there.
    let inside = (0..through).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    assert_eq!(
        checks.judge(Judged::Checkpoint(inside, false_post.1), &mut follower, now),
        Verdict::Differs { held: None }
    );
    // The false checkpoint past the copy: no source serves its commands, so the copy never moves toward it.
    let beyond = Judged::Checkpoint(false_post.0, false_post.1);
    assert_eq!(checks.judge(beyond, &mut follower, now), Verdict::Waiting);
    assert_eq!(
        checks.judge(beyond, &mut follower, now + Duration::from_secs(60)),
        Verdict::Missing { from: through + 1, to: false_post.0 },
        "a checkpoint over commands no source serves names the missing range"
    );
}

#[tokio::test]
async fn a_bucket_that_holds_the_log_through_none_of_the_checkpoints_fills_nothing() {
    let bucket = StandIn::start().await;
    let archive = ArchiveClient::of(bucket.client.clone());
    let copy = scratch_dir("watch-bucket-empty");
    let read = fill(&archive, &bucket_of(&bucket), &copy, &[(5, B256::from([1; 32]))], SEGMENT_COMMANDS).await;
    assert!(read.is_err(), "an empty bucket gave a log");
    let none = fill(&archive, &bucket_of(&bucket), &copy, &[], SEGMENT_COMMANDS).await;
    assert!(none.is_err(), "no posted checkpoint gave a log");
}

#[tokio::test]
async fn segments_a_failed_backfill_left_are_set_aside_before_the_log_is_read_from_the_bucket() {
    let (bucket, (operator, view)) = (StandIn::start().await, log_of("watch-bucket-leftovers", 2).await);
    upload(&bucket, &operator, &view, 2);
    let held = checkpoints(&operator);
    let posted = *held.iter().rev().find(|(seq, _)| *seq < 2 * range_seqs()).expect("a checkpoint in the ranges");
    let mut segments: Vec<_> = std::fs::read_dir(&operator)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| stem.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    segments.sort();
    assert!(segments.len() >= 2, "the operator's log has several segments");
    let archive = ArchiveClient::of(bucket.client.clone());
    // One leftover segment would take the bucket's log after it; two or more, unlisted, refuse the open.
    for (case, leftovers) in [(1, &segments[..1]), (2, &segments[..2])] {
        let copy = scratch_dir(&format!("watch-bucket-leftovers-copy-{case}"));
        std::fs::create_dir_all(&copy).unwrap();
        for segment in leftovers {
            std::fs::copy(segment, copy.join(segment.file_name().unwrap())).unwrap();
        }
        let read = fill(&archive, &bucket_of(&bucket), &copy, &[posted], SEGMENT_COMMANDS)
            .await
            .expect("the bucket's log is written over the leftovers");
        assert_eq!(read, posted.0);
        assert_eq!(open(&copy).last_seq(), Some(posted.0), "the copy is the bucket's log alone");
        let aside = copy.with_extension("partial");
        assert_eq!(std::fs::read_dir(&aside).unwrap().count(), leftovers.len(), "the leftovers are kept aside");
    }
}
