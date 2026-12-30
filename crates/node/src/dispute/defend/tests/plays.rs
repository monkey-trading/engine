//! The defender's tasks: each game's play and each reserved defence's opening a task of its own, and the key signing
//! only the digest the node's own terms give.

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256};

use super::{DEPLOYMENT, RELAYER, defender, poll};
use crate::dispute::contract::{GameHead, stage};
use crate::dispute::defend::reserved_digest;

/// Sets up `count` challenges whose reserved games, each the relayer's, wait on a challenger whose move came due.
fn late_challengers(chain: &super::Chain, count: u64) {
    let mut game = chain.0.lock().unwrap();
    let late = GameHead {
        defender: RELAYER,
        stage: stage::COMMANDS,
        challengerToMove: true,
        due: 1_000,
        ..Default::default()
    };
    game.count = count;
    game.head = late.clone();
    for id in 2..=count {
        game.heads.insert(id * 4, late.clone());
    }
}

/// Each defence plays as a task of its own: one stuck in a slow read holds neither another, which times out its late
/// challenger at once, nor the next poll, which starts no second play of the game still in flight.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_defence_plays_as_a_task_of_its_own() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 2);
    let slow = Arc::new(tokio::sync::Notify::new());
    chain.0.lock().unwrap().slow = Some((4, slow.clone()));
    let polled = tokio::time::timeout(Duration::from_secs(5), defender.poll()).await;
    polled.expect("a poll waits for no play").unwrap();
    let sends = defender.shared.sends.clone();
    let timeouts = || sends.sends.timeouts.lock().unwrap().clone();
    let moved = tokio::time::timeout(Duration::from_secs(5), async {
        while !timeouts().contains(&8) {
            sends.sends.moved.notified().await;
        }
    });
    moved.await.expect("the second game moved");
    assert_eq!(timeouts(), [8], "the second game moved while the first's play waits");
    let polled = tokio::time::timeout(Duration::from_secs(5), defender.poll()).await;
    polled.expect("a poll waits for no play").unwrap();
    assert!(defender.plays.flying(1), "the first game still plays, once");
    slow.notify_one();
    defender.settle_plays().await;
    assert!(timeouts().contains(&4), "the first game moved once its read returned: {:?}", timeouts());
}

/// Four challenges' defences, playing side by side beside the settling pass, each send their move, and the relayer's
/// submissions never overlap: three of the four readers play at the first poll, the fourth game at the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_concurrent_defences_each_move_and_submit_one_at_a_time() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 4);
    for _ in 0..2 {
        defender.poll().await.unwrap();
        defender.settle_plays().await;
    }
    let mut timeouts = defender.shared.sends.sends.timeouts.lock().unwrap().clone();
    timeouts.sort_unstable();
    timeouts.dedup();
    assert_eq!(timeouts, [4, 8, 12, 16], "every first move sent");
}

/// A reserved defence a poll opens plays in that poll, as a task of its own reading the game afresh: its late
/// challenger is timed out with no second poll.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_defence_opened_in_a_poll_plays_in_it() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 1);
    chain.0.lock().unwrap().head.defender = alloy::primitives::Address::ZERO;
    defender.poll().await.unwrap();
    defender.settle_plays().await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "opened");
    assert_eq!(*defender.shared.sends.sends.timeouts.lock().unwrap(), [4], "and played");
}

/// More games than readers each get their turn: four challenges whose challengers have yet to answer take every reader
/// each poll they play, and the fifth, whose challenger is late, still plays and times it out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_games_than_readers_each_get_a_turn() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 5);
    {
        let mut game = chain.0.lock().unwrap();
        let waiting = GameHead { due: 1_000_000, ..game.head.clone() };
        game.head = waiting.clone();
        for id in 2..=4 {
            game.heads.insert(id * 4, waiting.clone());
        }
    }
    for _ in 0..3 {
        defender.poll().await.unwrap();
        defender.settle_plays().await;
    }
    assert_eq!(*defender.shared.sends.sends.timeouts.lock().unwrap(), [20], "the fifth game moved");
}

/// An opening is a task of its own: one stuck reading the game holds neither the next poll nor another game, whose
/// late challenger is timed out at once, and it plays the game it opened once its read returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opening_holds_neither_a_poll_nor_another_game() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 2);
    let slow = Arc::new(tokio::sync::Notify::new());
    {
        let mut game = chain.0.lock().unwrap();
        game.head.defender = Address::ZERO;
        game.slow = Some((4, slow.clone()));
    }
    let polled = tokio::time::timeout(Duration::from_secs(5), defender.poll()).await;
    polled.expect("a poll waits for no opening").unwrap();
    let sends = defender.shared.sends.clone();
    let timeouts = || sends.sends.timeouts.lock().unwrap().clone();
    let moved = tokio::time::timeout(Duration::from_secs(5), async {
        while !timeouts().contains(&8) {
            sends.sends.moved.notified().await;
        }
    });
    moved.await.expect("the other game moved while the opening waits");
    let polled = tokio::time::timeout(Duration::from_secs(5), defender.poll()).await;
    polled.expect("a poll waits for no opening").unwrap();
    assert!(defender.plays.flying(1), "the opening still in flight, once");
    chain.0.lock().unwrap().slow = None;
    slow.notify_one();
    defender.settle_plays().await;
    assert_eq!(chain.0.lock().unwrap().head.defender, RELAYER, "opened");
    assert!(timeouts().contains(&4), "and played once it opened: {:?}", timeouts());
}

/// The key signs only the reserved digest the node's own terms give: a game that gives another is refused and paged.
#[tokio::test]
async fn a_reserved_digest_other_than_the_terms_give_is_not_signed() {
    let (mut defender, chain, _key) = defender(0, false);
    chain.0.lock().unwrap().digest = Some(B256::repeat_byte(0x5d));
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.sent.lock().unwrap(), 0, "nothing signed or sent");
    assert!(defender.watched.failed.contains(&1), "replay_defence_failed");
}

/// The reserved digest packs the domain, the chain id, the vault, the game, the challenge and the defender as
/// `ReplayDispute.reservedDigest` does: `cast keccak $(cast abi-encode --packed
/// "f(string,uint64,address,address,uint256,address)" engine.replay-defence.v1 31337 0x01… 0x0a… 7 0x0b…)`.
#[test]
fn the_reserved_digest_is_the_games() {
    let want: B256 = "0x6532f2bdb658b147e6708f442b33c88fda472768b3a44c881bbab3b7ca6ac019".parse().unwrap();
    assert_eq!(reserved_digest(&DEPLOYMENT, 7, RELAYER), want);
}

/// The settling pass starts before the plays, so plays that fill every reader never keep it from closing the challenges
/// of a checkpoint another dispute struck: five games waiting on their challengers, four readers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plays_that_fill_every_reader_never_keep_a_struck_checkpoints_challenges_open() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 5);
    {
        let mut game = chain.0.lock().unwrap();
        let waiting = GameHead { due: 1_000_000, ..game.head.clone() };
        game.head = waiting.clone();
        for id in 2..=5 {
            game.heads.insert(id * 4, waiting.clone());
        }
        game.struck = true;
    }
    poll(&mut defender).await;
    let closes = defender.shared.sends.sends.closes.lock().unwrap().clone();
    assert_eq!(closes, [1, 2, 3, 4, 5], "every challenge closed in the first poll");
}

/// The settling pass is a task of its own: one stuck reading the store holds neither the next poll nor a game, whose
/// late challenger is timed out at once, and it closes the struck checkpoint's challenge once its read returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settling_pass_holds_neither_a_poll_nor_a_game() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 1);
    let slow = Arc::new(tokio::sync::Notify::new());
    {
        let mut game = chain.0.lock().unwrap();
        game.struck = true;
        game.slow = Some((0, slow.clone()));
    }
    let polled = tokio::time::timeout(Duration::from_secs(5), defender.poll()).await;
    polled.expect("a poll waits for no settling").unwrap();
    let sends = defender.shared.sends.clone();
    let moved = tokio::time::timeout(Duration::from_secs(5), async {
        while !sends.sends.timeouts.lock().unwrap().contains(&4) {
            sends.sends.moved.notified().await;
        }
    });
    moved.await.expect("the game moved while the settling pass waits");
    let polled = tokio::time::timeout(Duration::from_secs(5), defender.poll()).await;
    polled.expect("a poll waits for no settling").unwrap();
    assert!(defender.plays.flying(crate::dispute::defend::plays::SETTLING), "the pass still in flight, once");
    chain.0.lock().unwrap().slow = None;
    slow.notify_one();
    defender.settle_plays().await;
    assert_eq!(*sends.sends.closes.lock().unwrap(), [1], "and closed the struck checkpoint's challenge");
}

/// A reserved slot left empty past the first move's time opens no more: empty slots, as many as the readers, take no
/// reader from the settling pass nor from a game still playing, whose late challenger is timed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserved_slots_past_the_first_move_take_no_reader() {
    let (mut defender, chain, _key) = defender(0, false);
    late_challengers(&chain, 5);
    {
        let mut game = chain.0.lock().unwrap();
        game.head.defender = Address::ZERO;
        for id in 3..=5 {
            game.heads.insert(id * 4, GameHead::default());
        }
        game.time = 1_000 + DEPLOYMENT.move_time;
        game.struck = true;
    }
    poll(&mut defender).await;
    let relayer = &defender.shared.sends.sends;
    assert_eq!(*relayer.sent.lock().unwrap(), 0, "no defence opened past the first move's time");
    assert_eq!(*relayer.closes.lock().unwrap(), [1, 2, 3, 4, 5], "every challenge closed");
    assert!(relayer.timeouts.lock().unwrap().contains(&8), "and the held game played");
}

/// Sixteen challenges at once, on a chain that lands each transaction two minutes after it is sent. One poll opens every
/// reserved defence. Each is submitted in turn, and all land together rather than one after another.
#[tokio::test(start_paused = true)]
async fn sixteen_reserved_defences_land_together_on_a_slow_chain() {
    let (mut defender, chain, _key) = super::defender_reading(0, false, 16);
    chain.0.lock().unwrap().count = 16;
    *defender.shared.sends.sends.lands_after.lock().unwrap() = Duration::from_secs(120);
    let start = tokio::time::Instant::now();
    poll(&mut defender).await;
    assert_eq!(*defender.shared.sends.sends.sent.lock().unwrap(), 16, "every reserved defence opened");
    let took = start.elapsed();
    assert!(took < Duration::from_secs(180), "in about the time one transaction takes: {took:?}");
}

/// Challenges opened at different times. Once a first opening submits, the openings waiting go earliest deadline first.
/// Each challenge's deadline is the end of its first move's time.
#[tokio::test(start_paused = true)]
async fn openings_waiting_to_submit_go_earliest_deadline_first() {
    let (mut defender, chain, _key) = super::defender_reading(0, false, 4);
    {
        let mut game = chain.0.lock().unwrap();
        game.count = 4;
        // Deadlines 1,600, 1,500, 1,560 and 1,520: opened at 1,000, 900, 960 and 920, each with 600 seconds to move.
        game.opened = [(2, 900), (3, 960), (4, 920)].into();
    }
    let sends = defender.shared.sends.clone();
    sends.sends.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    defender.poll().await.unwrap();
    // On paused time the sleep ends only once every opening's task is idle: each waits for its turn behind the first,
    // which waits for its permit.
    tokio::time::sleep(Duration::from_millis(200)).await;
    sends.sends.held.add_permits(4);
    defender.settle_plays().await;
    let openings = sends.sends.openings.lock().unwrap().clone();
    assert_eq!(openings.len(), 4, "every reserved defence opened");
    let deadline = |id: u64| match id {
        2 => 1_500,
        4 => 1_520,
        3 => 1_560,
        _ => 1_600,
    };
    let after_first: Vec<u64> = openings[1..].iter().map(|id| deadline(*id)).collect();
    assert!(after_first.is_sorted(), "after the first, earliest deadline first: {openings:?}");
}
