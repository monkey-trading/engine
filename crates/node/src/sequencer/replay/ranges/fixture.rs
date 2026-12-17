//! Daily snapshots for a log no node published them for, written at the checkpoints its replay passes:
//! for the tests and the bench of a replay in ranges.

use std::path::{Path, PathBuf};

use engine_core::Engine;
use engine_core::types::{AccountId, Millis};

use crate::daily_snapshots::{Job, Signing, publish_now};
use crate::log::{self, Checkpoint, CheckpointDomain, LogEntry, SegmentedLog};
use crate::sequencer::replay::Replay;
use crate::snapshot::sealing::Encoding;
use crate::tee::EnclaveKey;

/// Replays the log directory at `path` whole from `base`'s state, and at each checkpoint at which `due`,
/// given the checkpoint and its sequenced time, says one is due, publishes the engine there into `out` as a
/// daily snapshot, signed with `signing`; how many it published.
/// Error cases:
/// - the log does not replay, or a snapshot cannot be encoded or published
pub(crate) fn snapshot_log(
    base: Engine,
    path: &Path,
    (out, signing): (&Path, &Signing),
    due: impl FnMut(&Checkpoint, Millis) -> bool,
) -> anyhow::Result<usize> {
    snapshot_log_under(Replay::default(), base, path, (out, signing), due)
}

/// `snapshot_log` with the replay `trusting` set up with its trust, as a log with withdrawal entries needs.
/// Error cases:
/// - as `snapshot_log`
pub(in crate::sequencer) fn snapshot_log_under(
    trusting: Replay,
    base: Engine,
    path: &Path,
    (out, signing): (&Path, &Signing),
    mut due: impl FnMut(&Checkpoint, Millis) -> bool,
) -> anyhow::Result<usize> {
    let mut replay = Replay { engine: base, ..trusting };
    replay.check_run_ends();
    replay.check_roots_ahead();
    let (mut at, mut published) = (None, 0);
    let read = SegmentedLog::open_ahead(path, |entry| {
        let offset = log::offset_of(at, &entry)?;
        at = Some(offset);
        replay.apply(&entry)?;
        if let LogEntry::Checkpoint(checkpoint) = entry {
            let ts = replay.engine.now();
            if due(&checkpoint, ts) {
                let engine = Encoding::Encoded(serde_json::to_string(&replay.engine)?);
                let carried = Encoding::Encoded(serde_json::to_string(&replay.carried()?)?);
                let history = crate::daily_snapshots::Pending::none();
                publish_now(out, Job { offset, checkpoint, ts, engine, carried, history, signing: signing.clone() })?;
                published += 1;
            }
        }
        Ok(())
    });
    replay.settled(read)?;
    Ok(published)
}

/// A funded log the test sequencer writes into `run`'s `log`, the test key signing and sealing it in `domain`, and the
/// daily snapshots of it published into `run`'s `snapshots` at its checkpoints counted from 1 in `at`
/// (`snapshot_funded_log`): the log's directory and the snapshots'.
pub(crate) fn funded_log_with_snapshots(run: &Path, domain: CheckpointDomain, at: &[usize]) -> (PathBuf, PathBuf) {
    let (log, snapshots) = (run.join("log"), run.join("snapshots"));
    crate::sequencer::fixture_tests::write_funded_log(&log, 4);
    snapshot_funded_log(&log, &snapshots, domain, at);
    (log, snapshots)
}

/// Publishes into `snapshots` the daily snapshots of the log in `log`, which the test key signs and seals in `domain`,
/// at its checkpoints counted from 1 in `at`, each carrying the replay state there.
pub(crate) fn snapshot_funded_log(log: &Path, snapshots: &Path, domain: CheckpointDomain, at: &[usize]) {
    let trusting = Replay::with_trust(Some(domain), Some(AccountId(EnclaveKey::test_key().address())));
    let mut seen = 0;
    let published = snapshot_log_under(trusting, Engine::default(), log, (snapshots, &Signing::for_tests()), |_, _| {
        seen += 1;
        at.contains(&seen)
    })
    .expect("the snapshots publish");
    assert_eq!(published, at.len());
}

/// Rewrites the daily snapshot at `file` in the format before the one that carries the replay state, which
/// splits a replay in ranges as one range of the log each.
pub(crate) fn without_carried(file: &Path) {
    let mut snapshot: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let object = snapshot.as_object_mut().unwrap();
    object.insert("schema".into(), 2.into());
    for field in ["carried", "history", "pq_public_key", "pq_signature"] {
        object.remove(field);
    }
    std::fs::write(file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
}
