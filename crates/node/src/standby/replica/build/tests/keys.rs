//! A replica built from a daily snapshot holds the followed signer's seals after it to the key it expects, though the
//! snapshot carries that signer's last seal before it: a suffix whose `signer` entries and seals the host made under a
//! key of its own is refused.

use super::*;

#[tokio::test]
async fn a_snapshot_built_replica_refuses_a_suffix_under_a_substituted_key() {
    let (dir, snapshots) = (scratch_dir("build-snapshot-substituted"), scratch_dir("build-snapshot-substituted-daily"));
    crate::sequencer::fixture_tests::write_funded_log_sealing(&dir, 4, 100);
    let seq = publish_middle(&dir, &snapshots, &recorded());
    crate::test_support::substitute_pq_key(&dir, &EnclaveKey::generate());
    let signed = usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.expect("a usable snapshot");
    let checked = EnclaveKey::test_key().pq_public_key().clone();
    let records = (None, None, None, None, vec![(signer(), Some(checked))], None);
    let built = Follower::open_pinned(
        &dir,
        SEGMENT_COMMANDS,
        ReplayWorkers::available(),
        DOMAIN,
        signer(),
        [signer()].into(),
        records,
        (None, &[]),
        Some(signed),
        |_| Ok(()),
    );
    let refused = built.err().unwrap_or_else(|| panic!("the suffix after seq {seq} stood under a substituted key"));
    assert!(format!("{refused:#}").contains("ML-DSA"), "{refused:#}");
}
