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
    let end = sealed_end(&expecting(&log, Some(key.clone())));
    let identity = crate::tee::keys::SealedIdentity::of(signer, Some(&key));
    keys.end_promotion_at(end, Some(identity));
    drop(keys.reseal(PROMOTION.generation).unwrap());
    let sealer = MockSealer { launch_digest: LAUNCH };
    let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap().expect("resealed keys");
    let own = AccountId(promoted.address());
    let (expects, outgoing) = restart_expects(&reopened.keys(), own).unwrap();
    assert_eq!(outgoing, Some((signer, Some(key))), "the restart reads the identity the promotion sealed");
    assert_eq!(expects, vec![(own, Some(promoted.pq_public_key().clone())), outgoing.clone().unwrap()]);
    crate::test_support::substitute_pq_key(&log, &EnclaveKey::generate());
    // The sealed end binds the copy's offsets, its seal link, which no `signer` or `pq` line enters, and the lines
    // since the copy's last MAC, which the host left as they were.
    let end = reopened.keys().promotion_end.expect("the sealed end");
    let journal = promoted.journal_mac_key();
    let walk = Own { key: &journal, signer: own, pq: promoted.pq_public_key(), domain: DOMAIN };
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends: ends_of(&end), ..anchors };
    assert_eq!(recover_tail(&log, &walk, &anchors).unwrap(), None, "the sealed end keeps the substituted copy");
    let promoted_only = opened(&log, expects[..1].to_vec()).expect("the promoted key alone takes the substituted key");
    authenticate_end(&read_end(&promoted_only), &walk, &anchors).expect("its read ends at the sealed end");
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
    keys.end_promotion_at(sealed_end(&expecting(&log, Some(key.clone()))), None);
    drop(keys.reseal(PROMOTION.generation).unwrap());
    let sealer = MockSealer { launch_digest: LAUNCH };
    let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap().expect("resealed keys");
    let end = reopened.keys().promotion_end.expect("the sealed end");
    assert!(end.seq > vault.seq, "the sealed end is past the vault's checkpoint");
    let journal = promoted.journal_mac_key();
    let walk =
        Own { key: &journal, signer: AccountId(promoted.address()), pq: promoted.pq_public_key(), domain: DOMAIN };
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends: ends_of(&end), ..anchors };
    crate::test_support::cut_after_checkpoint(&log, vault.seq);
    let refused = recover_tail(&log, &walk, &anchors).unwrap_err();
    let refused = refused.downcast::<crate::log::journal::frontier::TailUnauthenticated>().expect("refused");
    assert!(refused.to_string().contains(&format!("short of seq {}", end.seq)), "{refused}");
    let rebuilt = expecting(&log, Some(key));
    assert_eq!(rebuilt.replica().last_seq(), Some(vault.seq), "the copy ends at the anchored checkpoint");
    let refused = authenticate_end(&read_end(&rebuilt), &walk, &anchors).unwrap_err();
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
    assert!(restore(&held, &sealed, 1, false).unwrap(), "held again under the epoch it was checked under");
    let unexpecting = Follower::open(&log, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    assert_eq!(confirm_outgoing(unexpecting.replica(), &held).unwrap(), Some((signer, Some(key.clone()))));
    let expect = crate::standby::held_expect(&held).into_iter().collect();
    assert_eq!(confirm_outgoing(opened(&log, expect).unwrap().replica(), &held).unwrap(), None, "expected at once");
    // A sealed key whose signer epoch the vault has moved past is dropped.
    let stale = crate::standby::HeldKeys::default();
    assert!(!restore(&stale, &sealed, 2, false).unwrap(), "an epoch moved past");
    assert_eq!(held_key(&stale, signer), None);
    // Unless that epoch is the one this member's own pending promotion opened, its standby key the vault's signer.
    let promoting = crate::standby::HeldKeys::default();
    assert!(restore(&promoting, &sealed, 2, true).unwrap(), "the member's own promotion's epoch");
    assert_eq!(held_key(&promoting, signer), Some(key));
    assert!(!restore(&crate::standby::HeldKeys::default(), &sealed, 3, true).unwrap(), "an epoch past that one");
}

/// A promoted member's restart, once the promoted key has written, holds the outgoing signer's runs to that signer's
/// seals: a host that put a copy of its genuine `signer` entry in place of each of its `pq` seals, every entry keeping
/// its offset and every link its value, passes the frontier, which the promoted key's MAC ends, the sealed end and the
/// replay, but not the outgoing signer's cover.
#[tokio::test]
async fn a_restart_after_the_promoted_keys_first_write_holds_the_outgoing_signers_runs_to_its_seals() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-written");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let (signer, key) = sealed_copy(&log).await;
    let vault = log_entries(&log).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = vault.expect("the outgoing signer's last checkpoint");
    // The promotion seals the copy's end and the identity it confirmed with the keys it reseals, and starts.
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = std::sync::Arc::new(keys.signing_for_test());
    let own = AccountId(promoted.address());
    let follower = expecting(&log, Some(key.clone()));
    let identity = crate::tee::keys::SealedIdentity::of(signer, Some(&key));
    keys.end_promotion_at(sealed_end(&follower), Some(identity));
    drop(keys.reseal(PROMOTION.generation).unwrap());
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: vault.seq, root: vault.root.parse().unwrap() };
    let replayed = follower.into_promoted_log(Some(parent), own, None).unwrap();
    // Its first write: a command, made durable.
    let node = TestSequencer::promoted(&log, replayed, promoted.clone(), parent);
    node.submit(Command::Tick).await;
    node.stop().await;
    crate::test_support::swap_seals_for_signer_entries(&log, signer);
    // The restart's checks, under the keys it resealed.
    let sealer = MockSealer { launch_digest: LAUNCH };
    let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap().expect("resealed keys");
    let end = reopened.keys().promotion_end.expect("the sealed end");
    let journal = promoted.journal_mac_key();
    let walk = Own { key: &journal, signer: own, pq: promoted.pq_public_key(), domain: DOMAIN };
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends: ends_of(&end), ..anchors };
    assert_eq!(recover_tail(&log, &walk, &anchors).unwrap(), None, "the frontier keeps the copy");
    let (expects, outgoing) = restart_expects(&reopened.keys(), own).unwrap();
    let journal = journal_of(&promoted, &end);
    let mut restarted = restarted(&log, own, expects, Some(journal)).expect("the copy replays under both identities");
    authenticate_end(&read_end(&restarted), &walk, &anchors).expect("its read ends on the promoted key's MAC");
    let refused = covered(&mut restarted, outgoing.as_ref(), false).unwrap_err();
    assert!(format!("{refused:#}").contains(&signer.to_string()), "{refused:#}");
}

/// A promoted member's restart holds the MACs of its own writes in the copy to its journal as its replica reads them: a
/// `signer` line the host put among them after the start's walk, which the copy's last MAC does not bind, is refused at
/// the read's end, though a replica holding no journal reads to that MAC.
#[tokio::test]
async fn a_restart_refuses_a_line_planted_among_its_own_writes_after_the_walk() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-planted");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let (signer, key) = sealed_copy(&log).await;
    let vault = log_entries(&log).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = vault.expect("the outgoing signer's last checkpoint");
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = std::sync::Arc::new(keys.signing_for_test());
    let own = AccountId(promoted.address());
    let follower = expecting(&log, Some(key.clone()));
    let end = sealed_end(&follower);
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: vault.seq, root: vault.root.parse().unwrap() };
    let replayed = follower.into_promoted_log(Some(parent), own, None).unwrap();
    // Batches of the promoted key's own, each ending with its MAC.
    let node = TestSequencer::promoted(&log, replayed, promoted.clone(), parent);
    for _ in 0..4 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let journal = promoted.journal_mac_key();
    let walk = Own { key: &journal, signer: own, pq: promoted.pq_public_key(), domain: DOMAIN };
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends: ends_of(&end), ..anchors };
    assert_eq!(recover_tail(&log, &walk, &anchors).unwrap(), None, "the frontier keeps the copy");
    // After the walk, before one of its commands that a later batch follows.
    let commands: Vec<u64> = log_entries(&log)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if command.seal.as_ref().is_some_and(|seal| seal.signer == own) => {
                Some(command.sequenced.seq)
            }
            _ => None,
        })
        .collect();
    let planted = crate::log::SignerKey::of(AccountId([0x5e; 20]), EnclaveKey::generate().pq_public_key());
    let before_last = &commands[..commands.len() - 1];
    assert!(
        before_last.iter().any(|seq| crate::test_support::plant_signer_entry_before(&log, &planted, *seq)),
        "a command of the promoted key's that starts no segment, a later one after it"
    );
    let expects = vec![(own, Some(promoted.pq_public_key().clone())), (signer, Some(key))];
    let unheld = restarted(&log, own, expects.clone(), None).expect("the copy replays");
    authenticate_end(&read_end(&unheld), &walk, &anchors).expect("a read holding no journal ends on a MAC of its own");
    let held = restarted(&log, own, expects, Some(journal_of(&promoted, &end))).expect("the copy replays");
    let refused = authenticate_end(&read_end(&held), &walk, &anchors).unwrap_err();
    assert!(refused.to_string().contains("does not verify"), "{refused}");
}

/// A promoted member's restart binds the lines of the copy between its last MAC and the end the promotion sealed by the
/// promoted key's first MAC, which binds every line since the MAC before it: a line the host put there after the
/// start's walk is refused by the replay that reads it, though a replica holding no journal reads it to the end.
#[tokio::test]
async fn a_restart_refuses_a_line_planted_before_its_sealed_end_after_the_walk() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-before-end");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let (signer, key) = sealed_copy(&log).await;
    // The copy ends past its last MAC, as one whose operator failed before ending its last batch does.
    let newest = crate::log::list_segments(&log).unwrap().pop().expect("a segment").1;
    let bytes = std::fs::read(&newest).unwrap();
    let mut lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    assert!(matches!(serde_json::from_slice(lines.pop().unwrap()), Ok(LogEntry::Mac(_))), "the copy ended on a MAC");
    std::fs::write(&newest, lines.concat()).unwrap();
    let last = log_entries(&log).pop().expect("the copy's last entry");
    let vault = log_entries(&log).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = vault.expect("the outgoing signer's last checkpoint");
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = std::sync::Arc::new(keys.signing_for_test());
    let own = AccountId(promoted.address());
    let follower = expecting(&log, Some(key.clone()));
    let end = sealed_end(&follower);
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: vault.seq, root: vault.root.parse().unwrap() };
    let replayed = follower.into_promoted_log(Some(parent), own, None).unwrap();
    // Batches of the promoted key's own, each ending with its MAC: the last binds none of the copy's lines.
    let node = TestSequencer::promoted(&log, replayed, promoted.clone(), parent);
    for _ in 0..4 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let journal = promoted.journal_mac_key();
    let walk = Own { key: &journal, signer: own, pq: promoted.pq_public_key(), domain: DOMAIN };
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends: ends_of(&end), ..anchors };
    assert_eq!(recover_tail(&log, &walk, &anchors).unwrap(), None, "the frontier keeps the copy");
    // After the walk, right before the copy's last entry, past its last MAC.
    let planted = crate::log::SignerKey::of(AccountId([0x5b; 20]), EnclaveKey::generate().pq_public_key());
    assert!(crate::test_support::plant_signer_entry_before_entry(&log, &planted, &last), "the copy's last entry");
    let expects = vec![(own, Some(promoted.pq_public_key().clone())), (signer, Some(key))];
    let unheld = restarted(&log, own, expects.clone(), None).expect("the copy replays");
    authenticate_end(&read_end(&unheld), &walk, &anchors).expect("a read holding no journal ends on a MAC of its own");
    let held = restarted(&log, own, expects, Some(journal_of(&promoted, &end))).expect("the copy replays");
    let refused = authenticate_end(&read_end(&held), &walk, &anchors).unwrap_err();
    assert!(refused.to_string().contains("does not verify"), "{refused}");
}

/// A promoted member's restart holds a checkpoint its own key signed to its runs whatever signer the line names: a host
/// that put the outgoing signer's name on it, its signature made again under that signer's key, leaves the MAC after
/// it, which binds the renamed line, failing in a run of the member's writes, at the walk before the replay reads the
/// log and in the replica's read of a log the host renamed it in after the walk.
#[tokio::test]
async fn a_restart_refuses_its_own_checkpoint_put_under_the_outgoing_signers_name() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-renamed-checkpoint");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let (signer, key) = sealed_copy(&log).await;
    let vault = log_entries(&log).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = vault.expect("the outgoing signer's last checkpoint");
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = std::sync::Arc::new(keys.signing_for_test());
    let own = AccountId(promoted.address());
    let follower = expecting(&log, Some(key.clone()));
    let end = sealed_end(&follower);
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: vault.seq, root: vault.root.parse().unwrap() };
    let replayed = follower.into_promoted_log(Some(parent), own, None).unwrap();
    // Batches of the promoted key's own, its checkpoints among them, each ending with its MAC.
    let node = TestSequencer::promoted(&log, replayed, promoted.clone(), parent);
    for _ in 0..7 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let entries = log_entries(&log);
    crate::test_support::assert_checkpoints_follow_their_signers_commands(&entries);
    let renamed = (0..entries.len()).rev().find_map(|at| match &entries[at] {
        LogEntry::Checkpoint(checkpoint)
            if checkpoint.signer.parse::<AccountId>().ok() == Some(own)
                && entries[at..].iter().any(|entry| matches!(entry, LogEntry::Command(_))) =>
        {
            Some(checkpoint.seq)
        }
        _ => None,
    });
    let renamed = renamed.expect("a checkpoint of the promoted key's that a command of its follows");
    let journal = promoted.journal_mac_key();
    let walk = Own { key: &journal, signer: own, pq: promoted.pq_public_key(), domain: DOMAIN };
    let anchors = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let anchors = Anchors { named: Some(end.seq), ends: ends_of(&end), ..anchors };
    // Renamed before the start: the walk cuts it.
    let before_walk = dir.join("renamed-before-walk");
    crate::test_support::copy_dir(&log, &before_walk);
    let forged = crate::test_support::resign_checkpoint(&before_walk, renamed, &EnclaveKey::test_key(), None);
    assert!(recover_tail(&before_walk, &walk, &anchors).unwrap().is_some(), "the walk cuts back past the renamed line");
    assert!(!log_entries(&before_walk).contains(&LogEntry::Checkpoint(forged)), "the renamed checkpoint is gone");
    // Renamed after the walk: the replica's read refuses it.
    assert_eq!(recover_tail(&log, &walk, &anchors).unwrap(), None, "the frontier keeps the honest copy");
    crate::test_support::resign_checkpoint(&log, renamed, &EnclaveKey::test_key(), None);
    let expects = vec![(own, Some(promoted.pq_public_key().clone())), (signer, Some(key))];
    let unheld = restarted(&log, own, expects.clone(), None).expect("the copy replays");
    authenticate_end(&read_end(&unheld), &walk, &anchors).expect("a read holding no journal ends on a MAC of its own");
    let held = restarted(&log, own, expects, Some(journal_of(&promoted, &end))).expect("the copy replays");
    let refused = authenticate_end(&read_end(&held), &walk, &anchors).unwrap_err();
    assert!(refused.to_string().contains("does not verify"), "{refused}");
}

/// A promotion past an outgoing operator from a release before the seals, whose copy runs past its last checkpoint,
/// goes on from the copy's tip, and the promoted key seals only its own commands: its stop before any command, which
/// seals the log's end, seals none of the outgoing signer's, and the log its restart and first command leave replays
/// whole and is followed.
#[tokio::test]
async fn a_promotion_past_a_copy_from_before_the_seals_seals_only_its_own_commands() {
    let dir = scratch_dir("promoted-pre-seals-tip");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    let node = TestSequencer::start_before_journal(&log, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    // The outgoing operator failed before its next checkpoint: its last commands follow the vault's checkpoint.
    crate::test_support::drop_last_checkpoint(&log);
    let vault = log_entries(&log).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    });
    let vault = vault.expect("the vault's checkpoint");
    let signer = AccountId(EnclaveKey::test_key().address());
    let follower = expecting(&log, None);
    let tip = follower.replica().last_seq().expect("the copy's tip");
    assert!(tip > vault.seq, "the copy runs past the vault's checkpoint");
    assert_eq!(confirm_outgoing(follower.replica(), &crate::standby::HeldKeys::default()).unwrap(), None);
    assert!(provisional(follower.replica()).is_none(), "the copy's tip is final");
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = std::sync::Arc::new(keys.signing_for_test());
    let own = AccountId(promoted.address());
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: vault.seq, root: vault.root.parse().unwrap() };
    let sealed_by_own = |log: &std::path::Path| -> Vec<u64> {
        let seals = log_entries(log).into_iter().filter_map(|entry| match entry {
            LogEntry::Pq(seal) if seal.signer == own => Some(seal.seq),
            _ => None,
        });
        seals.collect()
    };
    let node = TestSequencer::promoted(
        &log,
        follower.into_promoted_log(Some(parent), own, None).unwrap(),
        promoted.clone(),
        parent,
    );
    node.stop().await;
    assert_eq!(sealed_by_own(&log), Vec::<u64>::new(), "the promoted key sealed the outgoing signer's command");
    // Its restart, and its first command.
    let expects = vec![(own, Some(promoted.pq_public_key().clone())), (signer, None)];
    let restart = restarted(&log, own, expects, None).expect("the restart replays the copy");
    assert_eq!(restart.replica().last_seq(), Some(tip), "the restart keeps the tip");
    let replayed = restart.into_promoted_log(Some(parent), own, None).unwrap();
    let node = TestSequencer::promoted(&log, replayed, promoted.clone(), parent);
    node.submit(Command::Tick).await;
    node.stop().await;
    let sealed = sealed_by_own(&log);
    assert!(!sealed.is_empty() && sealed.iter().all(|seq| *seq > tip), "the promoted key's seals: {sealed:?}");
    // The log replays whole, and a follower of the promoted key follows it to its end.
    let entries = log_entries(&log);
    let replayed = crate::sequencer::replay(&entries).expect("the log replays whole");
    let follower = Follower::open(&log, SEGMENT_COMMANDS, DOMAIN, own, [signer, own].into(), None, |_| {});
    let follower = follower.expect("a follower takes the log");
    assert_eq!(follower.replica().last_seq(), replayed.engine.last_seq());
    assert!(follower.replica().last_seq() > Some(tip), "the promoted key's command");
}

/// The replica a promoted member's restart builds of the copy in `dir`, which the test key's signer and then
/// `promoted` sealed, expecting the identities in `expects` and holding its own writes to `journal`.
/// Error cases:
/// - the copy does not replay under them
fn restarted(
    dir: &std::path::Path,
    promoted: AccountId,
    expects: Vec<crate::standby::Expect>,
    journal: Option<crate::log::journal::frontier::OwnJournal>,
) -> anyhow::Result<Follower> {
    let signer = AccountId(EnclaveKey::test_key().address());
    let records = (None, None, None, None, expects, journal);
    let (workers, signers) = (crate::log::ReplayWorkers::available(), [signer, promoted].into());
    let pins = (None, &[][..]);
    Follower::open_pinned(dir, SEGMENT_COMMANDS, workers, DOMAIN, signer, signers, records, pins, None, |_| Ok(()))
}

/// The journal a restart of the member `promoted` made holds its writes from the sealed `end` on to.
fn journal_of(promoted: &EnclaveKey, end: &crate::tee::keys::SealedEnd) -> crate::log::journal::frontier::OwnJournal {
    let (key, signer) = (promoted.journal_mac_key(), AccountId(promoted.address()));
    let ends = vec![(end.offset(), end.link)];
    crate::log::journal::frontier::OwnJournal { key, domain: DOMAIN, signer, ends, anchored: Vec::new() }
}

/// A promoted member's restart stops on a complete line in its copy that is no entry, which reading the copy again
/// refuses again, and tries again on a segment it cannot read: the frontier's scan and the replica's open tell the two
/// apart alike (`log::classify`, `log::unreadable`).
#[tokio::test]
async fn a_restart_stops_on_a_malformed_entry_and_retries_an_unreadable_segment() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    use crate::log::journal::frontier::{Anchors, Own, recover_tail};
    use crate::node::member::standby::unauthenticated_tail;
    let dir = scratch_dir("promoted-restart-malformed");
    let (signer, key) = sealed_copy(&dir).await;
    let writer = EnclaveKey::test_key();
    let journal = writer.journal_mac_key();
    let walk = Own { key: &journal, signer, pq: writer.pq_public_key(), domain: DOMAIN };
    let newest = crate::log::list_segments(&dir).unwrap().pop().expect("a segment").1;
    let mut file = std::fs::OpenOptions::new().append(true).open(&newest).unwrap();
    file.write_all(b"{\"entry\":\"command\"}\n").unwrap();
    drop(file);
    let refused = recover_tail(&dir, &walk, &Anchors::default()).unwrap_err();
    assert!(unauthenticated_tail(&refused), "the frontier stops the member: {refused:#}");
    let refused = opened(&dir, vec![(signer, Some(key.clone()))]).err().expect("the replica refuses the line");
    assert!(!crate::log::unreadable(&refused), "the open refuses it for good: {refused:#}");
    // A segment the host does not let it read is tried again.
    std::fs::set_permissions(&newest, std::fs::Permissions::from_mode(0o000)).unwrap();
    let failed = recover_tail(&dir, &walk, &Anchors::default()).unwrap_err();
    assert!(!unauthenticated_tail(&failed), "the frontier retries: {failed:#}");
    let failed = opened(&dir, vec![(signer, Some(key))]).err().expect("the replica cannot read the segment");
    assert!(crate::log::unreadable(&failed), "the open retries: {failed:#}");
    std::fs::set_permissions(&newest, std::fs::Permissions::from_mode(0o644)).unwrap();
}
