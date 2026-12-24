//! A promoted start's read of the vault's record of the outgoing signer epoch's pair, which confirms the copy's last
//! signer's key when no follower of the member checked one.

use super::*;

/// With no identity of the copy's last signer held, as after a handover whose seal of the key never landed, the vault's
/// record of the outgoing signer epoch's pair confirms the key the copy's seals verified under, for the replica to be
/// built again expecting it; a record naming another signer, no key or another key confirms nothing, and nor does the
/// right record over a copy stripped of its seals (#2011).
#[tokio::test]
async fn the_vaults_record_confirms_the_outgoing_signers_key_when_none_is_held() {
    let dir = scratch_dir("promoted-recorded-key");
    let (signer, key) = sealed_copy(&dir).await;
    let (none, id) = (crate::standby::HeldKeys::default(), B256::from(key.key_id()));
    let copy = || Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let recorded = (signer, id);
    assert_eq!(confirm_outgoing(copy().replica(), &none, Some(&recorded)).unwrap(), Some((signer, key.clone())));
    assert_eq!(confirm_outgoing(expecting(&dir, key.clone()).replica(), &none, None).unwrap(), None, "expected");
    let other = B256::from(EnclaveKey::generate().pq_public_key().key_id());
    for (recorded, why) in [
        (Some((AccountId([0xee; 20]), id)), format!("not {signer}")),
        (Some((signer, B256::ZERO)), "records no ML-DSA key".to_owned()),
        (Some((signer, other)), format!("records ML-DSA key id {other}")),
        (None, "was not read".to_owned()),
    ] {
        let refused = confirm_outgoing(copy().replica(), &none, recorded.as_ref()).unwrap_err();
        assert!(refused.to_string().contains("no follower of this member checked"), "{refused:#}");
        assert!(format!("{refused:#}").contains(&why), "{why}: {refused:#}");
    }
    crate::test_support::strip_journal(&dir);
    let refused = confirm_outgoing(copy().replica(), &none, Some(&recorded)).unwrap_err();
    assert!(format!("{refused:#}").contains("holds no seal"), "{refused:#}");
}

/// A promotion reads the vault's record only while it holds no identity of the copy's last signer: from the signer
/// epoch before the promotion's back to the latest whose signer is the copy's last, past an epoch whose promoted key
/// never wrote, and with none among the epochs it looks in, the one right before the promotion's.
#[tokio::test]
async fn a_promotion_reads_the_latest_epoch_of_the_copys_last_signer_only_when_it_holds_no_key() {
    use crate::node::member::promoted::outgoing::recorded_with;
    let dir = scratch_dir("promoted-recorded-epochs");
    let (signer, key) = sealed_copy(&dir).await;
    let copy = Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let (id, other) = (B256::from(key.key_id()), AccountId([0xee; 20]));
    // Epoch 9 is the promotion's; 8 is a refused promotion's key that never wrote; 7 is the copy's last signer's.
    let pairs = |epoch: u64| if epoch == 7 { (signer, id) } else { (other, B256::repeat_byte(epoch as u8)) };
    let asked = std::cell::RefCell::new(Vec::new());
    let mut read = async |epoch: u64| {
        asked.borrow_mut().push(epoch);
        anyhow::Ok(pairs(epoch))
    };
    let none = crate::standby::HeldKeys::default();
    assert_eq!(recorded_with(copy.replica(), &none, 9, &mut read).await.unwrap(), Some((signer, id)));
    assert_eq!(*asked.borrow(), [8, 7], "from the epoch before the promotion's back to the signer's");
    // With no epoch of the signer among those it looks in, the one right before the promotion's, which names another.
    asked.borrow_mut().clear();
    let unnamed = async |epoch: u64| anyhow::Ok((other, B256::repeat_byte(epoch as u8)));
    assert_eq!(recorded_with(copy.replica(), &none, 3, unnamed).await.unwrap(), Some((other, B256::repeat_byte(2))));
    // Holding the key, or a replica expecting it, reads nothing.
    let held = crate::standby::operator_key::held_for_test(signer, key.clone());
    assert_eq!(recorded_with(copy.replica(), &held, 9, &mut read).await.unwrap(), None);
    assert_eq!(recorded_with(expecting(&dir, key.clone()).replica(), &none, 9, &mut read).await.unwrap(), None);
    assert!(asked.borrow().is_empty(), "read {:?}", asked.borrow());
    assert!(recorded_with(copy.replica(), &none, 0, &mut read).await.is_err(), "a promotion in epoch 0");
}
