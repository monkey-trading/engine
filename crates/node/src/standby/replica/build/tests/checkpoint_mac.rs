//! The journal MAC a writer puts right before a snapshot's checkpoint, which a start from the snapshot requires.

use super::*;
use crate::log::SignerKey;
use crate::test_support::replace_before_checkpoint;

/// A snapshot whose replay state says a MAC is the entry right before its checkpoint, as its writer puts one there, is
/// usable while the copy holds that MAC, and passed over, paged as Warning `snapshot_start_refused`, once the host put
/// another entry in its place: a read from the checkpoint would not know the lines the next MAC binds (#1661).
#[tokio::test]
async fn a_snapshot_is_refused_once_the_copy_lost_the_mac_before_its_checkpoint() {
    let (dir, snapshots) = (scratch_dir("build-snapshot-mac"), scratch_dir("build-snapshot-mac-daily"));
    write_log(&dir).await;
    let seq = publish_middle(&dir, &snapshots, &recorded());
    let signed = usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.expect("a usable snapshot");
    assert!(signed.snapshot.carried.is_some_and(|carried| carried.mac_before), "its writer put a MAC there");

    let key = SignerKey::of(AccountId([0x77; 20]), EnclaveKey::generate().pq_public_key());
    let replaced = replace_before_checkpoint(&dir, seq, &LogEntry::Signer(key));
    assert!(matches!(replaced, LogEntry::Mac(_)), "the entry before the checkpoint was a MAC: {replaced:?}");
    let (_guard, mut alerts) = capture_alerts();
    assert!(usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.is_none(), "the snapshot is passed over");
    let alert = alerts.try_recv().expect("the refusal is paged");
    assert_eq!(alert["alert"].as_str(), "snapshot_start_refused");
    assert!(alert["message"].contains("no journal MAC right before the checkpoint"), "{alert:?}");
}

/// A copy whose MAC before the snapshot's checkpoint the host replaces after the start chose the snapshot is refused by
/// the replica's build that goes on from the snapshot, which then replays the whole copy, paged as Warning
/// `snapshot_start_refused` (#1661).
#[tokio::test]
async fn a_replicas_build_refuses_a_copy_that_lost_the_mac_after_its_snapshot_was_chosen() {
    let (dir, chosen) = chosen_then_mac_replaced("build-snapshot-mac-raced").await;
    let (_guard, mut alerts) = capture_alerts();
    assert_eq!(open(&dir, Some(chosen)).replays(), 1, "the build went on from the snapshot");
    let alert = alerts.try_recv().expect("the refused build is paged");
    assert_eq!(alert["alert"].as_str(), "snapshot_start_refused");
    assert!(alert["message"].contains("no journal MAC right before"), "{alert:?}");
}

/// A copy whose MAC before the snapshot's checkpoint the host replaces after the start chose the snapshot is refused by
/// a replay of the copy that goes on from the snapshot (#1661).
#[tokio::test]
async fn a_replay_from_a_snapshot_refuses_a_copy_that_lost_the_mac_after_the_snapshot_was_chosen() {
    let (dir, chosen) = chosen_then_mac_replaced("replay-snapshot-mac-raced").await;
    let (workers, identities) = (ReplayWorkers::available(), crate::sequencer::Identities::new());
    let read =
        crate::sequencer::replay_copy_from(Some(chosen), &dir, DOMAIN, [signer()].into(), (workers, &identities));
    let refused = read.err().expect("the replay went on from the snapshot");
    assert!(format!("{refused:#}").contains("no journal MAC right before"), "{refused:#}");
}

// ── Helpers ──

/// A copy named `name` and the snapshot a start chose of it, the copy's MAC right before the snapshot's checkpoint then
/// replaced by another entry, as a host that changes the copy after the choice does.
async fn chosen_then_mac_replaced(name: &str) -> (std::path::PathBuf, Signed) {
    let (dir, snapshots) = (scratch_dir(name), scratch_dir(&format!("{name}-daily")));
    write_log(&dir).await;
    let seq = publish_middle(&dir, &snapshots, &recorded());
    let chosen = usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.expect("a usable snapshot");
    let key = SignerKey::of(AccountId([0x77; 20]), EnclaveKey::generate().pq_public_key());
    replace_before_checkpoint(&dir, seq, &LogEntry::Signer(key));
    (dir, chosen)
}
