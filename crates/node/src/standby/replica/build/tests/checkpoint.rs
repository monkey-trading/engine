//! Daily snapshots whose embedded checkpoint is not the one the copy holds at their offset, which a replica does not
//! start from.

use super::*;

/// A snapshot whose embedded checkpoint names the copy's root but another recorded signer, which signed the
/// snapshot and which its carried state names, is not taken: the start, under the pair that signed the copy's
/// checkpoint, refuses it for its checkpoint's signer, and the replica's build, given it as that other signer opens
/// it, finds another checkpoint at its offset in the copy, each paged as Warning `snapshot_start_refused`, the build
/// before the whole replay.
#[tokio::test]
async fn a_snapshot_of_another_signers_checkpoint_falls_back_to_a_whole_replay() {
    let (dir, snapshots) = (scratch_dir("build-snapshot-signer"), scratch_dir("build-snapshot-signer-daily"));
    write_log(&dir).await;
    let other = Signing { key: Arc::new(EnclaveKey::generate()), domain: DOMAIN };
    let resigned = |checkpoint: &mut Checkpoint, _: &mut serde_json::Value, carried: &mut Carried| {
        let root: B256 = checkpoint.root.parse().unwrap();
        checkpoint.signature = other.key.sign_checkpoint(DOMAIN.chain_id, &DOMAIN.vault.0, checkpoint.seq, &root.0);
        checkpoint.signer = other.key.address_hex();
        carried.checkpoint_signers.insert(AccountId(other.key.address()));
    };
    publish_altered(&dir, &snapshots, &other, |held| held / 2, resigned);
    let listing = read_manifest(&snapshots).unwrap().pop().unwrap();
    let signers: BTreeSet<AccountId> = [signer(), AccountId(other.key.address())].into();
    let (_guard, mut alerts) = capture_alerts();
    assert!(usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.is_none(), "the start passes it over");
    let alert = alerts.try_recv().expect("the start's refusal is paged");
    assert!(alert["message"].contains("'s checkpoint is signed by"), "{alert:?}");
    let signed = crate::daily_snapshots::open_signed(&snapshots.join(&listing.file), DOMAIN, other.key.pair())
        .expect("signed by its checkpoint's recorded signer");
    let follower = open_under(&dir, Some(signed), signers);
    assert_eq!(follower.replays(), 1, "the replica replayed the whole copy");
    let alert = alerts.try_recv().expect("the refusal is paged");
    assert_eq!(alert["alert"].as_str(), "snapshot_start_refused");
    assert!(alert["message"].contains("the copy holds another entry at"), "{alert:?}");
}

/// A snapshot whose embedded checkpoint names the copy's signer, seq and root but differs from the checkpoint the copy
/// holds at its offset in another field passes its signature, which covers no field of its checkpoint but the offset
/// and root, and is refused by the start for its checkpoint, paged as Warning `snapshot_start_refused`.
#[tokio::test]
async fn a_snapshot_whose_checkpoint_differs_from_the_copys_is_not_taken() {
    let (dir, snapshots) = (scratch_dir("build-snapshot-checkpoint"), scratch_dir("build-snapshot-checkpoint-daily"));
    write_log(&dir).await;
    let differs = |checkpoint: &mut Checkpoint, _: &mut serde_json::Value, _: &mut Carried| {
        checkpoint.deferred_withdrawals = !checkpoint.deferred_withdrawals;
    };
    let seq = publish_altered(&dir, &snapshots, &recorded(), |held| held / 2, differs);
    let listing = read_manifest(&snapshots).unwrap().pop().unwrap();
    let signed = crate::daily_snapshots::open_signed(&snapshots.join(&listing.file), DOMAIN, recorded().key.pair())
        .expect("its signature holds");
    assert_eq!(signed.snapshot.checkpoint.signer, recorded().key.address_hex(), "the copy's checkpoint's signer");
    let (_guard, mut alerts) = capture_alerts();
    assert!(usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.is_none(), "the start passes it over");
    let alert = alerts.try_recv().expect("the start's refusal is paged");
    assert_eq!((alert["alert"].as_str(), alert["seq"].as_str()), ("snapshot_start_refused", seq.to_string().as_str()));
    assert!(alert["message"].contains("is not the one the copy holds"), "{alert:?}");
}
