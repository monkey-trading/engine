//! What a promoted member's copy must hold before it starts.

use alloy::primitives::B256;
use engine_core::command::Command;

use super::*;
use crate::log::{CheckpointDomain, LogEntry};
use crate::standby::Follower;
use crate::standby_key::{StandbyKeys, StandbyStart};
use crate::tee::EnclaveKey;
use crate::tee::sealing::{KeyStore, MockSealer};
use crate::test_support::log_entries;
use crate::test_support::{CHECKPOINT_EVERY, SEGMENT_COMMANDS, TestSequencer, scratch_dir};

/// The deployment the test sequencer seals and signs for.
const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

#[tokio::test]
async fn a_copy_lacking_either_prefix_the_promotion_fixed_names_what_it_lacks() {
    let dir = scratch_dir("promoted-prefixes");
    let node = TestSequencer::start(&dir, 1024);
    for _ in 0..12 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let signer = AccountId(EnclaveKey::test_key().address());
    let follower = Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let replica = follower.replica();
    let last = replica.last_seq().unwrap();
    let checkpoint = replica.last_checkpoint().cloned().expect("the log holds a checkpoint");
    let head = replica.link_at(last - 1).unwrap();
    let promotion = Promotion {
        turn: 20_400,
        position: 1,
        signer_epoch: 2,
        generation: 9,
        head_seq: head.seq,
        head_link: head.link,
        checkpoint_seq: checkpoint.seq,
        checkpoint_root: checkpoint.root.parse().unwrap(),
        at: 0,
        block: 0,
        carried: 20_400,
        struck: false,
    };
    assert_eq!(missing(replica, &promotion), None, "both prefixes held");
    let ahead = Promotion { head_seq: last + 3, ..promotion };
    let lacking = missing(replica, &ahead).unwrap();
    assert!(lacking.contains(&format!("seqs {}..={}", last + 1, last + 3)), "{lacking}");
    let forked = Promotion { head_link: B256::repeat_byte(0xee), ..promotion };
    assert!(missing(replica, &forked).unwrap().contains("holds link"), "another history at the head");
    let unaccepted = Promotion { checkpoint_root: B256::repeat_byte(0xee), ..promotion };
    assert!(missing(replica, &unaccepted).unwrap().contains("holds root"));
    let later = Promotion { checkpoint_seq: last + CHECKPOINT_EVERY, ..promotion };
    assert!(missing(replica, &later).unwrap().contains("up to the vault's latest checkpoint"));
    let none = Promotion { head_seq: 0, checkpoint_seq: 0, ..promotion };
    assert_eq!(missing(replica, &none), None, "a first epoch with no head and no checkpoint fixes nothing");
}

/// A promotion past a strike that retired the outgoing signer cuts a copy running past the checkpoint it fixed back to
/// that checkpoint, which the copy must hold at its root, keeping the rollback first, and refuses a strike that left the
/// vault no checkpoint; a promotion with no such strike, or a copy that ends on that checkpoint, goes on as it stands.
/// The copy cut back stands as the start then requires: covered by the outgoing signer's seals, ending on one, and
/// holding the checkpoint the promotion fixed.
#[tokio::test]
async fn a_promotion_past_a_struck_epoch_cuts_back_to_the_checkpoint_it_fixed() {
    let dir = scratch_dir("promoted-struck");
    let node = TestSequencer::start_sealing_every_batch(&dir, 1024);
    for _ in 0..12 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let signer = AccountId(EnclaveKey::test_key().address());
    let follower = Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let replica = follower.replica();
    let last = replica.last_seq().unwrap();
    // A drained stop checkpoints the tip: the promotion fixed one before it, which commands follow.
    let checkpoint =
        (0..last).rev().find_map(|seq| replica.checkpoint_at(seq).cloned()).expect("an earlier checkpoint");
    let promotion = Promotion {
        turn: 20_400,
        position: 1,
        signer_epoch: 3,
        generation: 9,
        head_seq: 0,
        head_link: B256::ZERO,
        checkpoint_seq: checkpoint.seq,
        checkpoint_root: checkpoint.root.parse().unwrap(),
        at: 0,
        block: 0,
        carried: 20_400,
        struck: true,
    };
    assert!(struck_resume(replica, &Promotion { struck: false, ..promotion }).is_none(), "no strike: no cut");
    let at_tip = Promotion { checkpoint_seq: last, ..promotion };
    assert!(replica.checkpoint_at(last).is_some() && struck_resume(replica, &at_tip).is_none(), "ends on it");
    let fixed = struck_resume(replica, &promotion).expect("a cut").unwrap();
    assert_eq!((fixed.seq, fixed.root.as_str()), (checkpoint.seq, checkpoint.root.as_str()));
    assert_eq!(fixed.signer, signer);
    let other = Promotion { checkpoint_root: B256::repeat_byte(0xee), ..promotion };
    assert!(struck_resume(replica, &other).unwrap().unwrap_err().to_string().contains("lacks the checkpoint"));
    let none = Promotion { checkpoint_seq: 0, checkpoint_root: B256::ZERO, ..promotion };
    assert!(struck_resume(replica, &none).unwrap().unwrap_err().to_string().contains("no checkpoint"));
    // The cut keeps the rollback first, then drops every command after the checkpoint and every custody cursor that
    // records the log past it, keeping one that does not and one with no log seq.
    drop(follower);
    let cursor_dir = scratch_dir("promoted-struck-cursors");
    let cursors = ["past", "at", "none"].map(|name| cursor_dir.join(format!("{name}.json")));
    std::fs::write(&cursors[0], format!(r#"{{"log_seq":{}}}"#, checkpoint.seq + 1)).unwrap();
    std::fs::write(&cursors[1], format!(r#"{{"log_seq":{}}}"#, checkpoint.seq)).unwrap();
    std::fs::write(&cursors[2], r#"{"log_seq":null}"#).unwrap();
    cut_back(&dir, &fixed, cursors.iter().map(|path| path.as_path())).unwrap();
    let kept: Vec<_> = cursors.iter().map(|path| path.exists()).collect();
    assert_eq!(kept, [false, true, true], "only the cursor past the cut goes");
    let rollback = crate::standby::kept_rollback(&dir).unwrap().expect("the cut drops commands");
    assert_eq!(rollback.checkpoint_seq, checkpoint.seq);
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let mut reopened = expecting(&dir, key.clone());
    assert_eq!(reopened.replica().last_seq(), Some(checkpoint.seq));
    covered(&mut reopened, Some(&(signer, key)), true).expect("the cut copy is covered and ends on a seal");
    assert_eq!(missing(reopened.replica(), &promotion), None, "it holds the checkpoint the promotion fixed");
}

/// Setting a removed promotion's history aside records its phase first and moves the record last, so
/// a start after a crash at any step finishes it: here the key was already moved when the process
/// stopped, and the next quarantine moves the log and the record and leaves nothing to reopen.
#[test]
fn an_interrupted_quarantine_finishes_from_its_recorded_phase() {
    let dir = scratch_dir("promoted-quarantine");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    std::fs::create_dir_all(&sealing).unwrap();
    std::fs::create_dir_all(&log).unwrap();
    std::fs::write(log.join("segment"), b"history").unwrap();
    let key = sealing.join("key-9.sealed.json");
    std::fs::write(&key, b"sealed").unwrap();
    let record = Record::new(AccountId([0xca; 20]), AccountId([0x5b; 20]), PROMOTION, 121);
    record.write(&sealing).unwrap();
    // The first attempt stops after its phase and the key's move.
    Record { quarantining: true, ..record }.write(&sealing).unwrap();
    std::fs::rename(&key, sealing.join("key-9.sealed.json.quarantined-20400-1-0")).unwrap();
    let loaded = Record::load(&sealing).unwrap().expect("the record stays until the quarantine ends");
    assert!(loaded.quarantining, "a start finds the phase");
    quarantine(&log, &sealing, &key, &loaded).unwrap();
    assert!(!log.exists() && dir.join("log.quarantined-20400-1-0").join("segment").exists(), "the log is aside");
    assert!(Record::load(&sealing).unwrap().is_none(), "the record goes last");
    assert!(sealing.join(format!("{RECORD}.quarantined-20400-1-0")).exists());
    // A quarantine stopped by a failed rename has recorded its phase already: here the log's target is
    // taken, so the key moves and the log does not.
    let stopped = Record { turn: 20_402, ..record };
    std::fs::create_dir_all(&log).unwrap();
    std::fs::create_dir_all(dir.join("log.quarantined-20402-1-0").join("taken")).unwrap();
    std::fs::write(&key, b"sealed").unwrap();
    stopped.write(&sealing).unwrap();
    assert!(quarantine(&log, &sealing, &key, &stopped).is_err());
    assert!(!key.exists() && log.exists());
    assert!(Record::load(&sealing).unwrap().is_some_and(|loaded| loaded.quarantining), "the phase came first");
    std::fs::remove_dir_all(&log).unwrap();
    // A fresh quarantine, of another turn's promotion, moves everything.
    let fresh = Record { turn: 20_401, ..record };
    std::fs::create_dir_all(&log).unwrap();
    std::fs::write(&key, b"sealed").unwrap();
    fresh.write(&sealing).unwrap();
    quarantine(&log, &sealing, &key, &fresh).unwrap();
    assert!(!key.exists() && !log.exists() && Record::load(&sealing).unwrap().is_none());
}

/// A start after a promotion routes by what the chain shows of it, over a copy holding a trade the
/// promoted member sequenced and the keys resealed for it: standing, it resumes; unsettled or behind,
/// it waits with everything in place; passed or ended, it follows; removed by a reorg, it sets that
/// exact history aside with the resealed keys, so no start reopens the promoted key, which a new
/// standby key replaces, nor resumes under its epoch.
#[tokio::test]
async fn a_start_after_a_promotion_routes_by_its_standing_and_sets_a_removed_ones_trade_aside() {
    let standings =
        [Standing::Stands, Standing::Unsettled, Standing::Behind, Standing::Passed, Standing::Ended, Standing::Gone];
    for standing in standings {
        let dir = scratch_dir(&format!("promoted-settle-{standing:?}"));
        let (sealing, log) = (dir.join("sealing"), dir.join("log"));
        let traded = sequence_a_trade(&log).await;
        let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
        let promoted = keys.address();
        let store = keys.reseal(PROMOTION.generation).unwrap();
        let key = crate::tee::sealing::file_for(&sealing, &store.release(), PROMOTION.generation);
        let record = Record::new(AccountId([0xca; 20]), promoted, PROMOTION, traded);
        record.write(&sealing).unwrap();
        let resumed = settle(standing, &record, (&log, &sealing, &key)).unwrap();
        let held = (log.exists(), key.exists(), Record::load(&sealing).unwrap().is_some());
        match standing {
            Standing::Stands => assert!(resumed.is_none() && held == (true, true, true), "resumes from the copy"),
            Standing::Unsettled | Standing::Behind => {
                assert!(matches!(resumed, Some(Resumed::Wait)) && held == (true, true, true), "{standing:?}: waits");
            }
            Standing::Passed => assert!(matches!(resumed, Some(Resumed::None)) && held == (true, true, true)),
            Standing::Ended => assert!(matches!(resumed, Some(Resumed::None)) && held == (true, true, false)),
            Standing::Gone => {
                assert!(matches!(resumed, Some(Resumed::None)) && held == (false, false, false), "set aside");
                let aside = dir.join("log.quarantined-20400-1-0");
                let fills = log_entries(&aside).into_iter().filter(|entry| match entry {
                    LogEntry::Command(command) => command.sequenced.seq == traded,
                    _ => false,
                });
                assert_eq!(fills.count(), 1, "the trade the promotion's history holds is aside");
                let sealer = MockSealer { launch_digest: LAUNCH };
                let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap();
                assert!(reopened.is_none(), "the promoted key opens as no generation's keys");
                let chain = crate::liveness::fake::FakeChain::new(Default::default());
                let domain = crate::liveness::fake::DOMAIN.standby;
                let opened = StandbyKeys::open_or_generate(
                    &sealing,
                    Box::new(sealer),
                    CONFIG,
                    &chain,
                    &domain,
                    record.candidate,
                );
                let StandbyStart::Standby { keys, generated } = opened.await.unwrap() else { panic!("promoted") };
                assert!(generated && keys.address() != promoted, "a new standby key replaces the promoted one");
            }
        }
    }
}

/// The measurement and config hash the routing test's keys are sealed for.
const LAUNCH: [u8; 48] = [0x5d; 48];
const CONFIG: [u8; 32] = [0xc5; 32];

/// Sequences a deposit and a filled order into a log at `dir`, returning the seq of the fill.
async fn sequence_a_trade(dir: &std::path::Path) -> u64 {
    let clock = std::sync::Arc::new(crate::clock::test_clock::TestClock::default());
    let genesis = crate::sequencer::genesis_commands(&crate::test_support::dev_config().genesis);
    let node = TestSequencer::start_legacy_at(dir, 64, clock.clone(), genesis);
    let ts = crate::clock::Clock::now_ms(clock.as_ref());
    let quotes = ["a", "b", "c"].map(|source| engine_core::price::SourceQuote {
        source: source.into(),
        mid: engine_core::Fixed::from_int(100_000),
        ts,
        contract: None,
    });
    node.submit(Command::Prices { market: 1, quotes: quotes.to_vec() }).await;
    node.submit(crate::test_support::deposit(1_000, "promoted-trade")).await;
    let order = engine_core::command::OrderRequest {
        account: crate::test_support::TRADER,
        client_id: 1,
        market: 1,
        side: engine_core::types::Side::Buy,
        qty: "0.01".parse().unwrap(),
        kind: engine_core::command::OrderKind::Market {
            quoted: engine_core::Fixed::from_int(100_000),
            max_slippage_bps: None,
        },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let filled = node.submit(Command::PlaceOrder(order)).await;
    assert!(filled.iter().any(|event| matches!(event, engine_core::event::Event::Fill(_))), "{filled:?}");
    let seq = node.next_seq().await - 1;
    node.stop().await;
    seq
}

/// The promotion the quarantine test records.
const PROMOTION: Promotion = Promotion {
    turn: 20_400,
    position: 1,
    signer_epoch: 2,
    generation: 9,
    head_seq: 120,
    head_link: B256::repeat_byte(0x4c),
    checkpoint_seq: 100,
    checkpoint_root: B256::repeat_byte(0x7e),
    at: 0,
    block: 0,
    carried: 20_400,
    struck: false,
};

/// A promotion trusts a clean head only under a key an expectation confirmed: a replica that took the outgoing signer's
/// key from the copy's own entries is built again under the key a follower of the member checked, and with none
/// checked the promotion is refused.
#[tokio::test]
async fn a_promotion_confirms_the_outgoing_signers_key_before_it_trusts_its_seals() {
    let dir = scratch_dir("promoted-unconfirmed-key");
    let node = TestSequencer::start(&dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let signer = AccountId(EnclaveKey::test_key().address());
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let follower = Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    assert!(follower.replica().seals(&signer), "the copy holds the signer's seals");
    let none = crate::standby::HeldKeys::default();
    let refused = confirm_outgoing(follower.replica(), &none).unwrap_err();
    assert!(refused.to_string().contains("no follower of this member checked"), "{refused:#}");
    let held = crate::standby::operator_key::held_for_test(signer, key.clone());
    assert_eq!(confirm_outgoing(follower.replica(), &held).unwrap(), Some((signer, key.clone())));
    // A replica built expecting the checked key from the start needs no rebuild.
    assert_eq!(confirm_outgoing(expecting(&dir, key.clone()).replica(), &none).unwrap(), None);
    // A copy stripped of its seals and signer entries stands under no identity: under the key a follower checked, the
    // stripped seals refuse it, and with no identity confirmed nothing tells it from a forgery.
    crate::test_support::strip_journal(&dir);
    let refused = confirm_outgoing(expecting(&dir, key.clone()).replica(), &none).unwrap_err();
    assert!(refused.to_string().contains("holds no seal"), "{refused:#}");
    let stripped = Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let refused = confirm_outgoing(stripped.replica(), &none).unwrap_err();
    assert!(refused.to_string().contains("no follower of this member checked"), "{refused:#}");
}

/// The replica of the copy in `dir` built expecting the test key's signer's ML-DSA key to be `key`.
fn expecting(dir: &std::path::Path, key: engine_wire::PqPublicKey) -> Follower {
    let signer = AccountId(EnclaveKey::test_key().address());
    opened(dir, vec![(signer, key)]).unwrap()
}

/// The replica of the copy in `dir`, which the test key's signer sealed, built expecting the identities in `expects`.
/// Error cases:
/// - the copy does not replay under them
fn opened(dir: &std::path::Path, expects: Vec<crate::standby::Expect>) -> anyhow::Result<Follower> {
    let signer = AccountId(EnclaveKey::test_key().address());
    let records = (None, None, None, None, expects, None);
    let (workers, signers) = (crate::log::ReplayWorkers::available(), [signer].into());
    let pins = (None, &[][..]);
    Follower::open_pinned(dir, SEGMENT_COMMANDS, workers, DOMAIN, signer, signers, records, pins, None, |_| Ok(()))
}

/// The end of `follower`'s copy as a promotion seals it with the keys: its replica's end, and the lines its writer took
/// through it.
fn sealed_end(follower: &Follower) -> crate::tee::keys::SealedEnd {
    let (at, link) = follower.replica().end().expect("the copy's end");
    let lines = follower.lines().expect("the copy's lines");
    crate::tee::keys::SealedEnd { seq: at.seq, index: at.index, link, lines }
}

/// The ends `end` names, as a restart anchors them (`frontier::Anchors::ends`).
fn ends_of(end: &crate::tee::keys::SealedEnd) -> Vec<(crate::log::Offset, B256, B256)> {
    vec![(end.offset(), end.link, end.lines)]
}

/// Where `follower`'s replica's read of the copy ended, as a restart checks it (`frontier::authenticate_end`).
fn read_end(follower: &Follower) -> crate::log::journal::frontier::ReadEnd<'_> {
    let (replica, lines) = (follower.replica(), follower.lines());
    let (tail, end, broken) = (replica.tail(), replica.end(), replica.journal_broken());
    crate::log::journal::frontier::ReadEnd { tail, end, lines, broken }
}

/// A promoted member that restarts before its first write keeps the outgoing signer's commands its copy verified past
/// the vault's checkpoint and the promotion's head: the copy's end is sealed with the keys it reseals, and the
/// restart's walk takes the copy through that end as through a journal MAC of its own.
#[tokio::test]
async fn a_restart_before_the_first_write_keeps_the_copy_its_resealed_keys_name() {
    use crate::log::journal::frontier::{Anchors, Own, authenticate_end, recover_tail};
    let dir = scratch_dir("promoted-restart-end");
    let (sealing, log) = (dir.join("sealing"), dir.join("log"));
    // The outgoing signer checkpoints every four commands: the vault holds the checkpoint before its last, and the
    // promotion's head is at it.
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
    let signer = AccountId(EnclaveKey::test_key().address());
    let open = || Follower::open(&log, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let follower = open();
    assert!(follower.replica().last_seq() > Some(vault.seq), "the copy holds commands past the vault's checkpoint");
    let keys = StandbyKeys::sealed_for_test(&sealing, LAUNCH, CONFIG);
    let promoted = keys.signing_for_test();
    keys.end_promotion_at(sealed_end(&follower), None);
    drop(keys.reseal(PROMOTION.generation).unwrap());
    let sealer = MockSealer { launch_digest: LAUNCH };
    let reopened = KeyStore::open(&sealing, &sealer, CONFIG, PROMOTION.generation).unwrap().expect("resealed keys");
    let end = reopened.keys().promotion_end.expect("the copy's end sealed with the keys");
    // The restart, under the promoted key, which wrote nothing in the copy.
    let journal = promoted.journal_mac_key();
    let (signer, pq) = (AccountId(promoted.address()), promoted.pq_public_key());
    let own = Own { key: &journal, signer, pq, domain: DOMAIN };
    let unsealed = Anchors { checkpoints: vec![(vault.seq, vault.root.parse().unwrap())], ..Anchors::default() };
    let unsealed = Anchors { named: Some(vault.seq), ..unsealed };
    let sealed = Anchors { named: Some(end.seq), ends: ends_of(&end), ..unsealed.clone() };
    assert_eq!(recover_tail(&log, &own, &sealed).unwrap(), None, "the restart keeps the copy through its sealed end");
    let rebuilt = open();
    authenticate_end(&read_end(&rebuilt), &own, &sealed).expect("the read ends there");
    // Without the sealed end, the walk finds no MAC of the promoted key and cuts back to the vault's checkpoint.
    let cut = recover_tail(&log, &own, &unsealed).unwrap().expect("a cut");
    assert_eq!(cut.after.seq, vault.seq, "the cut keeps nothing past the vault's checkpoint");
}

/// A copy whose `pq` seals a host stripped, keeping its `signer` entries, holds no seal of the outgoing signer: a
/// `signer` entry is no seal, so a promotion under the ML-DSA key a follower checked refuses it.
#[tokio::test]
async fn a_promotion_takes_no_signer_entry_for_a_seal() {
    let dir = scratch_dir("promoted-signer-entries");
    let (signer, key) = sealed_copy(&dir).await;
    let none = crate::standby::HeldKeys::default();
    assert_eq!(confirm_outgoing(expecting(&dir, key.clone()).replica(), &none).unwrap(), None);
    crate::test_support::strip_seals(&dir);
    let stripped = expecting(&dir, key);
    assert!(!stripped.replica().seals(&signer), "the copy's signer entries are no sealing");
    assert!(!stripped.replica().sealed(&signer), "and it holds none of its seals");
    let refused = confirm_outgoing(stripped.replica(), &none).unwrap_err();
    assert!(refused.to_string().contains("holds no seal"), "{refused:#}");
}

/// A promotion settles its replica's cover as a whole replay of the copy does: under the outgoing signer's ML-DSA key,
/// a copy whose runs of that signer no seal of it covers, its seals stripped, is refused, and the honest copy stands.
#[tokio::test]
async fn a_promotion_refuses_the_outgoing_signers_runs_no_seal_covers() {
    let dir = scratch_dir("promoted-uncovered-runs");
    let (signer, key) = sealed_copy(&dir).await;
    let identity = (signer, key.clone());
    covered(&mut expecting(&dir, key.clone()), Some(&identity), true).expect("the honest copy stands");
    crate::test_support::strip_seals(&dir);
    let refused = covered(&mut expecting(&dir, key), Some(&identity), true).unwrap_err();
    assert!(format!("{refused:#}").contains(&format!("no pq seal of {signer} covers them")), "{refused:#}");
}

/// A copy whose last command's clean seal a host replaced with another line, every entry keeping its offset, ends on a
/// command of the outgoing signer that no seal names: the check of the copy's end, which a promotion's start and its
/// restarts both run, refuses it under that signer's ML-DSA key, and passes the honest copy.
#[tokio::test]
async fn a_copy_whose_last_seal_gave_way_to_a_filler_line_does_not_end_on_a_seal() {
    let dir = scratch_dir("promoted-filler-seal");
    let node = TestSequencer::start_sealing_every_batch(&dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    // The outgoing operator failed before its next checkpoint: its last run is open at the copy's end.
    crate::test_support::drop_last_checkpoint(&dir);
    let (signer, key) = (AccountId(EnclaveKey::test_key().address()), EnclaveKey::test_key().pq_public_key().clone());
    let identity = (signer, key.clone());
    let mut honest = expecting(&dir, key.clone());
    covered(&mut honest, Some(&identity), false).expect("the honest copy ends on its signer's clean seal");
    let last = honest.replica().last_seq();
    drop(honest);
    assert_eq!(crate::test_support::replace_last_seal(&dir), last.unwrap(), "the last seal named the last command");
    let mut filled = expecting(&dir, key);
    assert_eq!(filled.replica().last_seq(), last, "the copy holds the same commands");
    let refused = covered(&mut filled, Some(&identity), false).unwrap_err();
    assert!(refused.to_string().contains("its seal was removed"), "{refused:#}");
}

/// Sequences six ticks into a log at `dir` under the test key, which seals them; returns its signer and ML-DSA key.
async fn sealed_copy(dir: &std::path::Path) -> (AccountId, engine_wire::PqPublicKey) {
    let node = TestSequencer::start(dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    (AccountId(EnclaveKey::test_key().address()), EnclaveKey::test_key().pq_public_key().clone())
}

mod refusals;
mod restart;
