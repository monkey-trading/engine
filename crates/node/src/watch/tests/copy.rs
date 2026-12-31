//! The checks against a real follower's copy of a log the test sequencer wrote: a checkpoint entry's root is the
//! replay's, a root a posting names at a seq with no entry is taken as the replica passes it, and what the copy
//! cannot show it says it cannot.

use std::time::{Duration, Instant};

use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::log::{CheckpointDomain, LogEntry, Offset, offset_of};
use crate::standby::Follower;
use crate::tee::EnclaveKey;
use crate::test_support::{SEGMENT_COMMANDS, TestSequencer, log_entries, scratch_dir};
use crate::watch::check::{Checks, Held, Judged, Shown, Verdict};

pub(super) const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

pub(super) fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

/// Runs the test sequencer on `dir` for `count` ticks, then stops it as a shutdown does.
async fn ticks(dir: &std::path::Path, count: usize) {
    let node = TestSequencer::start(dir, 1024);
    for _ in 0..count {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
}

/// The checkpoint entries of the log in `dir`, as `(seq, root)`.
pub(super) fn checkpoints(dir: &std::path::Path) -> Vec<(u64, B256)> {
    log_entries(dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some((checkpoint.seq, checkpoint.root.parse().unwrap())),
            _ => None,
        })
        .collect()
}

/// The JSON lines of the log in `dir` after the command at `after`.
pub(super) fn lines_after(dir: &std::path::Path, after: u64) -> Vec<u8> {
    let mut previous = None;
    let mut bytes = Vec::new();
    for entry in log_entries(dir) {
        let offset = offset_of(previous, &entry).unwrap();
        previous = Some(offset);
        if offset > Offset::start_of(after) {
            bytes.extend(serde_json::to_vec(&entry).unwrap());
            bytes.push(b'\n');
        }
    }
    bytes
}

/// The copy in `dir` opened with the replica asked to keep, and take the root at, each of `keep`.
pub(super) fn open_keeping(dir: &std::path::Path, keep: &[u64]) -> Follower {
    let workers = crate::log::ReplayWorkers::available();
    let records = (None, None, None, None, Vec::new(), None);
    Follower::open_pinned(
        dir,
        SEGMENT_COMMANDS,
        workers,
        DOMAIN,
        signer(),
        [signer()].into(),
        records,
        (None, keep),
        None,
        |_| Ok(()),
    )
    .unwrap()
}

pub(super) fn open(dir: &std::path::Path) -> Follower {
    Follower::open(dir, SEGMENT_COMMANDS, DOMAIN, signer(), [signer()].into(), None, |_| {}).unwrap()
}

#[tokio::test]
async fn a_checkpoint_the_log_holds_matches_its_root_and_a_false_root_at_its_seq_differs() {
    let operator = scratch_dir("watch-copy-checkpoint");
    ticks(&operator, 12).await;
    let (seq, root) = *checkpoints(&operator).first().expect("the test sequencer writes checkpoints");
    let mut follower = open(&operator);
    let mut checks = Checks::new(Duration::from_secs(60));
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Checkpoint(seq, root), &mut follower, now), Verdict::Matches);
    let false_root = B256::from([0x66; 32]);
    assert_eq!(
        checks.judge(Judged::Checkpoint(seq, false_root), &mut follower, now),
        Verdict::Differs { held: Some(root) },
        "a posted root other than the replay's"
    );
}

#[tokio::test]
async fn a_seq_the_replica_has_passed_with_no_checkpoint_there_holds_no_root() {
    let operator = scratch_dir("watch-copy-passed");
    ticks(&operator, 12).await;
    let entries = checkpoints(&operator);
    let held: Vec<u64> = entries.iter().map(|(seq, _)| *seq).collect();
    let mut follower = open(&operator);
    let tip = follower.last_seq().unwrap();
    let between = (0..tip).find(|seq| !held.contains(seq)).expect("a seq with no checkpoint entry");
    assert_eq!(follower.root_at(between), Shown::Gone, "the replica cannot reproduce a root it was not asked for");
}

#[tokio::test]
async fn a_root_asked_for_before_the_replica_passes_its_seq_is_the_replays_and_is_not_kept_forever() {
    let operator = scratch_dir("watch-copy-want-operator");
    ticks(&operator, 14).await;
    let entries = checkpoints(&operator);
    let held: Vec<u64> = entries.iter().map(|(seq, _)| *seq).collect();
    // The copy holds the log through the first checkpoint's command; the rest comes after.
    let copy = scratch_dir("watch-copy-want-copy");
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap).filter(|file| file.path().is_file()) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    crate::log::truncate_to_checkpoint(&copy, entries[0].0, &format!("{:#x}", entries[0].1)).unwrap();
    let mut follower = open(&copy);
    let tip = follower.last_seq().unwrap();
    // A command past the copy's tip that no checkpoint entry covers.
    let ahead = (tip + 1..).find(|seq| !held.contains(seq)).unwrap();
    assert_eq!(follower.root_at(ahead), Shown::Coming, "the copy has not reached it");
    let tail = lines_after(&operator, tip);
    follower.take_tail(Offset::start_of(tip), &tail).unwrap();
    // The replay reached the seq and took the root as it passed.
    let Shown::Is(taken) = follower.root_at(ahead) else { panic!("the replica took no root at {ahead}") };
    let mut checks = Checks::new(Duration::from_secs(60));
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Checkpoint(ahead, taken), &mut follower, now), Verdict::Matches);
    assert_eq!(
        checks.judge(Judged::Checkpoint(ahead, B256::from([0x77; 32])), &mut follower, now),
        Verdict::Differs { held: Some(taken) },
        "a false root posted at a seq the log has no checkpoint for"
    );
    follower.forget_root(ahead);
    assert_eq!(follower.root_at(ahead), Shown::Gone, "a judged root is dropped");
}

#[tokio::test]
async fn the_links_the_replica_retains_match_the_cumulative_prefix_and_a_false_one_differs() {
    let operator = scratch_dir("watch-copy-links");
    ticks(&operator, 8).await;
    let mut follower = open(&operator);
    let tip = follower.last_seq().unwrap();
    let Shown::Is(link) = follower.link_at(tip) else { panic!("the replica retains the tip's link") };
    let mut checks = Checks::new(Duration::from_secs(60));
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Head(tip, link), &mut follower, now), Verdict::Matches);
    assert_eq!(
        checks.judge(Judged::Head(tip, B256::from([0x55; 32])), &mut follower, now),
        Verdict::Differs { held: Some(link) }
    );
    assert_eq!(follower.link_at(tip + 50), Shown::Coming);
}

#[tokio::test]
async fn the_root_the_replica_takes_as_it_passes_a_seq_is_the_one_a_checkpoint_entry_there_holds() {
    let operator = scratch_dir("watch-copy-oracle-operator");
    ticks(&operator, 14).await;
    let entries = checkpoints(&operator);
    let (first, second) = (entries[0], entries[1]);
    let copy = scratch_dir("watch-copy-oracle-copy");
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap).filter(|file| file.path().is_file()) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    crate::log::truncate_to_checkpoint(&copy, first.0, &format!("{:#x}", first.1)).unwrap();
    let mut follower = open(&copy);
    assert!(follower.want_root(second.0), "the copy has not reached the seq");
    let tip = follower.last_seq().unwrap();
    follower.take_tail(Offset::start_of(tip), &lines_after(&operator, tip)).unwrap();
    // The checkpoint entry's root was checked by the replay against its own state, which makes it the oracle.
    assert_eq!(follower.replica().taken_root(second.0), Some(second.1), "the root taken at the seq is the replay's");
}

#[tokio::test]
async fn a_seq_with_no_entry_that_the_start_was_told_of_has_its_root_taken_as_the_replay_passes_it() {
    let operator = scratch_dir("watch-copy-keep");
    ticks(&operator, 12).await;
    let held: Vec<u64> = checkpoints(&operator).iter().map(|(seq, _)| *seq).collect();
    let between = (1..11).find(|seq| !held.contains(seq)).expect("a seq with no entry");
    let mut told = open_keeping(&operator, &[between]);
    let mut checks = Checks::new(Duration::from_secs(60));
    let Shown::Is(taken) = told.root_at(between) else { panic!("the start took no root at {between}") };
    assert_eq!(told.replica().taken_root(between), Some(taken));
    assert_eq!(
        checks.judge(Judged::Checkpoint(between, B256::from([0x42; 32])), &mut told, Instant::now()),
        Verdict::Differs { held: Some(taken) },
        "a false root at the seq is compared with the replay's, not with nothing"
    );
    let mut not_told = open(&operator);
    assert_eq!(not_told.root_at(between), Shown::Gone, "a seq the start was not told of holds none");
}

#[tokio::test]
async fn a_checkpoints_root_and_a_kept_link_outlast_the_replicas_windows() {
    let operator = scratch_dir("watch-copy-windows");
    ticks(&operator, 14).await;
    let (seq, root) = checkpoints(&operator)[0];
    let mut replica = crate::sequencer::replay::LiveReplay::new(DOMAIN, [signer()].into());
    for entry in log_entries(&operator) {
        replica.apply(&entry).unwrap();
    }
    let tip = replica.last_seq().unwrap();
    let kept_link = replica.link_at(tip).expect("the tip's link").link;
    replica.keep_link_present(tip);
    // A replay far past the windows: the retained links and checkpoints are gone.
    replica.forget_retained();
    assert_eq!(replica.root_at(seq), Some(root), "the root of an entry the replay verified is kept for good");
    assert_eq!(replica.link_at(tip).map(|link| link.link), Some(kept_link), "a link kept while in the window stays");
    assert_eq!(replica.link_at(tip - 1), None, "one that was not kept left with the window");
}

#[tokio::test]
async fn the_posted_head_kept_at_the_start_is_compared_however_far_the_replay_goes_past_it() {
    let operator = scratch_dir("watch-copy-start-head");
    ticks(&operator, 14).await;
    let seq = open(&operator).last_seq().unwrap() - 2;
    let link = open(&operator).replica().link_at(seq).expect("the head's link").link;
    let false_link = B256::from([0x66; 32]);
    let mut checks = Checks::new(Duration::from_secs(60));
    let now = Instant::now();
    for (posted, verdict) in [(link, Verdict::Matches), (false_link, Verdict::Differs { held: Some(link) })] {
        let mut follower = open_keeping(&operator, &crate::watch::following::kept_at_start(&[], Some(seq)));
        // A replay far past the head: the retained links are gone.
        follower.replica_mut().forget_retained();
        assert_eq!(checks.judge(Judged::Head(seq, posted), &mut follower, now), verdict);
    }
    // Without the head kept at the start, the link is gone and the head goes unchecked.
    let mut follower = open_keeping(&operator, &crate::watch::following::kept_at_start(&[], None));
    follower.replica_mut().forget_retained();
    assert_eq!(checks.judge(Judged::Head(seq, false_link), &mut follower, now), Verdict::Unretained);
}

#[tokio::test]
async fn the_replica_holds_the_ml_dsa_key_the_copys_seals_verified_under() {
    let operator = scratch_dir("watch-copy-signer-key");
    ticks(&operator, 4).await;
    let follower = open(&operator);
    assert_eq!(follower.replica().signer_pq_key(&signer()), Some(EnclaveKey::test_key().pq_public_key()));
    assert_eq!(follower.replica().signer_pq_key(&AccountId([9; 20])), None, "no key for a signer that sealed nothing");
}
