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
    let signed = usable(&snapshots, &dir, &[signer()].into(), u64::MAX).await.expect("a usable snapshot");
    assert!(signed.snapshot.carried.is_some_and(|carried| carried.mac_before), "its writer put a MAC there");

    let key = SignerKey::of(AccountId([0x77; 20]), EnclaveKey::generate().pq_public_key());
    let replaced = replace_before_checkpoint(&dir, seq, &LogEntry::Signer(key));
    assert!(matches!(replaced, LogEntry::Mac(_)), "the entry before the checkpoint was a MAC: {replaced:?}");
    let (_guard, mut alerts) = capture_alerts();
    assert!(usable(&snapshots, &dir, &[signer()].into(), u64::MAX).await.is_none(), "the snapshot is passed over");
    let alert = alerts.try_recv().expect("the refusal is paged");
    assert_eq!(alert["alert"].as_str(), "snapshot_start_refused");
    assert!(alert["message"].contains("no journal MAC right before the checkpoint"), "{alert:?}");
}
