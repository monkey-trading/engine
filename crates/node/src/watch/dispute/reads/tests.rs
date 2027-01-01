use alloy::primitives::{Address, B256, U256};

use super::{
    Challenge, Due, challenge_from, defends_in_time, due, ended, keeps_reopening, open_slots_taken, read_settles,
    send_challenge, send_defence, stands_by,
};
use crate::dispute::chain::WHENEVER;
use crate::dispute::claims::CommandClaim;
use crate::dispute::contract::{ChallengeState, GameClaim};
use crate::dispute::fake::BondChain;
use crate::watch::dispute::Known;

fn claim(root: u8, prefix: u8) -> GameClaim {
    GameClaim { root: B256::repeat_byte(root), second: B256::repeat_byte(prefix) }
}

fn command(root: u8, prefix: u8) -> CommandClaim {
    CommandClaim { root: B256::repeat_byte(root), prefix: B256::repeat_byte(prefix), logged: B256::repeat_byte(prefix) }
}

/// A posting is challenged once: again only once a read at or past the block its challenge landed in finds none, as a
/// reorganisation took it.
#[test]
fn a_posting_is_challenged_again_only_once_a_read_past_its_challenge_finds_none() {
    assert_eq!(due(None, 5), Due::Yes);
    assert_eq!(due(Some(Known::Read(3)), 5), Due::No);
    assert_eq!(due(Some(Known::Done), 5), Due::No);
    assert_eq!(due(Some(Known::Landed(10)), 9), Due::No, "a read before the landing says nothing of it");
    assert_eq!(due(Some(Known::Landed(10)), 10), Due::Again);
}

/// A checkpoint whose parent the copy does not reach waits: the game takes the parent as agreed, so the watcher could
/// play no move of the game it opened, and its bond would go to the defender's timeout.
#[test]
fn a_checkpoint_over_a_parent_the_copy_does_not_reach_waits_for_the_parents_challenge() {
    let origin = claim(1, 2);
    assert_eq!(
        challenge_from((claim(1, 2), command(9, 9)), (origin.clone(), B256::repeat_byte(8))),
        Challenge::Open(claim(9, 9))
    );
    assert_eq!(challenge_from((claim(7, 2), command(9, 9)), (origin.clone(), B256::repeat_byte(8))), Challenge::Wait);
    assert_eq!(challenge_from((claim(1, 7), command(9, 9)), (origin.clone(), B256::repeat_byte(8))), Challenge::Wait);
    assert_eq!(challenge_from((claim(1, 2), command(8, 9)), (origin, B256::repeat_byte(8))), Challenge::Reached);
}

/// A defence stands by the challenged checkpoint's root and prefix, from the origin: a root the copy reaches with a
/// prefix it does not, or from another origin, is not defended, as no move of the defence could be made.
#[test]
fn a_defence_stands_by_the_checkpoints_root_and_prefix_from_the_origin() {
    let challenge = ChallengeState {
        root: B256::repeat_byte(5),
        prefix: B256::repeat_byte(6),
        origin: claim(1, 2),
        ..Default::default()
    };
    assert!(stands_by([claim(1, 2), claim(5, 6)].into_iter(), &challenge));
    assert!(!stands_by([claim(1, 2), claim(5, 7)].into_iter(), &challenge), "the root alone");
    assert!(!stands_by([claim(1, 3), claim(5, 6)].into_iter(), &challenge), "another origin");
    assert!(!stands_by([claim(1, 2)].into_iter(), &challenge));
}

/// A defence opens only while half the first move is left, the time the watcher leaves itself for its first move.
#[test]
fn a_defence_opens_only_while_half_the_first_move_is_left() {
    assert!(defends_in_time(1_899, (1_000, 1_800)));
    assert!(!defends_in_time(1_900, (1_000, 1_800)));
}

/// A final challenge whose defence failed is read again, so the next poll tries the defence again.
#[test]
fn a_final_challenge_whose_defence_failed_is_read_again() {
    assert!(read_settles(true, false));
    assert!(!read_settles(true, true), "the failed defence is tried again");
    assert!(!read_settles(false, false));
}

/// A defence is tried only while an open slot is free; the reserved slot is not one.
#[test]
fn a_defence_is_tried_only_while_an_open_slot_is_free() {
    assert!(!open_slots_taken(0b0000));
    assert!(!open_slots_taken(0b0111), "slot 3 free");
    assert!(open_slots_taken(0b1110), "every open slot taken");
    assert!(open_slots_taken(0b1111));
}

/// A challenge has ended once struck, lost, inconclusive or closed; one open, or none at all at a block before it, has
/// not.
#[test]
fn a_challenge_has_ended_only_past_open() {
    assert!(!ended(0), "none at the block");
    assert!(!ended(crate::dispute::contract::OPEN));
    assert!((2..=5).all(ended));
}

/// A defence a reorganisation took is opened again at each poll after an attempt that failed, and let go once one
/// opens, the watcher makes none, or none can be made.
#[test]
fn a_taken_defence_is_opened_again_until_an_attempt_does_not_fail() {
    assert!(keeps_reopening(Some(&Err(anyhow::anyhow!("the send failed")))));
    assert!(!keeps_reopening(Some(&Ok(()))));
    assert!(!keeps_reopening(None));
}

/// The watcher's disputes, with no challenge read yet.
pub(in crate::watch::dispute) fn disputes() -> crate::watch::dispute::Disputes {
    let key = k256::ecdsa::SigningKey::from_slice(&[7; 32]).unwrap();
    let account = std::sync::Arc::new(crate::watch::availability::Account::from_key(key, 31_337));
    crate::watch::dispute::Disputes {
        account,
        contract: alloy::primitives::Address::repeat_byte(0x0a),
        defend: false,
        prover: None,
        deployment: None,
        cursor: Default::default(),
        challenged: Default::default(),
        waiting: Default::default(),
        challenge_failed: Default::default(),
        reopen: Default::default(),
        games: Default::default(),
        poll_failed: None,
        states_stalled: None,
        copy: std::path::PathBuf::from("/data/copy"),
        states: Default::default(),
        follower: None,
        followed: None,
        stop: crate::dispute::states::Stopper(Default::default()),
    }
}

/// A challenge whose send the watcher took as failed, as one that landed past its wait, is found standing at the next
/// read: it pages `watch_replay_challenged` once and ends `watch_replay_challenge_failed`.
#[test]
fn a_challenge_taken_as_failed_that_landed_pages_and_ends_its_failure() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let mut disputes = disputes();
    let posting = (9, 2, 1_000);
    disputes.challenge_failed.insert(posting);
    disputes.found_own(posting, 3, B256::repeat_byte(0xaa));
    disputes.found_own(posting, 3, B256::repeat_byte(0xaa));
    assert!(disputes.challenge_failed.is_empty(), "the failure ended");
    assert_eq!(disputes.challenged.get(&posting), Some(&Known::Read(3)));
    let mut seen = Vec::new();
    while let Ok(line) = alerts.try_recv() {
        seen.extend(line.get("alert").cloned());
    }
    assert_eq!(seen, ["watch_replay_challenged"], "paged once");
}

/// A challenge of the watcher's own read again, as at each poll or after a restart, pages nothing.
#[test]
fn an_own_challenge_read_again_pages_nothing() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let mut disputes = disputes();
    disputes.found_own((9, 2, 1_000), 3, B256::repeat_byte(0xaa));
    assert!(alerts.try_recv().is_err(), "no alert");
}

/// A failed challenge's Warning ends once the judge no longer finds its posting differing, as after a strike or a
/// reorganisation took it: another posting's stays.
#[test]
fn a_failed_challenge_of_a_posting_that_no_longer_differs_ends_its_warning() {
    let mut disputes = disputes();
    disputes.challenge_failed.insert((9, 2, 1_000));
    disputes.challenge_failed.insert((12, 2, 1_100));
    disputes.end_failures_not_in(&[(12, B256::repeat_byte(0xbb))]);
    assert_eq!(disputes.challenge_failed.iter().copied().collect::<Vec<_>>(), [(12, 2, 1_100)]);
}

/// A reader whose three providers refuse every connection.
pub(in crate::watch::dispute) fn unreachable_reader() -> crate::custody::WatchReader {
    let mut cfg = crate::config::NodeConfig::load(std::path::Path::new(crate::test_support::ANVIL_CONFIG)).unwrap();
    let evm = cfg.custody.evm.as_mut().expect("EVM custody");
    evm.providers = (0..3)
        .map(|index| toml::from_str(&format!("name = 'p{index}'\nrpc_url = 'http://127.0.0.1:9'")).unwrap())
        .collect();
    crate::custody::WatchReader::connect(&cfg.custody, alloy::primitives::Address::repeat_byte(0x10)).unwrap()
}

/// The dispute check fails while the last poll failed, as when no provider answers. It also fails while the states
/// cannot follow the copy, while a challenge of a false checkpoint has failed, and while a game's move has failed.
#[tokio::test]
async fn a_failed_poll_challenge_or_move_fails_the_dispute_check() {
    let mut disputes = disputes();
    assert_eq!(disputes.failing(), None, "nothing has failed");
    let at = crate::custody::BlockRef { number: 20, hash: B256::repeat_byte(1) };
    disputes.play(&unreachable_reader(), (at, 0, None), &[], None).await;
    let why = disputes.failing().expect("the poll failed");
    assert!(why.starts_with("the last poll failed: "), "{why}");

    disputes.poll_failed = None;
    disputes.states_stalled = Some("the replay dispute's states cannot follow the copy".into());
    assert_eq!(disputes.failing().as_deref(), Some("the replay dispute's states cannot follow the copy"));
    disputes.states_stalled = None;
    disputes.challenge_failed.insert((9, 2, 1_000));
    let why = disputes.failing().expect("a challenge failed");
    assert!(why.contains("found false failed"), "{why}");

    disputes.challenge_failed.clear();
    let missed = crate::dispute::play::Played::Missed("defence");
    assert!(matches!(disputes.games.moves.record(7, &missed), crate::dispute::alerts::Alert::Raise(_)));
    assert_eq!(disputes.failing().as_deref(), Some("the move of a replay dispute game failed (1 in all)"));
}

/// A poll plays from the follower's copy while it follows, and once following stops, as at an entry the replay refuses,
/// from the last one seen, the copy it opened with before any.
#[test]
fn a_poll_plays_from_the_followers_copy_or_else_the_last_one_seen() {
    let mut disputes = disputes();
    let opened = std::path::PathBuf::from("/data/copy");
    assert_eq!(disputes.copy_for(None), opened, "the copy it opened with, before any follower");
    let copy = std::path::PathBuf::from("/copy");
    assert_eq!(disputes.copy_for(Some(copy.clone())), copy);
    assert_eq!(disputes.copy_for(None), copy, "following stopped: the last copy");
}

/// The disputes open with the opened follower's copy, else the directory `Following::open` keeps the copy in, so a run
/// whose follower stops before its first poll still plays the games it holds.
#[test]
fn the_disputes_open_with_the_copys_directory_when_no_follower_runs() {
    let data = std::path::Path::new("/data");
    assert_eq!(super::super::opening_copy(None, data), data.join(crate::watch::COPY_DIR));
    assert_eq!(data.join(crate::watch::COPY_DIR), std::path::PathBuf::from("/data/copy"));
    let followed = std::path::PathBuf::from("/follower");
    assert_eq!(super::super::opening_copy(Some(followed.clone()), data), followed);
}

/// A challenge and an open defence each set `maxBond` to the replay bond that `reads` returns. The bond is read from
/// the escrow that the game identifies. The watcher approves the game for any amount, so `maxBond` is the only limit
/// on what each call pays.
#[tokio::test]
async fn a_challenge_and_a_defence_send_the_replay_bond_read_as_their_maximum() {
    use crate::dispute::contract::{challengeCall, defendCall};
    use alloy::sol_types::SolCall;
    let (game, escrow) = (Address::repeat_byte(0xaa), Address::repeat_byte(0xe5));
    let replay = U256::from(25_000_000_000u64);
    let chain = BondChain::new(game, escrow, [U256::from(5_000_000_000u64), U256::from(1), replay]);
    assert_eq!(send_challenge((&chain, &chain), game, (40, 2, 1_000), claim(9, 9)).await.unwrap(), 2);
    let challenge = ChallengeState { seq: 40, epoch: 2, postedAt: 1_000, ..Default::default() };
    assert_eq!(send_defence((&chain, &chain), game, 7, &challenge).await.unwrap(), 2);
    let sent = chain.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "two calls");
    assert!(sent.iter().all(|&(to, _, due)| (to, due) == (game, WHENEVER)), "each to the game, at any time");
    let call = challengeCall::abi_decode(&sent[0].1).unwrap();
    assert_eq!((call.seq, call.epoch, call.postedAt, call.claim), (40, 2, 1_000, claim(9, 9)));
    assert_eq!(call.maxBond, replay, "the challenge's maximum is the replay bond read");
    let call = defendCall::abi_decode(&sent[1].1).unwrap();
    assert_eq!((call.id, call.seq, call.epoch, call.postedAt), (U256::from(7), 40, 2, 1_000));
    assert_eq!(call.maxBond, replay, "the defence's maximum is the replay bond read");
    let read = [(game, "escrow()"), (escrow, "bondOf(uint8)")];
    assert_eq!(*chain.read.lock().unwrap(), [read, read].concat(), "each reads the game's escrow, then its bond");
}
