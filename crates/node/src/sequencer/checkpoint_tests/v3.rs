//! Checkpoint v3 on a gated sequencer: what each checkpoint commits to, the replay's check of every field, and a
//! supersession's checkpoint over the refused one's parent, which the replay and a recovery take.

use std::sync::Arc;

use engine_core::command::Command;
use engine_core::eip712::B256;
use tokio::sync::{broadcast, mpsc, watch};

use crate::log::{Assignment, Checkpoint, CheckpointV3, LogEntry, Manifest};
use crate::sequencer::Sequencer;
use crate::sequencer::fixture_tests::replay_trusted as replay;
use crate::tee::EnclaveKey;
use crate::test_support::{dev_config, log_entries, scratch_dir, sequencer_config, trusted_now};

/// Every gated checkpoint is v3: it commits to the replay's prefix, its command's stamp, no inputs digest, the epoch
/// its command's seal signs, no assignment, and the seal link the replay holds, and replays.
#[test]
fn gated_checkpoints_commit_to_the_log_behind_them_and_replay() {
    let (dir, mut seq, _queued) = gated("checkpoint-v3-fields");
    ticks(&mut seq, 5);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let entries = log_entries(&dir);
    let checkpoints: Vec<&Checkpoint> = v3_checkpoints(&entries);
    assert!(checkpoints.len() >= 2, "a genesis and a later checkpoint");
    for cp in &checkpoints {
        let v3 = cp.v3.as_ref().unwrap();
        assert_eq!((v3.inputs, v3.epoch, v3.assignment), (B256::ZERO, 1, Assignment::default()));
        let LogEntry::Command(command) = entries.iter().rev().find(|entry| command_at(entry, cp.seq)).unwrap() else {
            unreachable!()
        };
        assert_eq!(v3.stamp, u64::try_from(command.sequenced.ts).unwrap(), "the stamp of its command");
        assert_eq!(command.seal.as_ref().unwrap().epoch, Some(1), "its command's seal is v2, in the same epoch");
    }
    let last = entries.iter().rposition(|entry| matches!(entry, LogEntry::Checkpoint(cp) if cp.v3.is_some())).unwrap();
    let replayed = replay(&entries[..=last]).unwrap();
    let LogEntry::Checkpoint(cp) = &entries[last] else { unreachable!() };
    assert_eq!(cp.v3.unwrap().prefix, B256::from(replayed.command_prefix), "the replay's prefix at the checkpoint");
    replay(&entries).unwrap();
}

/// The replay refuses a v3 checkpoint whose commitment differs from its own, field by field, re-signed so only the
/// field differs.
#[test]
fn the_replay_refuses_a_v3_field_that_differs_from_its_own() {
    let (dir, mut seq, _queued) = gated("checkpoint-v3-refused");
    ticks(&mut seq, 5);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let entries = log_entries(&dir);
    let mutations: [Mutation; 7] = [
        ("prefix", |v3| v3.prefix = B256::repeat_byte(1)),
        ("stamp", |v3| v3.stamp += 1),
        ("inputs digest", |v3| v3.inputs = B256::repeat_byte(2)),
        ("seal link", |v3| v3.seal_link = B256::repeat_byte(3)),
        ("epoch", |v3| v3.epoch += 1),
        ("assignment", |v3| v3.assignment.turn = 4),
        ("points root", |v3| v3.points = B256::repeat_byte(5)),
    ];
    let index = entries.iter().rposition(|entry| matches!(entry, LogEntry::Checkpoint(cp) if cp.v3.is_some())).unwrap();
    for (field, mutate) in mutations {
        let mut changed = entries.clone();
        let LogEntry::Checkpoint(cp) = &mut changed[index] else { unreachable!() };
        mutate(cp.v3.as_mut().unwrap());
        resign(cp);
        let error = replay(&changed).err().unwrap_or_else(|| panic!("a changed {field} replayed"));
        assert!(format!("{error:#}").contains(field), "{field}: {error:#}");
    }
    replay(&entries).unwrap();
}

/// A ranged audit with no snapshot that carries replay state checks a v3 checkpoint's prefix from the log's start, as a
/// whole replay does: it refuses one whose prefix differs.
#[test]
fn a_ranged_audit_from_the_logs_start_checks_v3_prefixes() {
    let (dir, mut seq, _queued) = gated("checkpoint-v3-ranged");
    ticks(&mut seq, 5);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    drop(seq);
    let (snapshots, signer) = (scratch_dir("checkpoint-v3-ranged-none"), key_account(&EnclaveKey::test_key()));
    std::fs::create_dir_all(&snapshots).unwrap();
    let last = last_checkpoint(&dir);
    let ranged = |dir: &std::path::Path| {
        let checks = (crate::log::SealChecks::RunEnds, &crate::sequencer::Identities::new());
        crate::replay_ranges_with_trust(dir, &snapshots, last.domain, Some(signer), checks, std::num::NonZeroUsize::MIN)
    };
    ranged(&dir).unwrap();
    crate::test_support::rewrite_checkpoint(&dir, last.seq, |cp| {
        cp.v3.as_mut().unwrap().prefix = B256::repeat_byte(1);
        resign(cp);
    });
    let refused = format!("{:#}", ranged(&dir).err().expect("a changed prefix replayed in ranges"));
    assert!(refused.contains("prefix"), "{refused}");
}

/// A superseded checkpoint returns the gate to its parent: the next checkpoint is signed over that parent, under the
/// signer epoch the worker read with the refusal, its points taking the superseded one's as a point, the log replays,
/// and a recovery from that parent resumes the checkpoints after the superseded one and not it.
#[test]
fn a_superseded_checkpoint_is_followed_by_one_over_its_parent() {
    let (dir, mut seq, _queued) = gated("checkpoint-v3-superseded");
    ticks(&mut seq, 3);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let superseded = last_checkpoint(&dir);
    let anchor = superseded.parent.unwrap();
    assert!(anchor.has_checkpoint, "a checkpoint over an earlier one");
    // The vault installed this key again in a later epoch, as a refusal for a past epoch follows.
    let reinstalled = Some((key_account(&EnclaveKey::test_key()), 2));
    seq.checkpoint_superseded(&superseded, reinstalled).unwrap();
    assert!(seq.snapshot_work.iter().all(|work| work.checkpoint.seq < superseded.seq), "a cache carries none past it");
    ticks(&mut seq, 3);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let entries = log_entries(&dir);
    let after: Vec<&Checkpoint> = v3_checkpoints(&entries).into_iter().filter(|cp| cp.seq > superseded.seq).collect();
    assert_eq!(after.first().unwrap().parent, Some(anchor), "signed over the superseded checkpoint's parent");
    assert!(after.iter().all(|cp| cp.v3.unwrap().epoch == 2), "signed under the epoch the supersession named");
    // A cache captured now carries the chain without the superseded checkpoint, which its context check takes.
    let last = after.last().unwrap();
    seq.recovery_context(seq.snapshot_base.clone().unwrap()).validate(last, last.domain.unwrap()).unwrap();
    replay(&entries).unwrap();
    drop(seq);

    let key = EnclaveKey::test_key();
    let read = Sequencer::read_log_for_recovery(&dir, superseded.domain, Some(key_account(&key)), Some(anchor), |_| {});
    let outstanding = read.unwrap().replayed.recovery_work;
    let resumed = crate::sequencer::recovery::chains::resume(anchor, &outstanding, &[], None).unwrap();
    let resumed: Vec<u64> = resumed.work.iter().map(|work| work.checkpoint.seq).collect();
    assert_eq!(resumed, after.iter().map(|cp| cp.seq).collect::<Vec<_>>(), "the superseded checkpoint is not resumed");
}

// ── Helpers ──

/// A v3 field's name and a change to it.
type Mutation = (&'static str, fn(&mut CheckpointV3));

/// A gated sequencer at the latest protocol on a fresh log in a scratch directory named for `name`, its genesis
/// applied, trusted time set and an empty custody scan completed, with the queue its checkpoints go to; with no custody
/// watcher, its checkpoints wait for no input counters.
fn gated(name: &str) -> (std::path::PathBuf, Sequencer, mpsc::Receiver<crate::checkpoints::Work>) {
    gated_with(name, crate::sequencer::InputHold::default())
}

/// `gated`, its checkpoints held as `inputs` says (`checkpoints::inputs`).
pub(super) fn gated_with(
    name: &str,
    inputs: crate::sequencer::InputHold,
) -> (std::path::PathBuf, Sequencer, mpsc::Receiver<crate::checkpoints::Work>) {
    let dir = scratch_dir(name);
    let (work, queued) = mpsc::channel(256);
    let (withdrawals, _) = mpsc::unbounded_channel();
    let (stream, _) = broadcast::channel(128);
    let cfg = crate::sequencer::SequencerConfig {
        checkpoint_parent: Default::default(),
        checkpoints: Some(work),
        inputs,
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, withdrawals).unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(trusted_now()).unwrap();
    // The genesis's last checkpoint final, the base a cache rests on.
    seq.checkpoint_status(seq.last_seq(), Some(crate::checkpoints::Health::Healthy)).unwrap();
    // The custody prefix a checkpoint captures needs a completed scan (`Work::can_capture`).
    seq.sequence(crate::test_support::empty_custody_frontier()).unwrap();
    (dir, seq, queued)
}

fn ticks(seq: &mut Sequencer, count: usize) {
    for _ in 0..count {
        seq.sequence(Command::Tick).unwrap();
    }
}

pub(super) fn v3_checkpoints(entries: &[LogEntry]) -> Vec<&Checkpoint> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.v3.is_some() => Some(cp),
            _ => None,
        })
        .collect()
}

fn command_at(entry: &LogEntry, seq: u64) -> bool {
    matches!(entry, LogEntry::Command(command) if command.sequenced.seq == seq)
}

fn last_checkpoint(dir: &std::path::Path) -> Checkpoint {
    log_entries(dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) => Some(cp),
            _ => None,
        })
        .unwrap()
}

/// Signs `cp` again, both halves, over its fields as they now stand.
fn resign(cp: &mut Checkpoint) {
    let key = EnclaveKey::test_key();
    let root: [u8; 32] = cp.root.parse::<B256>().unwrap().0;
    let signed = key.sign_checkpoint_v3(cp.domain.unwrap(), cp.seq, &root, cp.parent.unwrap(), &cp.v3.unwrap());
    (cp.signature, cp.pq_signature) = signed.unwrap().fields();
}

fn key_account(key: &EnclaveKey) -> engine_core::types::AccountId {
    engine_core::types::AccountId(key.address())
}

/// A vault whose checkpoint store holds `records`, with `latest` its finalized latest checkpoint's seq.
struct StoredVault {
    latest: u64,
    records: std::collections::BTreeMap<u64, crate::checkpoints::store::StoredCheckpoint>,
}

impl crate::checkpoints::CheckpointChain for StoredVault {
    async fn state(&self, _view: crate::checkpoints::View) -> anyhow::Result<crate::checkpoints::VaultState> {
        let zero = engine_core::Fixed::ZERO;
        Ok(crate::checkpoints::VaultState {
            height: 1,
            signer: key_account(&EnclaveKey::test_key()),
            checkpoint: Some((self.latest, String::new())),
            balance: zero,
            deposits: 0,
            deposited: zero,
            distributions_paid: zero,
        })
    }

    async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
        anyhow::bail!("this vault takes no checkpoints")
    }

    async fn stored_checkpoint(
        &self,
        _at: &crate::checkpoints::Observation,
        seq: u64,
    ) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        Ok(self.records.get(&seq).cloned().unwrap_or_else(crate::checkpoints::store::StoredCheckpoint::absent))
    }
}

/// What the store keeps of `cp` once it takes it.
fn stored_as(cp: &Checkpoint) -> crate::checkpoints::store::StoredCheckpoint {
    let c = crate::checkpoints::store::post_call(cp).unwrap().checkpoint;
    crate::checkpoints::store::StoredCheckpoint {
        root: c.root,
        prefix: c.prefix,
        inputs: c.inputs,
        sealLink: c.sealLink,
        points: c.points,
        release: c.release,
        signer: alloy::primitives::Address::from(key_account(&EnclaveKey::test_key()).0),
        epoch: c.epoch,
        position: c.position,
        stamp: c.stamp,
        turn: c.turn,
        generation: c.generation,
        postedAt: 1,
    }
}

/// The custody audit's check of the store's fields counts a v3 entry whose stored fields match, counts one the store
/// took none at as unposted, skips one past the finalized latest, and refuses a stored field that differs, naming it.
#[tokio::test]
async fn the_custody_audit_matches_the_stores_fields_counts_unposted_entries_and_refuses_a_difference() {
    let (dir, mut seq, _queued) = gated("checkpoint-v3-stored");
    ticks(&mut seq, 5);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let entries = log_entries(&dir);
    let all = v3_checkpoints(&entries);
    assert!(all.len() >= 2, "a genesis and a later checkpoint");
    let (first, last) = (all[0], all[all.len() - 1]);
    let path = dir.as_path();
    let check = |vault: StoredVault| async move { crate::replay_audit::stored::check(path, &vault, &[]).await };
    let held = |upto: &Checkpoint| {
        all.iter()
            .filter(|cp| cp.seq <= upto.seq)
            .map(|cp| (cp.seq, stored_as(cp)))
            .collect::<std::collections::BTreeMap<_, _>>()
    };

    let report = check(StoredVault { latest: last.seq, records: held(last) }).await.unwrap();
    assert_eq!((report.matched, report.unposted), (all.len(), 0));
    // The store took none at the first seq, and the finalized latest is the first's: the rest are past it.
    let mut records = held(last);
    records.remove(&first.seq);
    let report = check(StoredVault { latest: last.seq, records }).await.unwrap();
    assert_eq!((report.matched, report.unposted), (all.len() - 1, 1));
    let report = check(StoredVault { latest: first.seq, records: held(first) }).await.unwrap();
    assert_eq!((report.matched, report.unposted), (1, 0), "an entry past the finalized latest is not read");
    // One stored field differing from the log's entry is named.
    let mut records = held(last);
    records.get_mut(&last.seq).unwrap().stamp += 1;
    let error = check(StoredVault { latest: last.seq, records }).await.unwrap_err();
    assert!(format!("{error:#}").contains("stamp"), "{error:#}");
}

/// A checkpoint whose points cannot be computed is withheld under Critical `checkpoint_points_unavailable` and the
/// sequencer goes on stamping; the episode ends with the next checkpoint it signs.
#[test]
fn a_checkpoint_whose_points_cannot_be_computed_is_withheld_while_sequencing_goes_on() {
    let (_guard, mut alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let (dir, mut seq, _queued) = gated("checkpoint-v3-points-withheld");
    ticks(&mut seq, 3);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let signed = v3_checkpoints(&log_entries(&dir)).len();
    // The process's first signed checkpoint ends any episode an earlier process left open, which here is none.
    assert!(
        std::iter::from_fn(|| resolved.try_recv().ok()).any(|a| a["alert_resolved"] == "checkpoint_points_unavailable")
    );
    let parent = seq.gate.as_ref().unwrap().parent;
    // A parent past the tip, which no point, kept or recent prefix stands for.
    seq.gate.as_mut().unwrap().parent = crate::log::CheckpointParent { seq: seq.last_seq().unwrap() + 100, ..parent };
    ticks(&mut seq, 2);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    assert_eq!(v3_checkpoints(&log_entries(&dir)).len(), signed, "nothing is signed");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert["alert"].clone()).collect();
    assert!(paged.iter().any(|alert| alert == "checkpoint_points_unavailable"), "{paged:?}");
    assert!(seq.gate.as_ref().unwrap().withheld.contains(&crate::sequencer::checkpoints::Withheld::Points));
    ticks(&mut seq, 2);
    let ended = |resolved: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>| {
        std::iter::from_fn(|| resolved.try_recv().ok())
            .any(|alert| alert["alert_resolved"] == "checkpoint_points_unavailable")
    };
    assert!(!ended(&mut resolved), "not while the points are unavailable");
    seq.gate.as_mut().unwrap().parent = parent;
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    assert_eq!(v3_checkpoints(&log_entries(&dir)).len(), signed + 1, "the next checkpoint signs");
    assert!(ended(&mut resolved), "the next signed checkpoint ends it");
    assert!(seq.gate.as_ref().unwrap().withheld.is_empty());
}
