//! Tests that a promotion past a strike that left the vault no checkpoint goes on from the copy's genesis end, the `pq`
//! seal over its genesis credit, and that a copy with no such genesis end is rejected with each branch's own reason.

use std::sync::Arc;

use super::*;
use crate::config::NodeConfig;
use crate::log::CheckpointParent;
use crate::node::member::promoted::genesis::genesis_end;
use crate::sequencer::fixture_tests::held_genesis_log;

/// The promotion a strike makes when it leaves the vault no checkpoint. It fixes no head and no checkpoint.
const STRUCK: Promotion = Promotion {
    head_seq: 0,
    head_link: B256::ZERO,
    checkpoint_seq: 0,
    checkpoint_root: B256::ZERO,
    struck: true,
    ..PROMOTION
};

/// The copy's signer, the test key's address.
fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

/// The dev config over the copy in `dir`, whose genesis and operator the test sequencer writes the copy under.
fn config(dir: &std::path::Path) -> NodeConfig {
    let mut cfg = crate::test_support::dev_config();
    cfg.node.log_dir = dir.to_owned();
    cfg
}

/// `genesis_end` of the copy in `dir` under the dev config, with its error's whole chain on refusal.
fn end(dir: &std::path::Path) -> Result<u64, String> {
    let cfg = config(dir);
    genesis_end(dir, &cfg.genesis, cfg.operator().unwrap()).map_err(|e| format!("{e:#}"))
}

/// The replica of the copy in `dir`, which the test key sealed, built with no ML-DSA key expected.
fn follow(dir: &std::path::Path) -> Follower {
    Follower::open(dir, SEGMENT_COMMANDS, DOMAIN, signer(), [signer()].into(), None, |_| {}).unwrap()
}

/// A copy whose checkpoints the input counters held, as a launch's first hour leaves it, is cut back to the seal over
/// its genesis credit, the rollback kept first with no root. The cut copy stands as the start requires. The promoted
/// key's sequencer recovers from it, with the genesis closed at the seal, and records the rollback, named with the
/// replica's root, before any other command. The log then replays under both keys.
#[tokio::test]
async fn a_promotion_past_a_strike_that_left_no_checkpoint_goes_on_from_the_genesis_end() {
    let (dir, credit) = held_genesis_log("promoted-genesis-end", 6);
    let entries = log_entries(&dir);
    let held = !entries.iter().any(|entry| matches!(entry, LogEntry::Checkpoint(_)));
    assert!(held, "the counters held every checkpoint");
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let follower = expecting(&dir, key.clone());
    let last = follower.replica().last_seq().expect("the copy holds commands");
    assert!(last > credit, "the struck epoch sequenced past the genesis");
    let resume = struck_resume(follower.replica(), &STRUCK, &config(&dir)).expect("a cut").unwrap();
    assert_eq!(resume, Resume::Genesis(credit));
    drop(follower);
    cut_back(&dir, &resume).unwrap();
    let kept = crate::standby::kept_rollback(&dir).unwrap().expect("the cut drops commands");
    assert_eq!(kept.checkpoint_seq, credit);
    assert!(crate::standby::unnamed(&kept), "the record names no root until the start names its replica's");

    let mut cut = expecting(&dir, key.clone());
    assert_eq!(cut.replica().last_seq(), Some(credit), "the copy ends at the genesis credit");
    covered(&mut cut, Some(&(signer(), key)), true).expect("the cut copy is covered and ends on the genesis seal");
    assert_eq!(missing(cut.replica(), &STRUCK), None, "the promotion fixed nothing the copy lacks");
    let root = cut.state_root();
    let named = crate::standby::named_rollback(&dir, kept, cut.replica().last_seq(), || root).unwrap();
    assert_eq!(named.checkpoint_root, root);

    let promoted = Arc::new(EnclaveKey::generate());
    let (own, parent) = (AccountId(promoted.address()), CheckpointParent::default());
    let log = cut.into_promoted_log(Some(parent), own, None).unwrap();
    let node = TestSequencer::promoted_resuming(&dir, log, promoted, parent, Some(named.clone()));
    node.submit(Command::Tick).await;
    node.stop().await;
    let resumed = log_entries(&dir).into_iter().find_map(|entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq == credit + 1 => Some(command),
        _ => None,
    });
    let resumed = resumed.expect("a command after the genesis credit");
    assert_eq!(resumed.sequenced.cmd, Command::ResumeAfterRollback(named), "the rollback is recorded first");
    assert_eq!(resumed.seal.map(|seal| seal.signer), Some(own), "under the promoted key");
    let attested = [signer(), own].into();
    crate::sequencer::replay_path_with_attested(&dir, Some(DOMAIN), attested, Default::default())
        .expect("the log replays under both keys");
}

/// A copy with no seal over its genesis credit holds no genesis end, and nothing is cut. When later commands follow the
/// credit, the read names the first of them. When the copy ends at the credit, it says so. A copy written with no
/// journal at all, which seals nothing, is rejected by the promotion past the strike.
#[tokio::test]
async fn a_copy_whose_genesis_no_seal_ends_is_rejected() {
    let (dir, credit) = held_genesis_log("promoted-genesis-unsealed", 6);
    crate::test_support::strip_seals_of(&dir, credit);
    let before = log_entries(&dir);
    let refused = end(&dir).unwrap_err();
    assert!(refused.contains(&format!("the command at seq {} follows the genesis credit", credit + 1)), "{refused}");
    assert_eq!(log_entries(&dir), before, "nothing is cut");

    let (ending, credit) = held_genesis_log("promoted-genesis-ends-at-credit", 0);
    crate::test_support::strip_seals_of(&ending, credit);
    assert!(end(&ending).unwrap_err().contains("the copy ends before a seal over its genesis credit"));

    let old = scratch_dir("promoted-genesis-before-journal");
    let node = TestSequencer::start_before_journal(&old, 1024);
    node.submit(Command::Tick).await;
    node.stop().await;
    let before = log_entries(&old);
    let follower = follow(&old);
    let refused = struck_resume(follower.replica(), &STRUCK, &config(&old)).expect("a cut is due").unwrap_err();
    let refused = format!("{refused:#}");
    assert!(refused.contains("holds no genesis end"), "{refused}");
    assert!(refused.contains("follows the genesis credit"), "{refused}");
    drop(follower);
    assert_eq!(log_entries(&old), before, "nothing is cut");
    assert!(crate::standby::kept_rollback(&old).unwrap().is_none(), "no rollback is kept");
}

/// The genesis end stands only where the copy up to it holds what a start under the member's config sequences on a
/// fresh log, and where the key that sealed the credit's command seals the credit. A copy whose first command a host
/// replaced, whose genesis lists a market the config does not, or whose credit another key sealed, has none. Nor does a
/// copy checked under a config whose operator activates another version, or one whose first segment the host no longer
/// holds.
#[test]
fn a_genesis_end_needs_the_configs_fresh_log_sealed_by_one_key() {
    let (dir, credit) = held_genesis_log("promoted-genesis-setup", 2);
    assert_eq!(end(&dir), Ok(credit));
    crate::test_support::rewrite_command(&dir, 0, |command| command.sequenced.cmd = Command::Tick);
    let refused = end(&dir).unwrap_err();
    assert!(refused.contains("the command at seq 0 is not one a start sequences"), "{refused}");

    let (dir, _) = held_genesis_log("promoted-genesis-other-market", 2);
    let cfg = config(&dir);
    let mut genesis = config(&dir).genesis;
    genesis.markets.pop();
    let refused = format!("{:#}", genesis_end(&dir, &genesis, cfg.operator().unwrap()).unwrap_err());
    assert!(refused.contains("differs from the config's [genesis]"), "{refused}");
    let classical = crate::test_support::classical_dev_operator();
    let refused = format!("{:#}", genesis_end(&dir, &cfg.genesis, classical).unwrap_err());
    assert!(refused.contains("this release activates"), "{refused}");

    let (dir, credit) = held_genesis_log("promoted-genesis-other-sealer", 2);
    crate::test_support::rewrite_command(&dir, credit, |command| {
        command.seal.as_mut().expect("the sequencer seals every command").signer = AccountId([0x77; 20]);
    });
    assert!(end(&dir).unwrap_err().contains("not by the key that sealed the credit"));

    let (dir, _) = held_genesis_log("promoted-genesis-unlisted-first", 2);
    let first = dir.join(crate::log::segment_name(0));
    assert!(first.exists() && crate::log::list_segments(&dir).unwrap().len() > 1, "the copy spans segments");
    std::fs::remove_file(first).unwrap();
    assert!(end(&dir).is_err(), "a copy without its first segment on the host holds no genesis end");
}

/// A carried genesis's end stands as a fresh log's under the config that carries it. A promotion past a strike that
/// left the vault no checkpoint goes on from it only while its carried source is the source vault's last accepted
/// checkpoint, and otherwise rejects the copy. A source vault that cannot be read, and a copy that cannot be read, are
/// tried again and reject nothing. No decision cuts the copy.
#[tokio::test]
async fn a_carried_genesis_end_stands_only_on_the_source_vaults_last_accepted_checkpoint() {
    use crate::sequencer::fixture_tests::{carrying_genesis, held_carried_genesis_log};
    let (dir, credit, source) = held_carried_genesis_log("promoted-genesis-carried", 2);
    let operator = config(&dir).operator().unwrap();
    assert_eq!(genesis_end(&dir, &carrying_genesis(), operator).unwrap(), credit);
    let uncarried = format!("{:#}", genesis_end(&dir, &config(&dir).genesis, operator).unwrap_err());
    assert!(uncarried.contains("differs from the config's [genesis]"), "{uncarried}");

    let follower = follow(&dir);
    assert_eq!(follower.replica().engine().carried_from(), Some(source), "the copy's genesis carries");
    let before = log_entries(&dir);
    let served = |checkpoint| {
        let dir = dir.clone();
        async move {
            let vault = alloy::primitives::Address::from(source.vault.0);
            let mut cfg = crate::carry::chain_tests::served_source(vault, checkpoint).await;
            (cfg.genesis, cfg.operator, cfg.node.log_dir) = (carrying_genesis(), config(&dir).operator, dir);
            cfg
        }
    };
    let accepted = served((source.seq, source.root)).await;
    let decided = struck_decision(&accepted, follower.replica(), &STRUCK).await.unwrap();
    assert!(matches!(decided, Struck::Cut(Resume::Genesis(seq)) if seq == credit), "{decided:?}");
    let moved = served((source.seq, B256::repeat_byte(0x99))).await;
    let decided = struck_decision(&moved, follower.replica(), &STRUCK).await.unwrap();
    let Struck::Refused(refused) = decided else { panic!("the copy stands on another source") };
    assert!(refused.to_string().contains("not the source vault's last accepted checkpoint"), "{refused:#}");

    // The dev config's custody is the mock's, whose source vault cannot be read.
    let mut unread = config(&dir);
    unread.genesis = carrying_genesis();
    let unread = struck_decision(&unread, follower.replica(), &STRUCK).await;
    assert!(unread.is_err(), "an unread source vault is tried again: {unread:?}");
    let first = dir.join(crate::log::segment_name(0));
    let permissions = std::fs::metadata(&first).unwrap().permissions();
    std::fs::set_permissions(&first, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    let unreadable = struck_decision(&accepted, follower.replica(), &STRUCK).await;
    std::fs::set_permissions(&first, permissions).unwrap();
    let unreadable = unreadable.expect_err("an unreadable copy is tried again");
    assert!(crate::log::unreadable(&unreadable), "{unreadable:#}");
    assert_eq!(log_entries(&dir), before, "no decision cuts the copy");
    assert!(crate::standby::kept_rollback(&dir).unwrap().is_none(), "nor keeps a rollback");
}
