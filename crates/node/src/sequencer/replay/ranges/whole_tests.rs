//! A replay in ranges from daily snapshots that carry the replay state: each range is an ordinary replay that
//! goes on from the snapshot's state, and the pass requires the state a snapshot carries to be the state the
//! log folds to there. Snapshots without it split the log as before.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use engine_core::types::AccountId;

use crate::daily_snapshots::{self, Signing};
use crate::log::{CheckpointDomain, SealChecks};
use crate::sequencer::replay::Replay;
use crate::sequencer::replay::ranges::fixture::{funded_log_with_snapshots, snapshot_log_under, without_carried};
use crate::sequencer::replay::ranges::{Trust, replay_ranges};
use crate::sequencer::replay::{Audited, Expected, Identities, replay_path_expecting, replay_path_with_trust};
use crate::tee::EnclaveKey;
use crate::test_support::scratch_dir;

/// The deployment the test sequencer seals and signs for.
const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

/// A funded log and the daily snapshots published at the checkpoints counted from 1 in `at`.
struct Logged {
    log: PathBuf,
    snapshots: PathBuf,
}

impl Logged {
    fn new(name: &str, at: &[usize]) -> Self {
        let (log, snapshots) = funded_log_with_snapshots(&scratch_dir(name), DOMAIN, at);
        Self { log, snapshots }
    }

    fn files(&self) -> Vec<PathBuf> {
        daily_snapshots::list(&self.snapshots).unwrap().into_iter().map(|(_, file)| file).collect()
    }

    fn ranges(&self) -> anyhow::Result<Audited> {
        self.ranges_expecting(&Identities::new())
    }

    /// `ranges`, holding the log's seals to `identities`' keys.
    fn ranges_expecting(&self, identities: &Identities) -> anyhow::Result<Audited> {
        let signer = AccountId(EnclaveKey::test_key().address());
        let trust = Trust::Pinned { domain: Some(DOMAIN), signer: Some(signer) };
        let checks = (SealChecks::RunEnds, identities);
        replay_ranges(&self.log, &self.snapshots, trust, checks, NonZeroUsize::new(2).unwrap())
    }

    fn whole(&self) -> Audited {
        let signer = AccountId(EnclaveKey::test_key().address());
        replay_path_with_trust(&self.log, Some(DOMAIN), Some(signer), SealChecks::RunEnds).expect("whole").into()
    }
}

/// Rewrites the snapshot at `file` with `alter` applied to its JSON.
fn edit(file: &Path, alter: impl FnOnce(&mut serde_json::Value)) {
    let mut snapshot: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    alter(&mut snapshot);
    std::fs::write(file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
}

/// Requires the replay in ranges to agree with the whole replay on everything an audit reports.
fn agree(whole: &Audited, in_ranges: &Audited) {
    assert_eq!(
        (whole.commands, whole.checkpoints, whole.pending, &whole.activations, &whole.checkpoint_signers),
        (
            in_ranges.commands,
            in_ranges.checkpoints,
            in_ranges.pending,
            &in_ranges.activations,
            &in_ranges.checkpoint_signers
        )
    );
    let state = |audited: &Audited| serde_json::to_vec(&audited.engine).unwrap();
    assert_eq!(state(whole), state(in_ranges));
}

/// A log with snapshots that carry the replay state replays in ranges to what it replays whole.
#[tokio::test]
async fn snapshots_that_carry_the_replay_state_split_the_log_as_one_history() {
    let logged = Logged::new("ranges-carried", &[2, 4]);
    let in_ranges = logged.ranges().expect("the log replays in ranges");
    assert_eq!((in_ranges.ranges, in_ranges.skipped.len()), (3, 0));
    agree(&logged.whole(), &in_ranges);
}

/// A snapshot whose carried state is not the one the log folds to fails the replay naming the snapshot's
/// file, though its engine is the log's and its state passes the checks a replay makes of it.
#[tokio::test]
async fn a_snapshot_whose_carried_state_differs_from_the_logs_fold_is_named() {
    let logged = Logged::new("ranges-carried-differs", &[2, 4]);
    let file = logged.files().remove(1);
    edit(&file, |snapshot| {
        let commands = snapshot["carried"]["commands"].as_u64().unwrap();
        snapshot["carried"]["commands"] = (commands + 1).into();
    });
    let error = format!("{:#}", logged.ranges().err().expect("refused"));
    assert!(error.contains("range 3 of 3 starts from another checkpoint or state"), "{error}");
    assert!(error.contains(&format!("daily snapshot {} does not match the log", file.display())), "{error}");
}

/// Snapshots of the format before the replay state still split the log in ranges, each range applying the
/// log as one range of it.
#[tokio::test]
async fn snapshots_without_the_replay_state_still_replay_in_ranges() {
    let logged = Logged::new("ranges-uncarried", &[2, 4]);
    logged.files().iter().for_each(|file| without_carried(file));
    let in_ranges = logged.ranges().expect("the log replays in ranges");
    assert_eq!(in_ranges.ranges, 3);
    agree(&logged.whole(), &in_ranges);
}

/// A directory with snapshots of both formats splits the log at those that carry the replay state only.
#[tokio::test]
async fn a_directory_of_both_formats_splits_at_the_snapshots_that_carry_the_replay_state() {
    let logged = Logged::new("ranges-mixed", &[2, 4]);
    without_carried(&logged.files()[0]);
    let in_ranges = logged.ranges().expect("the log replays in ranges");
    assert_eq!((in_ranges.ranges, in_ranges.skipped.len()), (2, 0), "the older snapshot splits nothing");
    agree(&logged.whole(), &in_ranges);
}

/// A log whose first part a release from before the seals wrote and whose rest its successor sealed: the snapshots
/// of the first part carry no seals and encode their replay state as that release did, with no field for them, those
/// of the rest carry each signer's last seal and ML-DSA key, and every boundary of a replay in ranges agrees with the
/// log's fold. Under the signer's key, the ranges before its first seal leave their runs to it, as the whole replay
/// does.
#[tokio::test]
async fn snapshots_before_and_after_the_seals_split_the_log_as_one_history() {
    use engine_core::command::Command;
    let run = scratch_dir("ranges-before-and-after-seals");
    let (log, snapshots) = (run.join("log"), run.join("snapshots"));
    let before = crate::test_support::TestSequencer::start_before_journal(&log, 1024);
    for _ in 0..6 {
        before.submit(Command::Tick).await;
    }
    before.stop().await;
    let after = crate::test_support::TestSequencer::start(&log, 1024);
    for _ in 0..6 {
        after.submit(Command::Tick).await;
    }
    after.stop().await;
    let signing = Signing::for_tests();
    let trusting = Replay::with_trust(Some(DOMAIN), Some(AccountId(EnclaveKey::test_key().address())));
    // Every checkpoint but genesis's.
    let mut seen = 0;
    let due = |_: &crate::log::Checkpoint, _| {
        seen += 1;
        seen > 1
    };
    snapshot_log_under(trusting, engine_core::Engine::default(), &log, (&snapshots, &signing), due)
        .expect("the snapshots publish");
    let logged = Logged { log, snapshots };
    let carries = |file: &PathBuf| {
        let snapshot: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let (sealed, keyed) =
            (snapshot["carried"].get("sealed_by").is_some(), snapshot["carried"].get("pq_keys").is_some());
        assert_eq!(sealed, keyed, "a snapshot carries a signer's seal without its key, or a key with no seal");
        sealed
    };
    let carried: Vec<bool> = logged.files().iter().map(carries).collect();
    assert!(carried.first() == Some(&false) && carried.last() == Some(&true), "{carried:?}");
    assert!(carried.windows(2).all(|pair| pair[0] <= pair[1]), "a snapshot before the seals carries them: {carried:?}");
    let in_ranges = logged.ranges().expect("every boundary agrees with the log's fold");
    assert!(in_ranges.ranges > 2 && in_ranges.skipped.is_empty(), "{} ranges", in_ranges.ranges);
    agree(&logged.whole(), &in_ranges);
    let signer = AccountId(EnclaveKey::test_key().address());
    let keyed = Identities::from([(signer, Expected::Key(EnclaveKey::test_key().pq_public_key().clone()))]);
    let whole = replay_path_expecting(&logged.log, Some(DOMAIN), Some(signer), SealChecks::RunEnds, &keyed);
    let in_ranges = logged.ranges_expecting(&keyed).expect("every range's seals verify under the signer's key");
    agree(&whole.expect("the whole log's seals verify under the signer's key").into(), &in_ranges);
}
