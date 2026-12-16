//! A replica built from a daily snapshot whose copy holds no seal after it confirms at the snapshot's checkpoint: the
//! seal the snapshot carries names that checkpoint's command, with no command between them.

use super::*;

#[tokio::test]
async fn a_snapshot_with_no_seal_after_it_confirms_at_its_checkpoint() {
    let (dir, snapshots) = (scratch_dir("build-snapshot-confirms"), scratch_dir("build-snapshot-confirms-daily"));
    crate::sequencer::fixture_tests::write_funded_log_sealing(&dir, 4, 1);
    // The copy's last checkpoint, after which it holds no command.
    let seq = publish_at(&dir, &snapshots, &recorded(), |held| held - 1);
    let signed = usable(&snapshots, &dir, recorded().key.pair(), u64::MAX).await.expect("a usable snapshot");
    let mut follower = open(&dir, Some(signed));
    assert_eq!(follower.replica().last_seq(), Some(seq), "the copy holds a command past its last checkpoint");
    let copy = crate::liveness::link::Copy::default();
    follower.link_with(copy.clone());
    let durable = copy.status(1).unwrap().durable.expect("the snapshot's checkpoint confirms");
    assert_eq!(durable, crate::log_heads::Head { seq, link: follower.replica().head_link() });
}
