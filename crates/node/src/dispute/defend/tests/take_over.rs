//! The defender's take-over of a reserved defence that another holder of the key opened and stopped playing.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, U256};
use alloy::sol_types::SolCall;

use super::{DEPLOYMENT, MOVE_TIME, RELAYER, Reader, defender, poll};
use crate::dispute::contract::{GameHead, OPEN, stage, timeoutCall};
use crate::dispute::defend::plays::after::{READS_AFTER_TAKE_OVER, read_after};
use crate::dispute::defend::plays::computed::{self, Computed};
use crate::dispute::defend::stall::move_of;
use crate::dispute::defend::stall::stalled;
use crate::dispute::defend::take_over_digest;
use crate::dispute::play::Played;

/// The relayer of the member that opened the reserved defence, whose process stopped.
const OPENER: Address = Address::repeat_byte(0x0c);

/// A reserved defence whose opener leaves its move unmade is left alone for half the move's time, then taken over
/// under the key and played from the relayer.
#[tokio::test]
async fn a_reserved_defence_left_unmade_is_taken_over() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
    }
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, OPENER, "the opener has half the move's time");
    assert!(defender.shared.sends.sends.takeovers.lock().unwrap().is_empty());

    chain.0.lock().unwrap().time += MOVE_TIME / 2;
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.takeovers.lock().unwrap(), [4], "challenge 1's reserved game");
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "the relayer defends");
    assert_eq!(defender.watched.open.get(&1), Some(&Some(2)), "held, landed in the block after the read");
    assert!(!defender.watched.failed.contains(&1), "no replay_defence_failed");
}

/// A run that takes the key only after the challenge's first move still finds the defence and takes it over once its
/// holder stalls: every open challenge stays watched until it ends.
#[tokio::test]
async fn a_key_taken_after_the_first_move_takes_a_stalled_defence_over() {
    let (mut defender, chain, slot) = defender(0, false);
    let key = slot.send_replace(None);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
    }
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&None), "watched with no key");
    {
        let mut game = chain.0.lock().unwrap();
        game.time += MOVE_TIME + 60;
        game.head.due = game.time + MOVE_TIME / 2;
    }
    slot.send_replace(key);
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.takeovers.lock().unwrap(), [4], "taken over past the first move");
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER);
}

/// A holder whose move lands before the take-over keeps its defence. The take-over the game refuses for it pages
/// nothing, and the next poll leaves the defence to that holder.
#[tokio::test]
async fn a_take_over_the_holders_move_beat_pages_nothing() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.holder_moves_first = true;
    }
    poll(&mut defender).await;
    assert!(!defender.watched.failed.contains(&1), "no replay_defence_failed");
    assert_eq!(chain.0.lock().unwrap().head.defender, OPENER, "the holder keeps it");
    poll(&mut defender).await;
    assert!(defender.shared.sends.sends.takeovers.lock().unwrap().is_empty(), "nothing taken over");
    assert_eq!(*defender.shared.sends.sends.takeover_attempts.lock().unwrap(), 1, "no second attempt");
}

/// A take-over that landed stands when every read after it fails. It pages nothing, and the defence is held from the
/// take-over's block.
#[tokio::test(start_paused = true)]
async fn a_landed_take_over_stands_when_every_read_after_it_fails() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.failing_held_reads = READS_AFTER_TAKE_OVER;
    }
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.takeovers.lock().unwrap(), [4], "taken over");
    assert_eq!(chain.0.lock().unwrap().failing_held_reads, 0, "every read after it failed");
    assert!(!defender.watched.failed.contains(&1), "no replay_defence_failed");
    assert_eq!(defender.watched.open.get(&1), Some(&Some(2)), "held, landed in the block after the read");
}

/// After a landed take-over, the game is read again while a read fails, and while the agreed block trails the
/// take-over's receipt. The reads stop once one shows the relayer holding the defence, or after
/// `READS_AFTER_TAKE_OVER` reads. After a refused take-over, the game is read once.
#[tokio::test(start_paused = true)]
async fn the_read_after_a_landed_take_over_waits_for_the_take_over_to_show() {
    let (_defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: RELAYER, stage: stage::COMMANDS, due, ..Default::default() };
        game.trailing = (2, OPENER);
        game.failing_held_reads = 3;
    }
    let reader = Reader::new(&chain, true);
    let landed = (Some(2), RELAYER);
    let (number, _, state) = read_after(&reader, (DEPLOYMENT.game, 4), landed).await.unwrap();
    assert_eq!((number, state.defender), (1, RELAYER), "the take-over shows at the sixth read");
    let left = {
        let game = chain.0.lock().unwrap();
        (game.failing_held_reads, game.trailing.0)
    };
    assert_eq!(left, (0, 0), "three failed reads and two trailing ones");
    chain.0.lock().unwrap().trailing = (READS_AFTER_TAKE_OVER + 5, OPENER);
    let (_, _, state) = read_after(&reader, (DEPLOYMENT.game, 4), landed).await.unwrap();
    assert_eq!(state.defender, OPENER, "the last read is returned");
    assert_eq!(chain.0.lock().unwrap().trailing.0, 5, "after `READS_AFTER_TAKE_OVER` reads");
    let (_, _, state) = read_after(&reader, (DEPLOYMENT.game, 4), (None, RELAYER)).await.unwrap();
    assert_eq!(state.defender, OPENER, "a refused take-over's read");
    assert_eq!(chain.0.lock().unwrap().trailing.0, 4, "is made once");
}

/// The game refuses a take-over when the relayer already holds the defence, as it does when another process that sends
/// from the same relayer took the defence first. Such a take-over counts as held from the block that read it, and
/// pages nothing.
#[tokio::test]
async fn a_take_over_refused_because_the_relayer_holds_the_defence_counts_as_held() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.another_takes_over = true;
    }
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.takeover_attempts.lock().unwrap(), 1, "one take-over, refused");
    assert!(!defender.watched.failed.contains(&1), "no replay_defence_failed");
    assert_eq!(defender.watched.open.get(&1), Some(&Some(1)), "held, at the block that read it");
}

/// A take-over the game refuses once the move's time has run out, with the move still unmade, is a failure: the
/// defence is lost, and `replay_defence_failed` stays.
#[tokio::test]
async fn a_take_over_refused_past_the_moves_due_is_alerted() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.takes_over_late = true;
    }
    poll(&mut defender).await;
    assert!(defender.watched.failed.contains(&1), "replay_defence_failed");
    assert_eq!(defender.watched.open.get(&1), Some(&None), "no defence landed");
    poll(&mut defender).await;
    assert!(defender.watched.failed.contains(&1), "still raised past the move's due");
}

/// A take-over refused when the game has ended with the defence lost is a failure, and its alert stays.
#[tokio::test]
async fn a_take_over_refused_in_a_game_the_defence_lost_is_alerted() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.takes_over_late = true;
        game.ends_lost = true;
    }
    poll(&mut defender).await;
    assert!(defender.watched.failed.contains(&1), "replay_defence_failed");
    poll(&mut defender).await;
    assert!(defender.watched.failed.contains(&1), "still raised once the game is over");
}

/// A challenge watched while open stays watched when the latest block shows it ended but the final block does not. A
/// reorganisation that reopens it after its first move therefore leaves a stalled defence for a run that takes the key.
#[tokio::test]
async fn a_watched_challenge_stays_watched_until_a_final_block_ends_it() {
    let (mut defender, chain, slot) = defender(0, false);
    let key = slot.send_replace(None);
    poll(&mut defender).await;
    assert_eq!(defender.watched.open.get(&1), Some(&None), "watched with no key");
    {
        let mut game = chain.0.lock().unwrap();
        (game.status, game.final_status) = (3, Some(OPEN));
        game.time += MOVE_TIME + 60;
    }
    poll(&mut defender).await;
    assert!(defender.watched.open.contains_key(&1), "kept while no final block holds it ended");
    {
        let mut game = chain.0.lock().unwrap();
        game.status = OPEN;
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
    }
    slot.send_replace(key);
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.takeovers.lock().unwrap(), [4], "the reopened defence is taken over");
}

/// A move whose defence has changed hands once is not taken over again, and pages nothing, though its new holder
/// stalls in turn.
#[tokio::test]
async fn a_move_that_changed_hands_is_not_taken_over_again() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.taken_over_at = due;
    }
    poll(&mut defender).await;
    assert!(defender.shared.sends.sends.takeovers.lock().unwrap().is_empty(), "nothing taken over");
    assert!(!defender.watched.failed.contains(&1), "no replay_defence_failed");
    assert_eq!(chain.0.lock().unwrap().head.defender, OPENER);
}

/// A take-over digest the game gives that is not the one the node's terms give is not signed, and pages
/// `replay_defence_failed`.
#[tokio::test]
async fn a_take_over_digest_the_terms_do_not_give_is_not_signed() {
    let (mut defender, chain, _key) = defender(0, false);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::COMMANDS, due, ..Default::default() };
        game.digest = Some(B256::repeat_byte(0x99));
    }
    poll(&mut defender).await;
    assert!(defender.shared.sends.sends.takeovers.lock().unwrap().is_empty(), "nothing sent");
    assert!(defender.watched.failed.contains(&1), "replay_defence_failed");
}

/// A take-over the chain refuses is tried again at the next poll, under `replay_defence_failed` until it lands.
#[tokio::test]
async fn a_refused_take_over_is_tried_again_and_alerted_until_it_lands() {
    let (mut defender, chain, _key) = defender(0, true);
    {
        let mut game = chain.0.lock().unwrap();
        let due = game.time + MOVE_TIME / 2;
        game.head = GameHead { defender: OPENER, stage: stage::STEPS, due, ..Default::default() };
    }
    poll(&mut defender).await;
    assert!(defender.watched.failed.contains(&1), "replay_defence_failed");
    *defender.shared.sends.sends.refusing.lock().unwrap() = false;
    poll(&mut defender).await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER);
    assert!(!defender.watched.failed.contains(&1), "resolved once it lands");
}

/// A move computed before the take-over is sent only while the game still owes it: from the same defender, in the
/// same stage, range and due, with the due still ahead. A game that moved on to a later move does not take it.
#[test]
fn a_computed_move_is_sent_only_in_the_move_it_was_computed_for() {
    let stalled =
        GameHead { defender: OPENER, stage: stage::COMMANDS, lo: 0, hi: 160, due: 2_000, ..Default::default() };
    let at = (move_of(&stalled), stalled.due);
    assert!(computed::still_owed(at, &stalled, OPENER, 1_999));
    assert!(!computed::still_owed(at, &stalled, OPENER, 2_000), "due");
    assert!(!computed::still_owed(at, &stalled, RELAYER, 1_000), "another defender");
    let later = GameHead { lo: 10, hi: 20, due: 2_500, ..stalled };
    assert!(!computed::still_owed(at, &later, OPENER, 1_000), "a later round");
    let lists = GameHead { stage: stage::LISTS, ..stalled };
    assert!(!computed::still_owed(at, &lists, OPENER, 1_000), "another stage");
}

/// A computed move's calls go from the relayer in order once the take-over lands, and the block the last landed in is
/// the game's, so the next play waits for a read at or past it.
#[tokio::test]
async fn a_computed_move_is_sent_and_recorded() {
    let (defender, _chain, _key) = defender(0, false);
    let call = |game: u64| timeoutCall { game: U256::from(game) }.abi_encode();
    let moved = Computed::new("the claims", vec![(DEPLOYMENT.game, call(4), 2_000), (DEPLOYMENT.game, call(8), 2_000)]);
    let mut landed = BTreeMap::new();
    let played = computed::send(&defender.shared.sends, moved, (4, &mut landed)).await.unwrap();
    assert_eq!(*defender.shared.sends.sends.timeouts.lock().unwrap(), [4, 8], "in order");
    assert_eq!(landed.get(&4), Some(&2), "landed in the block after the read");
    assert!(matches!(played, Played::Moved("the claims", 2)), "{played:?}");
}

/// A defender owes a move in a dissection's and an opening's turn of its own, and a list it has not posted. It is
/// stalled once half the move's time has passed with the move still due, and never while the challenger moves, a
/// publication holds the game, or the game proves or has ended.
#[test]
fn a_defender_is_stalled_only_on_a_move_it_owes_past_half_its_time() {
    let at = |stage, due| GameHead { stage, due, ..Default::default() };
    let (now, half) = (1_000, MOVE_TIME / 2);
    for owed in [stage::COMMANDS, stage::OPENING, stage::STEPS, stage::LISTS] {
        assert!(stalled(&at(owed, now + half), now, MOVE_TIME), "stage {owed} at half the move's time");
        assert!(!stalled(&at(owed, now + half + 1), now, MOVE_TIME), "stage {owed} before it");
        assert!(!stalled(&at(owed, now), now, MOVE_TIME), "stage {owed} past due, which a timeout ends");
    }
    for unowed in [stage::PROVING, stage::OVER, 0] {
        assert!(!stalled(&at(unowed, now + 1), now, MOVE_TIME), "stage {unowed}");
    }
    let challengers = GameHead { challengerToMove: true, ..at(stage::COMMANDS, now + 1) };
    let suspended = GameHead { suspended: true, ..at(stage::STEPS, now + 1) };
    let listed = GameHead { defenderListed: true, ..at(stage::LISTS, now + 1) };
    for head in [challengers, suspended, listed] {
        assert!(!stalled(&head, now, MOVE_TIME), "{head:?}");
    }
}

/// The take-over digest is the EIP-712 digest `ReplayDispute.takeOverDigest` gives: `TakeOver(vault, game, from, to,
/// lastHandOver)` under the game's domain, `EngineReplayDispute` version 1. The vector comes from `cast keccak` over
/// `cast abi-encode` of the domain's and the struct's fields, then of `0x1901`, the separator and the struct hash.
#[test]
fn the_take_over_digest_is_the_games() {
    let want: B256 = "0x9047a878dcbadfab28c79ee599cfbf4ec5a1c52a48cce6e5c56c1d378726b513".parse().unwrap();
    assert_eq!(take_over_digest(&DEPLOYMENT, 4, (OPENER, RELAYER), 1_600), want);
}
