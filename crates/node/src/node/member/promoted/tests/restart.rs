//! What a promoted member's restart holds its copy to: the end and the outgoing signer's identity the promotion sealed
//! with its keys, and the operator key a follower of the member checked before it restarted.

use super::*;

/// A promoted member's restart holds the outgoing signer to the identity the promotion sealed with its keys: a host that
/// gave the copy's `signer` entries a key of its own and signed its seals again under it, every entry keeping its
/// offset, passes the sealed end, which binds no such entry, and a replica expecting the promoted key alone, but not
/// one expecting the identity the keys seal too.
#[tokio::test]
async fn a_restart_holds_the_outgoing_signer_to_the_identity_its_keys_seal() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-identity");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    // As the restart test above: the vault holds the checkpoint before the outgoing signer's last.
    let node = TestSequencer::start_sealing_every_batch(&log, 4);
    for _ in 0..10 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let checkpoints = log_entries(&log).into_iter().filter_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = checkpoints.collect::<Vec<_>>().into_iter().rev().nth(1).expect("two checkpoints");
    let (signer, key) = (AccountId(EnclaveKey::test_key().address()), EnclaveKey::test_key().pq_public_key().clone());
    // The promotion seals the copy's end and the identity it confirmed with the keys it reseals.
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = keys.signing_for_test();
    let (at, link) = expecting(&log, Some(key.clone())).replica().end().expect("the copy's end");
    let identity = crate::tee::keys::SealedIdentity::of(signer, Some(&key));
    keys.end_promotion_at(crate::tee::keys::SealedEnd { seq: at.seq, index: at.index, link }, Some(identity));
    drop(keys.reseal(PROMOTION.generation).unwrap());
    let sealer = MockSealer { launch_digest: LAUNCH };
    let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap().expect("resealed keys");
    let own = AccountId(promoted.address());
    let (expects, outgoing) = restart_expects(&reopened.keys(), own).unwrap();
    assert_eq!(outgoing, Some((signer, Some(key))), "the restart reads the identity the promotion sealed");
    assert_eq!(expects, vec![(own, Some(promoted.pq_public_key().clone())), outgoing.clone().unwrap()]);
    crate::test_support::substitute_pq_key(&log, &EnclaveKey::generate());
    // The sealed end binds the copy's offsets and seal link, which no `signer` or `pq` line enters.
    let end = reopened.keys().promotion_end.expect("the sealed end");
    let journal = promoted.journal_mac_key();
    let walk = Own { key: &journal, signer: own, pq: promoted.pq_public_key(), domain: DOMAIN };
    let ends = vec![(crate::log::Offset { seq: end.seq, index: end.index }, end.link)];
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends, ..anchors };
    assert_eq!(recover_tail(&log, &walk, &anchors).unwrap(), None, "the sealed end keeps the substituted copy");
    let promoted_only = opened(&log, expects[..1].to_vec()).expect("the promoted key alone takes the substituted key");
    let read = (promoted_only.replica().tail(), promoted_only.replica().end());
    authenticate_end(read.0, read.1, &walk, &anchors).expect("its read ends at the sealed end");
    let refused = opened(&log, expects).err().expect("the identity the keys seal refuses the substituted key");
    assert!(format!("{refused:#}").contains("ML-DSA"), "{refused:#}");
}

/// A promoted member's restart refuses a copy the host cut back to the line of a checkpoint an anchor names, short of
/// the end the promotion sealed with its keys: the start's walk, which finds nothing past that line to cut, and the
/// replay's end check, which a cut made after the walk meets instead, both name the sealed end.
#[tokio::test]
async fn a_restart_refuses_a_copy_cut_short_of_its_sealed_end() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-short");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let node = TestSequencer::start_sealing_every_batch(&log, 4);
    for _ in 0..10 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let checkpoints = log_entries(&log).into_iter().filter_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = checkpoints.collect::<Vec<_>>().into_iter().rev().nth(1).expect("two checkpoints");
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = keys.signing_for_test();
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let (at, link) = expecting(&log, Some(key.clone())).replica().end().expect("the copy's end");
    keys.end_promotion_at(crate::tee::keys::SealedEnd { seq: at.seq, index: at.index, link }, None);
    drop(keys.reseal(PROMOTION.generation).unwrap());
    let sealer = MockSealer { launch_digest: LAUNCH };
    let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap().expect("resealed keys");
    let end = reopened.keys().promotion_end.expect("the sealed end");
    assert!(end.seq > vault.seq, "the sealed end is past the vault's checkpoint");
    let journal = promoted.journal_mac_key();
    let walk =
        Own { key: &journal, signer: AccountId(promoted.address()), pq: promoted.pq_public_key(), domain: DOMAIN };
    let ends = vec![(crate::log::Offset { seq: end.seq, index: end.index }, end.link)];
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends, ..anchors };
    crate::test_support::cut_after_checkpoint(&log, vault.seq);
    let refused = recover_tail(&log, &walk, &anchors).unwrap_err();
    let refused = refused.downcast::<crate::log::journal::frontier::TailUnauthenticated>().expect("refused");
    assert!(refused.to_string().contains(&format!("short of seq {}", end.seq)), "{refused}");
    let rebuilt = expecting(&log, Some(key));
    assert_eq!(rebuilt.replica().last_seq(), Some(vault.seq), "the copy ends at the anchored checkpoint");
    let refused = authenticate_end(rebuilt.replica().tail(), rebuilt.replica().end(), &walk, &anchors).unwrap_err();
    assert!(refused.to_string().contains("ended short of"), "{refused}");
}

/// A member restarted while the operator is down holds again the operator key a follower of it checked and sealed with
/// its standby keys, with no attestation to read: its promotion confirms the outgoing signer's key with it, and its
/// replica expects that key from the start. A sealed key whose signer epoch the vault has moved past is dropped.
#[tokio::test]
async fn a_member_restarted_in_the_operators_outage_holds_the_key_it_sealed() {
    use crate::standby::operator_key::{held_for_test, held_key, restore, sealable};
    let dir = scratch_dir("promoted-sealed-operator-key");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let (signer, key) = sealed_copy(&log).await;
    // Before the restart, a follower checked the operator's key under signer epoch 1, and the member sealed it.
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    keys.seal_held_operator_key(sealable(&held_for_test(signer, key.clone())).expect("a checked key")).unwrap();
    drop(keys);
    // The restart: the standby seal opens, and no follower reaches the operator.
    let sealed = StandbyKeys::reopened_for_test(&sealing, LAUNCH, CONFIG).held_operator_key().expect("a sealed key");
    let held = crate::standby::HeldKeys::default();
    assert!(restore(&held, &sealed, 1).unwrap(), "held again under the epoch it was checked under");
    let unexpecting = Follower::open(&log, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    assert_eq!(confirm_outgoing(unexpecting.replica(), &held).unwrap(), Some((signer, Some(key.clone()))));
    let expect = crate::standby::held_expect(&held).into_iter().collect();
    assert_eq!(confirm_outgoing(opened(&log, expect).unwrap().replica(), &held).unwrap(), None, "expected at once");
    // A sealed key whose signer epoch the vault has moved past is dropped.
    let stale = crate::standby::HeldKeys::default();
    assert!(!restore(&stale, &sealed, 2).unwrap(), "an epoch moved past");
    assert_eq!(held_key(&stale, signer), None);
}
