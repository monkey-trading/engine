//! Which copies hold a tail no log will extend: an orphaned promotion's, or a superseded epoch's.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::Bytes;
use alloy::sol_types::SolCall;
use anyhow::bail;
use engine_core::command::Command;

use super::*;
use crate::liveness::chain::{headsCall, headsReturn};
use crate::log::{CheckpointDomain, MANIFEST};
use crate::standby::Follower;
use crate::standby_key::chain::{signerAtEpochCall, signerEpochCall};
use crate::tee::EnclaveKey;
use crate::test_support::{SEGMENT_COMMANDS, TestSequencer, scratch_dir};

/// The deployment the test sequencer seals and signs for.
const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
const VAULT: Address = Address::repeat_byte(0x7a);
const LOG_HEADS: Address = Address::repeat_byte(0x4d);
/// The promoted member's standby key, which the returning operator follows.
const PROMOTED: AccountId = AccountId([0xb2; 20]);

/// A copy's tail is an orphaned promotion's only when another key than the followed enclave sealed
/// it, a final block well past its last stamp exists, and that block's recent signer epochs name the
/// key in none: a promotion still short of finality, or a key the vault named, keeps its tail.
#[test]
fn a_tail_is_orphaned_only_once_a_final_block_well_past_it_names_its_key_in_no_epoch() {
    let (incumbent, promoted, other) = (AccountId([0xa1; 20]), AccountId([0xb2; 20]), AccountId([0xc3; 20]));
    let stamp_ms: Millis = 1_800_000_000_000;
    let past = 1_800_000_000 + ORPHAN_MARGIN_S;
    let cases = [
        ("a removed promotion's key", promoted, past, vec![incumbent, other], true),
        ("the followed enclave's own tail", incumbent, past, vec![other], false),
        ("a promotion the final block names", promoted, past, vec![incumbent, promoted], false),
        ("a final block within the margin", promoted, past - 1, vec![incumbent], false),
    ];
    for (case, sealer, final_time_s, named, expected) in cases {
        assert_eq!(orphaned(sealer, incumbent, stamp_ms, final_time_s, &named), expected, "{case}");
    }
}

/// A tail is superseded only when the newest epoch naming its key has ended at the final block and the
/// copy runs past that epoch's last head on the same history, or that epoch posted none.
#[test]
fn a_tail_is_superseded_only_past_the_last_head_of_its_keys_ended_epoch() {
    let (outgoing, promoted) = (AccountId([0xa1; 20]), AccountId([0xb2; 20]));
    let epochs = [(1, AccountId([0xc3; 20])), (2, outgoing), (3, promoted)];
    assert_eq!(ended_epoch(outgoing, 3, &epochs), Some(2), "a promotion ended the key's epoch");
    assert_eq!(ended_epoch(promoted, 3, &epochs), None, "the vault's latest epoch has not ended");
    assert_eq!(ended_epoch(AccountId([0xd4; 20]), 3, &epochs), None, "a key no recent epoch names");
    let reinstalled = [(2, outgoing), (3, promoted), (4, outgoing)];
    assert_eq!(ended_epoch(outgoing, 4, &reinstalled), None, "a key the latest epoch names again");
    let retired = [(2, outgoing)];
    assert_eq!(ended_epoch(outgoing, 2, &retired), None, "a retired signer's epoch is still the latest");

    let (link, other) = (B256::repeat_byte(0x11), B256::repeat_byte(0x22));
    let cases = [
        ("commands past the head on its history", (40, link), Some(link), 45, true),
        ("a copy ending at the head", (40, link), Some(link), 40, false),
        ("a copy short of the head", (40, link), None, 39, false),
        ("another history at the head", (40, link), Some(other), 45, false),
        ("an epoch that posted no head", (0, B256::ZERO), None, 45, true),
    ];
    for (case, head, held, last_seq, expected) in cases {
        assert_eq!(superseded(head, held, last_seq), expected, "{case}");
    }
}

/// A failed operator whose last commands reached no member, restarted as a member under the member
/// promoted in its place, finds its copy's tail superseded once a final block shows its epoch ended
/// with an earlier head, or with none, and sets the copy aside; before that, or with the copy at that
/// head, or on another history there, it keeps it.
#[tokio::test]
async fn a_returning_operators_tail_past_its_epochs_last_head_is_set_aside() {
    let dir = scratch_dir("orphans-superseded");
    let node = TestSequencer::start(&dir, 1024);
    for _ in 0..12 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let outgoing = AccountId(EnclaveKey::test_key().address());
    let follower = Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, outgoing, [outgoing].into(), None, |_| {}).unwrap();
    let replica = follower.replica();
    let last = replica.last_seq().unwrap();
    let posted = replica.link_at(last - 3).unwrap();
    let stamp_s = u64::try_from(replica.link_at(last).unwrap().ts / 1000).unwrap();
    let promoted_final = FinalBlock {
        time: stamp_s + 60,
        latest: 2,
        signers: [(1, outgoing), (2, PROMOTED)].into(),
        heads: [(1, (posted.seq, posted.link))].into(),
        struck: BTreeSet::new(),
    };
    let tail = |block: FinalBlock| async move {
        let seen = read_final(&block, (VAULT, LOG_HEADS), outgoing).await.unwrap();
        tail_of(&seen, replica, PROMOTED)
    };
    assert_eq!(
        tail(promoted_final.clone()).await,
        Some(Tail::Superseded { epoch: 1, head_seq: posted.seq }),
        "the commands past the epoch's last head",
    );
    let unfinal = FinalBlock { latest: 1, signers: [(1, outgoing)].into(), ..promoted_final.clone() };
    assert_eq!(tail(unfinal).await, None, "a promotion not final yet");
    let at_tip = replica.link_at(last).unwrap();
    let held = FinalBlock { heads: [(1, (at_tip.seq, at_tip.link))].into(), ..promoted_final.clone() };
    assert_eq!(tail(held.clone()).await, None, "every command was in a posted head");
    let struck = FinalBlock { struck: [1].into(), ..held };
    let after_strike = Some(Tail::Superseded { epoch: 1, head_seq: 0 });
    assert_eq!(
        tail(struck).await,
        after_strike,
        "a struck epoch's heads bind nothing: its successor resumed before them"
    );
    let forked = FinalBlock { heads: [(1, (posted.seq, B256::repeat_byte(0xee)))].into(), ..promoted_final.clone() };
    assert_eq!(tail(forked).await, None, "a copy on another history than the epoch's head");
    let unposted = FinalBlock { heads: BTreeMap::new(), ..promoted_final.clone() };
    let none_posted = Some(Tail::Superseded { epoch: 1, head_seq: 0 });
    assert_eq!(tail(unposted).await, none_posted, "an epoch that posted no head bound none of its commands");
    let seen = read_final(&promoted_final, (VAULT, LOG_HEADS), outgoing).await.unwrap();
    assert_eq!(tail_of(&seen, replica, outgoing), None, "the followed enclave's own tail");
    let removed = FinalBlock {
        time: stamp_s + ORPHAN_MARGIN_S,
        signers: [(1, AccountId([0xc3; 20])), (2, PROMOTED)].into(),
        ..promoted_final.clone()
    };
    assert_eq!(tail(removed).await, Some(Tail::Orphaned), "a key no epoch names is an orphaned promotion's");

    let aside = set_aside(&dir, &format!("superseded-{last}")).unwrap();
    assert!(!dir.exists(), "the copy is gone, so the member rebuilds it from the archive");
    assert!(Path::new(&aside).join(MANIFEST).exists(), "the set-aside copy keeps the tail");
    assert!(aside.to_string_lossy().ends_with(&format!(".superseded-{last}")));
}

// ── Helpers ──

/// A final block answering the vault's signer epochs and `LogHeads`' heads.
#[derive(Clone)]
struct FinalBlock {
    time: u64,
    latest: u64,
    signers: BTreeMap<u64, AccountId>,
    heads: BTreeMap<u64, (u64, B256)>,
    /// The signer epochs a strike marked.
    struck: BTreeSet<u64>,
}

impl AgreedBlock for FinalBlock {
    fn time(&self) -> u64 {
        self.time
    }

    fn number(&self) -> u64 {
        100
    }

    fn hash(&self) -> B256 {
        B256::repeat_byte(0x99)
    }

    async fn call(&self, _operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let out = if to == VAULT && data.starts_with(&signerEpochCall::SELECTOR) {
            signerEpochCall::abi_encode_returns(&self.latest)
        } else if to == VAULT && data.starts_with(&signerAtEpochCall::SELECTOR) {
            let epoch = signerAtEpochCall::abi_decode(&data)?.epoch;
            let signer = self.signers.get(&epoch).map_or(Address::ZERO, |signer| Address::from(signer.0));
            signerAtEpochCall::abi_encode_returns(&signer)
        } else if data.starts_with(&epochStruckCall::SELECTOR) {
            epochStruckCall::abi_encode_returns(&self.struck.contains(&epochStruckCall::abi_decode(&data)?.epoch))
        } else if to == LOG_HEADS && data.starts_with(&headsCall::SELECTOR) {
            let epoch = headsCall::abi_decode(&data)?.epoch;
            let (seq, link) = self.heads.get(&epoch).copied().unwrap_or_default();
            headsCall::abi_encode_returns(&headsReturn { seq, link, signedAt: 0, boundBlock: 0, postedAt: 0 })
        } else {
            bail!("the final block answers no other call");
        };
        Ok(Bytes::from(out))
    }
}

/// A tail is another member's only when the copy's latest `TurnTaken` names none of this node's candidates, under the
/// tail's own key, in the turn the tail ends in: a member that held the turn's keys in an earlier turn holds the same
/// address and cuts quietly, reading neither its keys nor more than it needs. A key a promotion put in office past that
/// `TurnTaken`, a turn this node's candidate took, as before an upgrade, one a promotion or skip reassigned to it, one
/// begun after it, a seal or own candidates that cannot be read, and a sealer or keys that cannot be read all leave the
/// tail to the keys this node sealed, so its own is kept.
#[test]
fn a_tail_is_another_members_only_in_its_turn_under_the_tails_own_key() {
    let (sealer, promoted, never) = (AccountId([7; 20]), AccountId([9; 20]), AccountId([8; 20]));
    let (ours, them) = (AccountId([0xa0; 20]), AccountId([0xb0; 20]));
    let us: std::collections::BTreeSet<AccountId> = [ours].into();
    let own = Some(&us);
    let sealed = || Some([sealer, promoted].into_iter().collect::<std::collections::BTreeSet<_>>());
    let unread = || -> Option<std::collections::BTreeSet<AccountId>> { panic!("the keys read in another's turn") };
    let taken = |candidates: &[AccountId], later_turn| {
        Some(Taken { seq: 10, turn: 41, candidates: candidates.iter().copied().collect(), later_turn })
    };
    let by = |key| move |seq| (seq == 10).then_some(key);
    let none = || None;
    assert!(owns(Some(sealer), None, own, by(sealer), none, sealed), "with no turn taken, a key this node sealed");
    assert!(!owns(Some(never), None, own, by(sealer), none, sealed), "a key this node never sealed");
    assert!(!owns(Some(sealer), taken(&[them], false), own, by(sealer), none, unread), "another member's turn");
    assert!(
        owns(Some(sealer), taken(&[ours], false), own, by(sealer), none, sealed),
        "its own turn, under any release"
    );
    assert!(owns(Some(promoted), taken(&[them], false), own, by(sealer), none, sealed), "a key promoted past it");
    assert!(owns(Some(sealer), taken(&[them, ours], false), own, by(sealer), none, sealed), "a turn reassigned to it");
    assert!(owns(Some(sealer), taken(&[them], true), own, by(sealer), none, sealed), "a turn begun after it");
    assert!(owns(Some(sealer), taken(&[them], false), own, |_| None, none, sealed), "its seal unread");
    assert!(owns(Some(sealer), taken(&[them], false), None, by(sealer), none, sealed), "own candidates unknown");
    assert!(!owns(Some(never), taken(&[them], false), own, |_| None, none, sealed), "and the key never sealed");
    assert!(owns(Some(never), None, own, by(sealer), none, || None), "keys that cannot be read");
    assert!(owns(None, taken(&[them], false), own, by(sealer), none, unread), "a sealer the replica does not hold");
}

/// What the records say of a tail's writers: the latest `TurnTaken`'s member, each promotion or skip mirrored after it,
/// and whether a later turn had begun by the tail's end; nothing when no `TurnTaken` names who held the turn.
#[test]
fn a_tails_writers_are_the_turn_taken_and_the_reassignments_after_it() {
    use engine_core::event::Event;
    use engine_core::turns::TurnReason;
    let (turn, first, skipped_to) = (20_000, AccountId([0xa0; 20]), AccountId([0xb0; 20]));
    let at = |turn| engine_core::turns::boundary(turn).unwrap();
    let turn_taken = Event::TurnTaken { turn, candidate: first, release: B256::repeat_byte(1) };
    let mut takings = crate::log_check::Takings::default();
    assert!(taken(&takings, 5).is_none(), "no records");
    takings.command(5, &[]);
    takings.stamped(5, at(turn) - 1);
    assert!(taken(&takings, 5).is_none(), "no turn taken");
    takings.command(10, std::slice::from_ref(&turn_taken));
    takings.stamped(10, at(turn));
    takings.command(20, &[]);
    takings.stamped(20, at(turn) + 1);
    let same = taken(&takings, 20).expect("a turn taken");
    assert_eq!((same.seq, same.later_turn), (10, false));
    assert_eq!(same.candidates, [first].into());
    let skip = Event::TurnAssigned {
        turn,
        position: 1,
        reason: TurnReason::Skip,
        candidate: skipped_to,
        admin_key: skipped_to,
        admin_pq_key_id: None,
        applies_at: 0,
    };
    takings.command(25, &[skip]);
    takings.stamped(25, at(turn) + 2);
    assert_eq!(taken(&takings, 25).unwrap().candidates, [first, skipped_to].into(), "a skip mirrored after it");
    takings.command(30, &[]);
    takings.stamped(30, at(turn + 1));
    assert!(taken(&takings, 30).unwrap().later_turn, "a turn begun after it");
}

/// A skip's member that fails before the skip's mirror reaches its copy, the skipped member's `TurnTaken` standing in
/// the same turn under the same key, keeps its own tail on its restart: the record it wrote beside the keys it sealed
/// for the skip names that turn and key. A record of an earlier turn or of another key keeps nothing, and neither does
/// one beneath a later holding's keys.
#[tokio::test]
async fn a_skips_member_keeps_its_tail_before_the_skip_is_mirrored() {
    use crate::handover::assigned::skip_taken;
    use crate::tee::keys::KeySet;
    use crate::tee::sealing::{KeyStore, MockSealer, Release};
    use engine_core::event::Event;
    let (turn, skipped, member, key) = (20_000, AccountId([0xa0; 20]), AccountId([0xb0; 20]), AccountId([7; 20]));
    let at = |turn| engine_core::turns::boundary(turn).unwrap();
    // The copy: the skipped member's `TurnTaken`, then the skip's member's commands in the same turn, no mirror.
    let mut takings = crate::log_check::Takings::default();
    takings.command(10, &[Event::TurnTaken { turn, candidate: skipped, release: B256::repeat_byte(1) }]);
    takings.stamped(10, at(turn));
    takings.command(30, &[]);
    takings.stamped(30, at(turn) + 60_000);
    let own: std::collections::BTreeSet<AccountId> = [member].into();
    let sealed = || Some([key].into_iter().collect::<std::collections::BTreeSet<_>>());
    let by_key = |_| Some(key);
    let (dir, release) =
        (scratch_dir("orphans-skip-taken"), Release { launch_digest: [0x5e; 48], config_sha256: [0xc1; 32] });
    let sealer = MockSealer { launch_digest: release.launch_digest };
    let seal = |generation| {
        KeyStore::create(&dir, &sealer, release.config_sha256, generation, KeySet::generate().unwrap()).unwrap()
    };
    let decide = || {
        let skipped = || skip_taken::newest(&dir, &release);
        owns(Some(key), taken(&takings, 30), Some(&own), by_key, skipped, sealed)
    };
    assert!(!decide(), "with no record, the skipped member's turn");
    skip_taken::write(&dir, &release, 7, skip_taken::SkipTaken { turn, key }).unwrap();
    seal(7);
    assert!(decide(), "the record of the skip keeps the tail");
    // A record of an earlier turn, or of another key, keeps nothing.
    skip_taken::write(&dir, &release, 7, skip_taken::SkipTaken { turn: turn - 1, key }).unwrap();
    assert!(!decide(), "a record of an earlier turn");
    skip_taken::write(&dir, &release, 7, skip_taken::SkipTaken { turn, key: AccountId([8; 20]) }).unwrap();
    assert!(!decide(), "a record of another key");
    // A record beneath a later holding's keys keeps nothing.
    skip_taken::write(&dir, &release, 7, skip_taken::SkipTaken { turn, key }).unwrap();
    seal(9);
    assert!(!decide(), "a record of an earlier generation");
}

/// The key that sealed a command is read from the copy's segment holding it; a command the copy lacks has none.
#[tokio::test]
async fn the_sealer_of_a_command_is_read_from_its_segment() {
    let dir = scratch_dir("orphans-sealer-at");
    let node = TestSequencer::start(&dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let key = AccountId(EnclaveKey::test_key().address());
    let last = crate::test_support::log_entries(&dir).into_iter().rev().find_map(|entry| match entry {
        crate::log::LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    let last = last.expect("a command");
    assert_eq!(sealer_at(&dir, 0), Some(key), "the first command");
    assert_eq!(sealer_at(&dir, last), Some(key), "the last command");
    assert_eq!(sealer_at(&dir, last + 1), None, "a command the copy lacks");
}
