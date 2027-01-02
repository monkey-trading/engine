//! A false base: a daily snapshot, as the trading server's follower and games start from, whose engine the host
//! changed.

use std::path::Path;

use engine_core::protocol::ProtocolVersion;

use super::*;
use crate::daily_snapshots::{Job, Pending, Signing, publish_now};
use crate::log::{Checkpoint, Offset};
use crate::sequencer::replay::Carried;
use crate::snapshot::sealing::Encoding;

/// A daily snapshot whose replay misses the root of the first checkpoint past it is the false base: a follower that
/// checks roots refuses it, follows from an older base, and stores the honest state at that checkpoint.
#[test]
fn a_snapshot_that_misses_its_first_checkpoint_gives_way_to_an_older_base() {
    let (checkpoints, commands) = super::checkpoints();
    let (at, (next, root)) = snapshot_checkpoint(&checkpoints);
    let dir = false_snapshot("dispute-states-snapshot-wrong-root", at, |engine| {
        let next = engine["next_order_id"].as_u64().expect("the engine's next order id");
        engine["next_order_id"] = serde_json::json!(next + 1_000_000);
    });
    let log = LogClaims::new(&reference()).with_snapshots(Some(dir));
    assert_eq!(log.base(u64::MAX).3, at, "the follower starts from the snapshot");
    let states = Arc::new(States::new(usize::MAX));
    let mut follower = Follower::new(log, states.clone()).checking_roots();
    assert_eq!(follower.pass().unwrap(), commands);
    assert!(states.refused(at), "the false snapshot refused");
    assert_honest(&states, next, &root);
}

/// A daily snapshot the log's next command does not apply to is the false base, as one whose clock stands past the
/// command's stamp: the follower refuses it and follows from an older base, and a game's replay refuses it and
/// computes a whole replay's claims.
#[test]
fn a_snapshot_the_next_command_does_not_apply_to_gives_way_to_an_older_base() {
    let (checkpoints, commands) = super::checkpoints();
    let (at, (next, root)) = snapshot_checkpoint(&checkpoints);
    let ahead = |engine: &mut serde_json::Value| engine["now"] = serde_json::json!(i64::MAX / 2);
    let dir = false_snapshot("dispute-states-snapshot-unapplied", at, ahead);
    let states = Arc::new(States::new(usize::MAX));
    let log = LogClaims::new(&reference()).with_snapshots(Some(dir.clone()));
    let mut follower = Follower::new(log, states.clone()).checking_roots();
    assert_eq!(follower.pass().unwrap(), commands);
    assert!(states.refused(at), "the follower refused the snapshot");
    assert_honest(&states, next, &root);

    let states = Arc::new(States::new(usize::MAX));
    let game = LogClaims::new(&reference()).with_snapshots(Some(dir)).with_states(states.clone());
    let positions = [at + 1, next];
    let whole = LogClaims::new(&reference()).command_claims(&positions).unwrap();
    assert_eq!(game.command_claims(&positions).unwrap(), whole, "a whole replay's claims");
    assert!(states.refused(at), "the game refused the snapshot");
    let (mut honest, honest_prefix, _) = LogClaims::new(&reference()).before(next).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    let game = game.with_states(states.clone());
    let (mut engine, prefix, _) = game.before(next).unwrap();
    let state = (engine.state_root(), prefix);
    assert_eq!(state, (honest.state_root(), honest_prefix), "the state before the command");
    assert!(states.refused(at), "the replay to the command refused the snapshot");
}

/// A game's round whose replay from a false snapshot does not stand at the agreed claim refuses that snapshot when it
/// forgets the round, so the next round computes a whole replay's claims.
#[test]
fn a_failed_round_refuses_the_snapshot_it_started_from() {
    let (checkpoints, _) = super::checkpoints();
    let (at, (next, _)) = snapshot_checkpoint(&checkpoints);
    let dir = false_snapshot("dispute-states-snapshot-failed-round", at, |engine| {
        let next = engine["next_order_id"].as_u64().expect("the engine's next order id");
        engine["next_order_id"] = serde_json::json!(next + 1_000_000);
    });
    let states = Arc::new(States::new(usize::MAX));
    let game = LogClaims::new(&reference()).with_snapshots(Some(dir)).with_states(states.clone());
    let positions = [at + 1, next];
    let whole = LogClaims::new(&reference()).command_claims(&positions).unwrap();
    assert_ne!(game.command_claims(&positions).unwrap(), whole, "claims from the false snapshot");
    game.forget_round(&positions);
    assert!(states.refused(at), "the round refused the snapshot it started from");
    assert_eq!(game.command_claims(&positions).unwrap(), whole, "a whole replay's claims");
}

/// A follower whose first pass from a false base ends before the first checkpoint past it finds the base false on a
/// later pass, at that checkpoint.
#[test]
fn a_false_base_is_found_at_its_first_checkpoint_on_a_later_pass() {
    let (checkpoints, commands) = super::checkpoints();
    let (at, (next, root)) = snapshot_checkpoint(&checkpoints);
    let dir = false_snapshot("dispute-states-snapshot-later-pass", at, |engine| {
        let next = engine["next_order_id"].as_u64().expect("the engine's next order id");
        engine["next_order_id"] = serde_json::json!(next + 1_000_000);
    });
    let lines = super::lines();
    // The log up to the first command past the snapshot, which no checkpoint entry follows.
    let after_command = 1 + lines
        .iter()
        .position(|line| {
            matches!(log::parse_line(0, line.as_bytes()), Ok(Some(LogEntry::Command(c))) if c.sequenced.seq == at)
        })
        .expect("the command after the snapshot");
    let path = dir.join("log.jsonl");
    std::fs::write(&path, lines[..after_command].concat()).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    let log = LogClaims::new(&path).with_snapshots(Some(dir));
    let mut follower = Follower::new(log, states.clone()).checking_roots();
    assert_eq!(follower.pass().unwrap(), at + 1, "the first pass ends before the next checkpoint");
    assert!(!states.refused(at), "nothing checked yet");
    std::fs::write(&path, lines.concat()).unwrap();
    assert_eq!(follower.pass().unwrap(), commands);
    assert!(states.refused(at), "the false snapshot refused at its first checkpoint");
    assert_honest(&states, next, &root);
}

/// A daily snapshot past the end of a log, as one cut back below it, gives way to an older base for that start. The
/// snapshot is not refused, because the log may reach it later.
#[test]
fn a_snapshot_past_a_cut_log_gives_way_to_an_older_base() {
    let (checkpoints, _) = super::checkpoints();
    let (at, _) = snapshot_checkpoint(&checkpoints);
    let dir = false_snapshot("dispute-states-snapshot-past-the-log", at, |_| {});
    let lines = super::lines();
    // The log up to the command two before the snapshot's last.
    let end = lines
        .iter()
        .position(|line| {
            matches!(log::parse_line(0, line.as_bytes()), Ok(Some(LogEntry::Command(c))) if c.sequenced.seq == at - 2)
        })
        .expect("a command before the snapshot");
    let path = dir.join("log.jsonl");
    std::fs::write(&path, lines[..end].concat()).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    let mut follower = Follower::new(LogClaims::new(&path).with_snapshots(Some(dir)), states.clone()).checking_roots();
    assert_eq!(follower.pass().unwrap(), at - 2, "followed the cut log from an older base");
    assert!(!states.refused(at), "the snapshot past the log is not refused: the log may reach it later");
}

/// A pinned state is read as a state stored at its position. A read returns whichever of the pinned state and the
/// stored states is newest at or before the position asked for. The pinned state counts toward no budget, so a store
/// whose budget holds nothing keeps it. A clear of every state keeps it. Forgetting its position drops it, as a failed
/// round's check does, and so does a replay that rejects it as a base.
#[test]
fn a_pinned_state_is_kept_apart_from_the_budget_and_through_a_clear() {
    let states = States::new(0);
    states.pin(20, &Engine::new(), ([2; 32], [3; 32])).unwrap();
    assert!(states.before(19).is_none(), "no state before the pinned one");
    let pinned = states.before(u64::MAX).expect("the pinned state");
    assert_eq!((pinned.position, pinned.prefix, pinned.logged), (20, [2; 32], [3; 32]));
    assert_eq!(states.held(), (Vec::new(), 0), "outside the budget, which holds nothing");
    states.clear();
    assert_eq!(states.pinned(), Some(20), "a clear keeps it");
    states.forget(20);
    assert_eq!((states.pinned(), states.before(u64::MAX).map(|state| state.position)), (None, None), "forgotten");

    let states = States::new(usize::MAX);
    states.pin(20, &Engine::new(), ([2; 32], [2; 32])).unwrap();
    for position in [10, 30] {
        states.store(position, &Engine::new(), ([0; 32], [0; 32]), states.generation()).unwrap();
    }
    let read = |position| states.before(position).map(|state| state.position);
    assert_eq!((read(15), read(25), read(35)), (Some(10), Some(20), Some(30)), "the newest at or before each");
    states.refuse(20);
    assert_eq!((states.pinned(), read(25)), (None, Some(10)), "a refused base's pinned state goes");
}

/// A follower whose store pins the state at a checkpoint of the log starts its first pass there: it stores no state
/// before it, and reaches a whole replay's claims. Once the log is cut back under it, it starts again from the pinned
/// state, not from the log's first command.
#[test]
fn a_follower_starts_from_a_pinned_state_and_again_after_a_cut() {
    let (checkpoints, commands) = super::checkpoints();
    let (at, _) = snapshot_checkpoint(&checkpoints);
    let (engine, prefix, _) = LogClaims::new(&reference()).before(at).unwrap();
    let dir = crate::test_support::scratch_dir("dispute-states-pinned-cut");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    let lines = super::lines();
    std::fs::write(&path, lines.concat()).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    states.pin(at, &engine, (prefix.0, prefix.0)).unwrap();
    let mut follower = Follower::new(LogClaims::new(&path).with_states(states.clone()), states.clone());
    assert_eq!(follower.pass().unwrap(), commands);
    let (held, _) = states.held();
    assert!(held.iter().all(|&position| position > at), "no state stored before the pinned one: {held:?}");
    let whole = LogClaims::new(&path).command_claims(&[commands]).unwrap();
    let from_pinned = LogClaims::new(&path).with_states(states.clone());
    assert_eq!(from_pinned.command_claims(&[commands]).unwrap(), whole, "a whole replay's claims");

    // The log is cut back to the first command past the pinned state's: the follower forgets what it stored, and
    // follows the cut log from the pinned state, past no checkpoint before it.
    let end = 1 + lines
        .iter()
        .position(|line| {
            matches!(log::parse_line(0, line.as_bytes()), Ok(Some(LogEntry::Command(c))) if c.sequenced.seq == at)
        })
        .expect("the command past the pinned state");
    std::fs::write(&path, lines[..end].concat()).unwrap();
    assert_eq!(follower.pass().unwrap(), at + 1, "followed the cut log");
    assert_eq!(states.held(), (Vec::new(), 0), "started from the pinned state, storing none before it");
    assert_eq!(states.pinned(), Some(at), "the pinned state stays");
}

// ── Helpers ──

/// Returns the position of the first checkpoint a daily snapshot can stand at, and the position and root of the
/// checkpoint after it.
fn snapshot_checkpoint(checkpoints: &[(u64, String)]) -> (u64, (u64, String)) {
    let log = LogClaims::new(&reference());
    let found = checkpoints.windows(2).find(|pair| {
        let engine = log.before(pair[0].0).unwrap().0;
        engine.protocol_version() >= ProtocolVersion::V27 && engine.deposit_finality_enabled()
    });
    let pair = found.expect("a checkpoint with custody finality and one after it");
    (pair[0].0, pair[1].clone())
}

/// Writes into a directory of its own a daily snapshot after `at` commands of the reference log, its engine changed
/// by `alter`, and returns the directory.
fn false_snapshot(name: &str, at: u64, alter: impl FnOnce(&mut serde_json::Value)) -> std::path::PathBuf {
    let (engine, prefix, _) = LogClaims::new(&reference()).before(at).unwrap();
    let mut encoded = serde_json::to_value(&engine).unwrap();
    alter(&mut encoded);
    let dir = crate::test_support::scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    write_snapshot(&dir, at, &encoded, prefix);
    dir
}

/// Writes into `dir` a daily snapshot of `engine`, the state after `at` commands, with the command prefix there.
fn write_snapshot(dir: &Path, at: u64, engine: &serde_json::Value, prefix: B256) {
    let seq = at - 1;
    let checkpoint = Checkpoint {
        parent: None,
        seq,
        root: format!("{:#x}", B256::ZERO),
        signature: String::new(),
        signer: format!("{:#x}", alloy::primitives::Address::ZERO),
        domain: None,
        pq_signature: None,
        deferred_withdrawals: false,
        v3: None,
    };
    let mut carried = Carried::default();
    (carried.commands, carried.command_prefix) = (at, prefix);
    let ts = engine["now"].as_i64().expect("the engine's clock");
    let job = Job {
        offset: Offset { seq, index: 1 },
        checkpoint,
        ts,
        engine: Encoding::Encoded(engine.to_string()),
        carried: Encoding::Encoded(serde_json::to_string(&carried).unwrap()),
        history: Pending::none(),
        signing: Signing::for_tests(),
    };
    publish_now(dir, job).unwrap();
}

/// Requires the state `states` holds at the checkpoint at `next` to stand at that checkpoint's honest `root`.
fn assert_honest(states: &States, next: u64, root: &str) {
    let state = states.before(next).unwrap();
    assert_eq!(state.position, next, "the checkpoint's state stored");
    assert_eq!(format!("{:#x}", B256::from(state.engine().unwrap().state_root())), root, "at its honest root");
}
