//! The ML-DSA key a replica holds the followed signer's seals to.

use super::*;
use crate::log::ReplayWorkers;

/// A copy whose `signer` entries and `pq` seals a host made under a key of its own: the replica takes that key only as
/// the copy's own, so the key the follower checked does not stand on it, and a rebuild expecting the checked key from
/// the start refuses the seals the substituted key made.
#[tokio::test]
async fn a_substituted_ml_dsa_key_is_refused_once_the_checked_key_is_expected() {
    let dir = scratch_dir("replica-substituted-key");
    crate::standby::tests::ticks(&dir, 6).await;
    crate::test_support::substitute_pq_key(&dir, &EnclaveKey::generate());
    let checked = EnclaveKey::test_key().pq_public_key().clone();
    let mut follower =
        Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer(), [signer()].into(), None, |_| {}).unwrap();
    assert!(follower.replica().seals(&signer()), "the copy holds the signer's seals");
    assert!(!follower.replica.expect(signer(), Some(checked.clone())), "the checked key stood on substituted seals");
    let records = (None, None, None, None, vec![(signer(), Some(checked))], None);
    let refused = Follower::open_pinned(
        &dir,
        SEGMENT_COMMANDS,
        ReplayWorkers::available(),
        DOMAIN,
        signer(),
        [signer()].into(),
        records,
        (None, &[]),
        None,
        |_| Ok(()),
    );
    let refused = refused.err().expect("the rebuild refused the substituted seals");
    assert!(format!("{refused:#}").contains("ML-DSA"), "{refused:#}");
}
