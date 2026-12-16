//! A watcher reads the log from the archive's bucket alone when no operator serves, through the newest posted
//! checkpoint the bucket holds: at a start with nothing kept, and to catch a trailing copy up; and judges what the vault
//! posted over what the bucket does not hold.

use std::time::{Duration, Instant};

use engine_core::eip712::B256;

use super::copy::{checkpoints, open};
use crate::archive::origin::{bucket_of, log_of, upload};
use crate::archive::range_seqs;
use crate::archive::stand_in::{StandIn, test_log};
use crate::archive::{compress, range_bytes, range_key};
use crate::standby::archive::ArchiveClient;
use crate::test_support::{SEGMENT_COMMANDS, published_manifest, scratch_dir, scratch_path};
use crate::watch::bucket::fill;
use crate::watch::check::{Checks, Held, Judged, Verdict};
use crate::watch::config::FollowSection;
use crate::watch::following::{Deployment, Following};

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
async fn what_a_failed_backfill_left_is_set_aside_before_the_bucket_log_is_written() {
    let (bucket, (operator, view)) = (StandIn::start().await, log_of("watch-bucket-leftovers", 2).await);
    upload(&bucket, &operator, &view, 2);
    let held = checkpoints(&operator);
    let posted = *held.iter().rev().find(|(seq, _)| *seq < 2 * range_seqs()).expect("a checkpoint in the ranges");
    let mut segments: Vec<_> = std::fs::read_dir(&operator)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().and_then(|name| name.to_str()).and_then(crate::log::segment_seq).is_some())
        .collect();
    segments.sort();
    assert!(segments.len() >= 2, "the operator's log has several segments");
    let archive = ArchiveClient::of(bucket.client.clone());
    // One leftover segment would take the bucket's log after it, and two or more, unlisted, refuse the open; an
    // earlier start's aside is replaced; an empty directory, as a backfill that fetched nothing leaves, sets nothing
    // aside.
    let cases: [(&str, &[std::path::PathBuf], bool); 3] =
        [("one", &segments[..1], false), ("two-over-an-earlier-aside", &segments[..2], true), ("empty", &[], false)];
    for (case, leftovers, earlier) in cases {
        let copy = scratch_dir(&format!("watch-bucket-leftovers-copy-{case}"));
        let aside = scratch_path(&format!("watch-bucket-leftovers-copy-{case}.partial"));
        std::fs::create_dir_all(&copy).unwrap();
        for segment in leftovers {
            std::fs::copy(segment, copy.join(segment.file_name().unwrap())).unwrap();
        }
        if earlier {
            std::fs::create_dir_all(&aside).unwrap();
            std::fs::write(aside.join("earlier"), b"an earlier start's leftovers").unwrap();
        }
        let read = fill(&archive, &bucket_of(&bucket), &copy, &[posted], SEGMENT_COMMANDS)
            .await
            .unwrap_or_else(|e| panic!("{case}: the bucket's log is written over the leftovers: {e:#}"));
        assert_eq!(read, posted.0, "{case}");
        assert_eq!(open(&copy).last_seq(), Some(posted.0), "{case}: the copy is the bucket's log alone");
        match leftovers.len() {
            0 => assert!(!aside.exists(), "{case}: nothing is set aside"),
            count => {
                let kept: Vec<_> = std::fs::read_dir(&aside).unwrap().map(|entry| entry.unwrap().file_name()).collect();
                assert_eq!(kept.len(), count, "{case}: the leftovers alone are kept aside: {kept:?}");
            }
        }
    }
}

/// A log of two ranges in a stand-in bucket, a copy filled from it through a checkpoint in the first range, and that
/// checkpoint and the last in the second range.
async fn trailing(name: &str) -> (StandIn, std::path::PathBuf, std::path::PathBuf, (u64, B256), (u64, B256)) {
    let (bucket, (operator, view)) = (StandIn::start().await, log_of(name, 2).await);
    upload(&bucket, &operator, &view, 2);
    let held = checkpoints(&operator);
    let early = *held.iter().find(|(seq, _)| *seq < range_seqs()).expect("a checkpoint in the first range");
    let late = *held.iter().rev().find(|(seq, _)| *seq < 2 * range_seqs()).expect("a checkpoint in the ranges");
    assert!(late.0 > early.0);
    let copy = scratch_dir(&format!("{name}-copy"));
    let archive = ArchiveClient::of(bucket.client.clone());
    fill(&archive, &bucket_of(&bucket), &copy, &[early], SEGMENT_COMMANDS)
        .await
        .expect("the copy through the early one");
    (bucket, operator, copy, early, late)
}

/// A `Following` over the copy in `copy`, reading `bucket`, after a whole round of operators failed when `failed`.
fn following(copy: &std::path::Path, bucket: &StandIn, failed: bool) -> Following {
    let follow = FollowSection {
        operators: vec!["https://127.0.0.1:9".to_owned()],
        mirrors: Vec::new(),
        bucket: None,
        pq_key_id: None,
        alpha_classical: true,
        danger_accept_invalid_certs: true,
    };
    let deployment = Deployment { chain_id: 31_337, vault: engine_core::types::AccountId([0; 20]) };
    Following::over(open(copy), deployment, follow).reading(
        ArchiveClient::of(bucket.client.clone()),
        bucket_of(bucket),
        failed,
    )
}

#[tokio::test]
async fn a_copy_that_trails_catches_up_from_the_bucket_once_no_operator_serves() {
    let (bucket, _operator, copy, early, late) = trailing("watch-bucket-catch-up").await;

    // While the operators have not all failed, the bucket is not read.
    let mut serving = following(&copy, &bucket, false);
    serving.catch_up_from_bucket(&[early, late]).await;
    assert_eq!(serving.follower().unwrap().last_seq(), Some(early.0));
    drop(serving);

    // Once a whole round has failed, the copy takes the bucket's log through the newest checkpoint the bucket holds,
    // a forged one past its ranges skipped, a few KiB at a time.
    let mut failed = following(&copy, &bucket, true);
    let forged = (3 * range_seqs(), B256::from([0x66; 32]));
    failed.catch_up_from_bucket(&[early, late, forged]).await;
    let follower = failed.follower().unwrap();
    assert_eq!(follower.last_seq(), Some(late.0), "the copy caught up through the late checkpoint");
    let mut checks = Checks::new(Duration::from_secs(60));
    assert_eq!(checks.judge(Judged::Checkpoint(late.0, late.1), follower, Instant::now()), Verdict::Matches);
    drop(failed);
    // The copy holds what it took: a reopening replays it to the same tip.
    assert_eq!(open(&copy).last_seq(), Some(late.0));
}

#[tokio::test]
async fn a_checkpoint_the_bucket_does_not_hold_at_its_root_leaves_the_copy_as_it_was() {
    let (bucket, _operator, copy, early, late) = trailing("watch-bucket-catch-up-root").await;
    let mut failed = following(&copy, &bucket, true);
    failed.catch_up_from_bucket(&[(late.0, B256::from([0x66; 32]))]).await;
    assert_eq!(failed.follower().unwrap().last_seq(), Some(early.0), "nothing is taken");
    assert_eq!(failed.refused(), None);
}

#[tokio::test]
async fn an_entry_the_replay_refuses_ends_the_following() {
    let (bucket, operator, copy, early, late) = trailing("watch-bucket-catch-up-refused").await;
    // The bucket's second range holds a checkpoint before the late one whose root its replay does not reach.
    let between = checkpoints(&operator)
        .into_iter()
        .find(|(seq, _)| *seq >= range_seqs() && *seq < late.0)
        .expect("a checkpoint between the ranges' start and the late one");
    let view = published_manifest(&operator).borrow().clone();
    let raw = String::from_utf8(range_bytes(&operator, &view, 1).unwrap()).unwrap();
    let altered = raw.replacen(&format!("{:#x}", between.1), &format!("{:#x}", B256::from([0x77; 32])), 1);
    assert_ne!(altered, raw, "the checkpoint's root is in its range");
    bucket.with(|b| b.objects.insert(range_key(&test_log(), 1), compress(altered.as_bytes()).unwrap()));
    let mut failed = following(&copy, &bucket, true);
    failed.catch_up_from_bucket(&[early, late]).await;
    assert!(failed.refused().is_some(), "the replay refused the altered checkpoint");
    assert!(failed.follower().is_none(), "the following ended");
}
