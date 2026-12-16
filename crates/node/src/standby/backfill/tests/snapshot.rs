//! A standby's cold start and takeover over a copy that lacks every segment before a daily snapshot's: each
//! replays the copy from the snapshot, and refuses what a replay of the whole copy refuses after it. A standby that
//! expects the operator's ML-DSA key by `pq_key_id` takes it from the snapshot's replay state.

use std::sync::Arc;

use super::refresh::{resign_checkpoints, short_of_last};
use super::*;
use crate::checkpoints::Takeover;
use crate::daily_snapshots::{Listed, Signing};
use crate::handover::{Finalized, copy_start};
use crate::log::{Checkpoint, Offset};
use crate::sequencer::replay::{publish_daily_snapshot, publish_mid_segment_snapshot, remove_segments_before};
use crate::sequencer::{Expected, Identities};
use crate::standby::chain::Chain;
use crate::test_support::{copy_dir, sealed_ticks};

/// A cold start checks a copy whose segments before a daily snapshot's are gone from the snapshot, fetches none of
/// them, pages nothing and marks the copy checked.
#[tokio::test]
async fn a_cold_start_checks_a_copy_from_a_snapshot_without_its_segments_before_it() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let (operator, snapshots, listed) = logged("backfill-snapshot").await;
    let dir = archive_of(&operator, "backfill-snapshot-copy");
    let first = Manifest::load(&dir).unwrap().segments[0].file.clone();
    assert!(remove_segments_before(&dir, listed.seq) > 0, "the copy holds segments before the snapshot's");
    let served = serve(&operator).await;

    start_from(&followed(&served, &served), &dir, &snapshots, (finalized(&operator), Default::default()))
        .await
        .unwrap();
    assert!(!needed(&dir), "the copy is not marked checked");
    assert!(named(&mut alerts, "alert").is_none(), "the copy was refused");
    assert!(!dir.join(&first).exists(), "the cold start fetched a segment before the snapshot's");
}

/// A standby that expects the operator's ML-DSA key by `pq_key_id` cold-starts on a copy from a daily snapshot whose
/// checkpoint a seal follows in its own segment, whose `signer` entry the replay from the snapshot does not read: the
/// key comes from the snapshot's replay state, so it checks the copy from the snapshot, pages nothing and fetches
/// nothing before it.
#[tokio::test]
async fn a_pq_key_id_standby_cold_starts_from_a_snapshot_in_the_middle_of_a_segment() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let (operator, snapshots, listed) = sealed_logged("backfill-snapshot-key-id").await;
    let dir = archive_of(&operator, "backfill-snapshot-key-id-copy");
    let first = Manifest::load(&dir).unwrap().segments[0].file.clone();
    assert!(remove_segments_before(&dir, listed.seq) > 0, "the copy holds segments before the snapshot's");
    let served = serve(&operator).await;

    start_from(&followed(&served, &served), &dir, &snapshots, (finalized(&operator), key_id())).await.unwrap();
    assert!(named(&mut alerts, "alert").is_none(), "the copy was refused");
    assert!(!needed(&dir), "the copy is not marked checked");
    assert!(!dir.join(&first).exists(), "the cold start fetched a segment before the snapshot's");
}

/// A cold start refuses a copy whose entries after the snapshot a replay of the whole copy refuses, paging
/// Critical `standby_backfill_refused`, sets it aside and backfills the operator's copy, which it checks from the
/// snapshot.
#[tokio::test]
async fn a_cold_start_refuses_a_copy_the_whole_replay_refuses_after_its_snapshot() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let (operator, snapshots, listed) = logged("backfill-snapshot-refused").await;
    let poisoned = archive_of(&operator, "backfill-snapshot-refused-poisoned");
    let last = Manifest::load(&poisoned).unwrap().segments.last().cloned().unwrap();
    assert!(last.first_seq > listed.seq, "the altered segment is after the snapshot's");
    poison_segment(&poisoned, &last.file);
    let whole = replay_as_takeover(&poisoned, (DOMAIN, Default::default()), (signers(), &Default::default()), None);
    let said = whole.expect_err("the whole copy replayed").root_cause().to_string();
    let dir = scratch_dir("backfill-snapshot-refused-copy");
    copy_dir(&poisoned, &dir);
    remove_segments_before(&dir, listed.seq);

    let origin = followed(&serve(&operator).await, &serve(&poisoned).await);
    start_from(&origin, &dir, &snapshots, (finalized(&operator), Default::default())).await.unwrap();
    let paged = named(&mut alerts, "alert").expect("the refusal paged nothing");
    assert!(paged["message"].contains(&said) && paged["message"].contains(&last.file), "{paged:?}");
    assert!(aside_of(&dir, "refused").is_dir(), "the refused copy was not set aside");
    assert!(!needed(&dir), "the operator's copy is not marked checked");
    assert_eq!(log_entries(&dir), log_entries(&archive_of(&operator, "backfill-snapshot-refused-honest")));
}

/// A takeover over a copy whose segments before a daily snapshot's are gone refreshes the next segment from the
/// archive, replays the copy from the snapshot, finds its anchor and cuts the copy there.
#[tokio::test]
async fn a_takeover_finalizes_a_copy_from_a_snapshot_without_its_segments_before_it() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (operator, snapshots, listed) = logged("backfill-snapshot-takeover").await;
    let (dir, _, last, bytes) = short_of_last(&operator, "backfill-snapshot-takeover-copy");
    let first = Manifest::load(&dir).unwrap().segments[0].file.clone();
    assert!(last.first_seq > listed.seq, "the refreshed segment is after the snapshot's");
    assert!(remove_segments_before(&dir, listed.seq) > 0, "the copy holds segments before the snapshot's");
    std::fs::write(dir.join(CHECKED), "").unwrap();
    let anchor = last_checkpoint_in(&bytes);
    let takeover = Takeover { seq: anchor.seq, root: anchor.root.clone(), signer: signer() };
    let origins = [serve(&operator).await];

    let copy = (dir.as_path(), Some(snapshots.as_path()));
    crate::standby::finalize(
        &archive_client(false).unwrap(),
        trusted(),
        &origins,
        copy,
        (&takeover, [(takeover.seq, Some(EnclaveKey::test_key().pair()))].into()),
        chain(&dir, &listed),
    )
    .await
    .unwrap_or_else(|e| panic!("the takeover did not finalize: {e:#}"));
    let mut ended = None;
    SegmentedLog::open_from(&dir, Offset::start_of(anchor.seq), |entry| {
        // The journal MAC that ended the anchor's batch stays with it.
        if !crate::test_support::is_journal(&entry) {
            ended = Some(entry);
        }
        Ok(())
    })
    .unwrap();
    assert!(matches!(ended, Some(LogEntry::Checkpoint(held)) if held == anchor), "the copy does not end at the anchor");
    assert!(!needed(&dir), "the copy is not marked checked");
    assert!(!dir.join(&first).exists(), "the takeover fetched a segment before the snapshot's");
    assert!(alerts.try_recv().is_err(), "the takeover paged");
}

/// A standby that expects the operator's ML-DSA key by `pq_key_id` takes over from a daily snapshot whose checkpoint
/// a seal follows in its own segment: the key comes from the snapshot's replay state, so the replay from the snapshot
/// verifies the seals after it, and the takeover cuts the copy at its anchor, paging nothing.
#[tokio::test]
async fn a_pq_key_id_standby_takes_over_from_a_snapshot_in_the_middle_of_a_segment() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (operator, snapshots, listed) = sealed_logged("backfill-snapshot-key-id-takeover").await;
    let (dir, _, last, bytes) = short_of_last(&operator, "backfill-snapshot-key-id-takeover-copy");
    assert!(last.first_seq > listed.seq, "the refreshed segment is after the snapshot's");
    assert!(remove_segments_before(&dir, listed.seq) > 0, "the copy holds segments before the snapshot's");
    std::fs::write(dir.join(CHECKED), "").unwrap();
    let anchor = last_checkpoint_in(&bytes);
    let takeover = Takeover { seq: anchor.seq, root: anchor.root.clone(), signer: signer() };
    let origins = [serve(&operator).await];

    let copy = (dir.as_path(), Some(snapshots.as_path()));
    crate::standby::finalize(
        &archive_client(false).unwrap(),
        (DOMAIN, (signers(), key_id()), Default::default()),
        &origins,
        copy,
        (&takeover, [(takeover.seq, Some(EnclaveKey::test_key().pair()))].into()),
        chain(&dir, &listed),
    )
    .await
    .unwrap_or_else(|e| panic!("the takeover did not finalize: {e:#}"));
    let mut ended = None;
    SegmentedLog::open_from(&dir, Offset::start_of(anchor.seq), |entry| {
        if !crate::test_support::is_journal(&entry) {
            ended = Some(entry);
        }
        Ok(())
    })
    .unwrap();
    assert!(matches!(ended, Some(LogEntry::Checkpoint(held)) if held == anchor), "the copy does not end at the anchor");
    assert!(alerts.try_recv().is_err(), "the takeover paged");
}

/// A takeover whose archive refresh takes a segment whose checkpoints another key signed refuses it from the
/// snapshot, as the whole copy's replay does, drops it, and replays the copy the stream gave from the same
/// snapshot, opened again: here that copy lacks the anchor, so the takeover then fails on that.
#[tokio::test]
async fn a_takeover_refuses_from_a_snapshot_a_refreshed_segment_the_whole_replay_refuses() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (operator, snapshots, listed) = logged("backfill-snapshot-resigned").await;
    let mirror = archive_of(&operator, "backfill-snapshot-resigned-mirror");
    let (dir, before, last, bytes) = short_of_last(&operator, "backfill-snapshot-resigned-copy");
    resign_checkpoints(&mirror, &last.file, &EnclaveKey::generate());
    replay_as_takeover(&mirror, (DOMAIN, Default::default()), (signers(), &Default::default()), None)
        .expect_err("the whole copy replayed");
    remove_segments_before(&dir, listed.seq);
    std::fs::write(dir.join(CHECKED), "").unwrap();
    let anchor = last_checkpoint_in(&bytes);
    let takeover = Takeover { seq: anchor.seq, root: anchor.root.clone(), signer: signer() };
    let origins = [serve(&mirror).await];

    let copy = (dir.as_path(), Some(snapshots.as_path()));
    let refused = crate::standby::finalize(
        &archive_client(false).unwrap(),
        trusted(),
        &origins,
        copy,
        (&takeover, [(takeover.seq, Some(EnclaveKey::test_key().pair()))].into()),
        chain(&dir, &listed),
    )
    .await
    .expect_err("the takeover took a segment no replay admits");
    assert!(format!("{refused:#}").contains("holds no checkpoint at the vault's latest"), "{refused:#}");
    assert_eq!(std::fs::read_to_string(dir.join(MANIFEST)).unwrap(), before, "the copy's listings");
    assert!(!dir.join(&last.file).exists(), "the refreshed segment is still there");
    assert!(!needed(&dir), "the copy the stream gave is not marked checked");
    assert!(alerts.try_recv().is_err(), "the snapshot was refused");
}

/// A copy start takes a daily snapshot by the key that signed the checkpoint the vault accepted at its seq, though
/// the finalized checkpoint is another key's, as after a signer change since the snapshot; with no checkpoint the
/// vault accepted at its seq, the snapshot must be by the finalized checkpoint's signer, and one by another key is
/// passed over.
#[tokio::test]
async fn a_copy_takes_a_snapshot_by_the_signer_the_vault_accepted_at_its_seq() {
    let (operator, snapshots, listed) = logged("backfill-snapshot-rotated").await;
    let dir = archive_of(&operator, "backfill-snapshot-rotated-copy");
    remove_segments_before(&dir, listed.seq);
    let rotated = Finalized { signer: Some(EnclaveKey::generate().pair()), ..finalized(&operator) };
    let (signers, snapshots) = (signers(), Some(snapshots.as_path()));
    let refused = copy_start(snapshots, &dir, (DOMAIN, &signers), Some(&rotated)).await;
    assert!(refused.is_none(), "a snapshot by a key other than the finalized checkpoint's");
    let accepted = Finalized { accepted: [(listed.seq, Some(EnclaveKey::test_key().pair()))].into(), ..rotated };
    let taken = copy_start(snapshots, &dir, (DOMAIN, &signers), Some(&accepted)).await;
    let taken = taken.map(|signed| signed.snapshot.offset.seq);
    assert_eq!(taken, Some(listed.seq), "the snapshot by the key the vault accepted at its seq");
}

/// A copy start whose pair the vault's reads left unknown takes no snapshot, paged: with the finalized checkpoint's pair
/// unread and none accepted at the snapshot's seq, with the PQ key id of the epoch the vault took the snapshot's
/// checkpoint under unread, and at a takeover whose own seq the vault's reads left out.
#[tokio::test]
async fn a_copy_takes_no_snapshot_whose_pair_the_vault_reads_leave_unknown() {
    let (operator, snapshots, listed) = logged("backfill-snapshot-unread").await;
    let dir = archive_of(&operator, "backfill-snapshot-unread-copy");
    remove_segments_before(&dir, listed.seq);
    let (signers, snapshots) = (signers(), Some(snapshots.as_path()));
    let unread = Finalized { signer: None, ..finalized(&operator) };
    let epoch_unread = Finalized { accepted: [(listed.seq, None)].into(), ..finalized(&operator) };
    let last = finalized(&operator);
    let takeover = Takeover { seq: last.seq, root: last.root.clone(), signer: signer() };
    let over = Finalized::over(&takeover, [(listed.seq - 1, Some(EnclaveKey::test_key().pair()))].into());
    assert_eq!(over.signer, None, "a takeover whose own seq the reads left out has no pair");
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    for (case, finalized, said) in [
        ("the finalized pair unread", unread, "the finalized checkpoint's PQ key id is unread"),
        ("its epoch's id unread", epoch_unread, "the epoch the vault took its checkpoint under is unread"),
        ("a takeover's pair unread", over, "the finalized checkpoint's PQ key id is unread"),
    ] {
        assert!(copy_start(snapshots, &dir, (DOMAIN, &signers), Some(&finalized)).await.is_none(), "{case}");
        let alert = alerts.try_recv().unwrap_or_else(|_| panic!("{case}: nothing paged"));
        assert_eq!(alert["alert"].as_str(), "snapshot_start_refused", "{case}");
        assert!(alert["message"].contains(said), "{case}: {alert:?}");
    }
}

// ── Helpers ──

/// The log of a few ticks in a directory named for `name`, and a directory of snapshots holding one daily snapshot
/// of it at a checkpoint midway through it.
async fn logged(name: &str) -> (PathBuf, PathBuf, Listed) {
    let (operator, snapshots) = (scratch_dir(&format!("{name}-operator")), scratch_dir(&format!("{name}-daily")));
    ticks(&operator, 9).await;
    let signing = Signing { key: Arc::new(EnclaveKey::test_key()), domain: DOMAIN };
    let listed = publish_daily_snapshot(&operator, &snapshots, signing, |held| held.len() / 2);
    (operator, snapshots, listed)
}

/// The log of sealed ticks in a directory named for `name`, and a directory of snapshots holding one daily snapshot
/// of it at a checkpoint a seal follows in its own segment (`publish_mid_segment_snapshot`).
async fn sealed_logged(name: &str) -> (PathBuf, PathBuf, Listed) {
    let (operator, snapshots) = (scratch_dir(&format!("{name}-operator")), scratch_dir(&format!("{name}-daily")));
    sealed_ticks(&operator, 12).await;
    let signing = Signing { key: Arc::new(EnclaveKey::test_key()), domain: DOMAIN };
    let listed = publish_mid_segment_snapshot(&operator, &snapshots, signing);
    (operator, snapshots, listed)
}

/// What `serve` runs at a cold start, under the signers and the daily snapshot in `snapshots` that `copy_start`
/// gives the copy in `dir` once it is fetched, at or before `finalized`, expecting `identities` of the operator.
async fn start_from(
    followed: &Followed,
    dir: &Path,
    snapshots: &Path,
    (finalized, identities): (Finalized, Identities),
) -> anyhow::Result<()> {
    let trust = async || {
        let start = copy_start(Some(snapshots), dir, (DOMAIN, &signers()), Some(&finalized)).await;
        Ok(Trust { signers: signers(), start, identities: identities.clone() })
    };
    prepare(&archive_client(false).unwrap(), followed, dir, (DOMAIN, Default::default()), trust).await
}

/// The last checkpoint of the log in `operator`, as the vault finalized it.
fn finalized(operator: &Path) -> Finalized {
    let last = log_entries(operator).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let last = last.expect("the log holds a checkpoint");
    let address = last.signer.parse().expect("the checkpoint's signer");
    let signer = Some(crate::tee::SignerPair { address, ..EnclaveKey::test_key().pair() });
    Finalized { seq: last.seq, root: last.root, signer, accepted: Default::default() }
}

/// The last checkpoint the segment `bytes` holds.
fn last_checkpoint_in(bytes: &[u8]) -> Checkpoint {
    let mut checkpoints = bytes.split(|byte| *byte == b'\n').filter_map(|line| match serde_json::from_slice(line) {
        Ok(LogEntry::Checkpoint(checkpoint)) => Some(checkpoint),
        _ => None,
    });
    checkpoints.next_back().expect("the segment holds a checkpoint")
}

/// The chain of the copy in `dir` as it stands after `listed`'s checkpoint, read from the command at its seq on:
/// the links before that checkpoint, which it restarts, are not needed.
fn chain(dir: &Path, listed: &Listed) -> Chain {
    let mut copied = Chain::new(DOMAIN, signer());
    SegmentedLog::open_from(dir, Offset::start_of(listed.seq), |entry| copied.record(entry)).unwrap();
    copied
}

/// The takeover's trust: the test sequencer's enclave, and the threads that check seals ahead.
fn trusted() -> (CheckpointDomain, super::super::Trusted, ReplayWorkers) {
    (DOMAIN, (signers(), Default::default()), Default::default())
}

/// The test sequencer's enclave, which seals its commands and signs its checkpoints and snapshots.
fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

/// What a standby with `[standby].pq_key_id` expects of the test sequencer's enclave (`backfill::identities`).
fn key_id() -> Identities {
    [(signer(), Expected::KeyId(EnclaveKey::test_key().pq_public_key().key_id()))].into()
}
