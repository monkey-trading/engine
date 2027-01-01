use std::path::PathBuf;
use std::sync::Arc;

use engine_core::Engine;
use engine_core::eip712::B256;

use super::{Follower, States};
use crate::dispute::claims::LogClaims;
use crate::log::{self, LogEntry};

/// A follower stores the state at each checkpoint it passes, whose engine has the checkpoint's root. A second pass
/// over the same log stores nothing more.
#[test]
fn a_follower_stores_each_checkpoints_state_at_its_root() {
    let (checkpoints, commands) = checkpoints();
    assert!(checkpoints.len() >= 2, "the reference log holds checkpoints");
    let states = Arc::new(States::new(usize::MAX));
    let mut follower = Follower::new(LogClaims::new(&reference()), states.clone());
    assert_eq!(follower.pass().unwrap(), commands);
    let (held, bytes) = states.held();
    assert_eq!(held, checkpoints.iter().map(|(at, _)| *at).collect::<Vec<_>>());
    for (at, root) in &checkpoints {
        let state = states.before(*at).unwrap();
        assert_eq!(state.position, *at);
        assert_eq!(format!("{:#x}", B256::from(state.engine().unwrap().state_root())), *root, "the state at {at}");
    }
    assert_eq!(follower.pass().unwrap(), commands);
    assert_eq!(states.held(), (held, bytes), "nothing more stored");
}

/// Past the budget, the state used longest ago goes, never the one just stored.
#[test]
fn past_the_budget_the_state_used_longest_ago_goes() {
    let one = {
        let probe = States::new(usize::MAX);
        probe.store(1, &Engine::new(), ([0; 32], [0; 32]), 0).unwrap();
        probe.held().1
    };
    let states = States::new(2 * one);
    for position in [10, 20] {
        states.store(position, &Engine::new(), ([0; 32], [0; 32]), 0).unwrap();
    }
    // A read of the older state leaves the newer as the one used longest ago.
    assert_eq!(states.before(15).unwrap().position, 10);
    states.store(30, &Engine::new(), ([0; 32], [0; 32]), 0).unwrap();
    assert_eq!(states.held().0, [10, 30]);
    // Kept again at a position already held, nothing changes.
    states.store(30, &Engine::new(), ([1; 32], [1; 32]), 0).unwrap();
    assert_eq!(states.before(30).unwrap().prefix, [0; 32]);
    assert!(states.before(5).is_none(), "no state before the first");
}

/// Claims from the follower's states are those a replay from the first command gives, and the state before a command
/// a game narrows to is stored, so a second round there replays from it.
#[test]
fn claims_from_stored_states_are_a_whole_replays() {
    let (checkpoints, commands) = checkpoints();
    let states = Arc::new(States::new(usize::MAX));
    Follower::new(LogClaims::new(&reference()), states.clone()).pass().unwrap();
    let from_states = LogClaims::new(&reference()).with_states(states.clone());
    let whole = LogClaims::new(&reference());
    let first = checkpoints[0].0;
    let positions = [first, first + 1, commands];
    assert_eq!(from_states.command_claims(&positions).unwrap(), whole.command_claims(&positions).unwrap());
    let seq = commands - 1;
    let (_, stored_prefix, _) = from_states.before(seq).unwrap();
    assert!(states.held().0.contains(&seq), "the state before the command is stored");
    let (mut engine, prefix, disputed) = from_states.before(seq).unwrap();
    assert_eq!((prefix, stored_prefix), (whole.before(seq).unwrap().1, whole.before(seq).unwrap().1));
    let mut again = whole.before(seq).unwrap().0;
    assert_eq!(disputed.halt(&mut engine).unwrap(), disputed.halt(&mut again).unwrap());
}

/// A checkpoint entry written after its command, between two passes, is stored at the next pass.
#[test]
fn a_checkpoint_written_between_passes_is_stored() {
    let (checkpoints, _) = checkpoints();
    let at = checkpoints[1].0;
    let lines = lines();
    let (after_command, checkpoint) = command_and_checkpoint(&lines, at - 1);
    let dir = crate::test_support::scratch_dir("dispute-states-between-passes");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    std::fs::write(&path, lines[..after_command].concat()).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    let mut follower = Follower::new(LogClaims::new(&path), states.clone());
    assert_eq!(follower.pass().unwrap(), at);
    assert!(!states.held().0.contains(&at), "no checkpoint entry yet");
    std::fs::write(&path, lines[..=checkpoint.max(after_command)].concat()).unwrap();
    follower.pass().unwrap();
    assert!(states.held().0.contains(&at), "the checkpoint written since is stored");
}

/// A log cut back under the follower holds the last command no longer: the store forgets its states and claims, and
/// the follower stores them again from the start.
#[test]
fn a_log_cut_back_under_the_follower_is_followed_again_from_the_start() {
    let (checkpoints, commands) = checkpoints();
    let lines = lines();
    let dir = crate::test_support::scratch_dir("dispute-states-cut-back");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    std::fs::write(&path, lines.concat()).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    let mut follower = Follower::new(LogClaims::new(&path), states.clone());
    assert_eq!(follower.pass().unwrap(), commands);
    let claims = LogClaims::new(&path).with_states(states.clone());
    claims.command_claims(&[commands - 1, commands]).unwrap();
    let first = checkpoints[0].0;
    let (after_command, checkpoint) = command_and_checkpoint(&lines, first - 1);
    std::fs::write(&path, lines[..=checkpoint.max(after_command)].concat()).unwrap();
    assert_eq!(follower.pass().unwrap(), first, "followed again to the cut");
    assert_eq!(states.held().0, [first], "only the state the cut log holds");
    let error = claims.command_claims(&[commands - 1, commands]).unwrap_err();
    assert!(format!("{error:#}").contains("fewer than"), "no claim held from the history cut away: {error:#}");
}

/// Claims start from the stored states: a log that lacks every command before a stored state gives the claims a whole
/// log gives, where with no states it gives none.
#[test]
fn claims_start_from_the_stored_state_and_not_the_first_command() {
    let (checkpoints, commands) = checkpoints();
    let states = Arc::new(States::new(usize::MAX));
    Follower::new(LogClaims::new(&reference()), states.clone()).pass().unwrap();
    let first = checkpoints[0].0;
    let lines = lines();
    let (_, checkpoint) = command_and_checkpoint(&lines, first - 1);
    let dir = crate::test_support::scratch_dir("dispute-states-from-stored");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    std::fs::write(&path, lines[checkpoint + 1..].concat()).unwrap();
    let positions = [first, first + 1, commands];
    let whole = LogClaims::new(&reference()).command_claims(&positions).unwrap();
    let from_stored = LogClaims::new(&path).with_states(states.clone()).command_claims(&positions).unwrap();
    assert_eq!(from_stored, whole, "claims from the stored state");
    assert!(LogClaims::new(&path).command_claims(&positions).ok() != Some(whole), "no claims without the state");
}

/// A set of claims a game asked for is computed once: asked again, it is given with no log to read. A failed check at
/// the round's start forgets the claims, the states at the round's points and the state its replay started from. A
/// failed check at its end alone keeps the agreed start's state, and forgets the rest.
#[test]
fn a_set_of_claims_is_computed_once_until_forgotten() {
    let (checkpoints, _) = checkpoints();
    let from = checkpoints[0].0;
    assert!(checkpoints[1].0 > from + 3, "the round stands between two checkpoints");
    let dir = crate::test_support::scratch_dir("dispute-states-claims-once");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    std::fs::copy(reference(), &path).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    Follower::new(LogClaims::new(&path), states.clone()).pass().unwrap();
    let claims = LogClaims::new(&path).with_states(states.clone()).with_spares_apart(1);
    let positions = [from + 1, from + 2, from + 3];
    let computed = claims.command_claims(&positions).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(claims.command_claims(&positions).unwrap(), computed, "given again with no log");
    let round = [from, from + 1, from + 2];
    assert!(round.iter().all(|at| states.held().0.contains(at)), "the replay's start, the round's start and its spare");
    claims.forget_round(&positions);
    let held = states.held().0;
    assert!(round.iter().all(|at| !held.contains(at)) && held.contains(&checkpoints[1].0), "{held:?}");
    assert!(claims.command_claims(&positions).is_err(), "forgotten, computed again from the log");

    std::fs::copy(reference(), &path).unwrap();
    // The follower stores the replay's start again, from the log's first command.
    states.clear();
    Follower::new(LogClaims::new(&path), states.clone()).pass().unwrap();
    assert_eq!(claims.command_claims(&positions).unwrap(), computed);
    claims.forget_past_start(&positions, true);
    let held = states.held().0;
    assert!(held.contains(&from), "the replay's start stays: {held:?}");
    assert!(held.contains(&(from + 1)) && !held.contains(&(from + 2)), "the agreed start stays: {held:?}");
    std::fs::remove_file(&path).unwrap();
    assert!(claims.command_claims(&positions).is_err(), "the claims forgotten");
}

/// A state's logged prefix is the one the log's entries carry: past an entry whose events are false, claims from the
/// stored states part the logged prefix from the computed one, as a whole replay does.
#[test]
fn a_stored_state_keeps_the_logged_prefix_apart() {
    let dir = crate::test_support::scratch_dir("dispute-states-false-events");
    std::fs::create_dir_all(&dir).unwrap();
    let altered = dir.join("altered.jsonl");
    let text = std::fs::read_to_string(reference()).unwrap();
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["entry"] == "command" && value["seq"] == 4 {
                value["events"].as_array_mut().expect("the command's events").pop();
            }
            serde_json::to_string(&value).unwrap()
        })
        .collect();
    std::fs::write(&altered, lines.join("\n") + "\n").unwrap();
    let (_, commands) = checkpoints();
    let states = Arc::new(States::new(usize::MAX));
    Follower::new(LogClaims::new(&altered), states.clone()).pass().unwrap();
    let state = states.before(commands).unwrap();
    assert!(state.position > 5 && state.logged != state.prefix, "a state past the entry parts its prefixes");
    let positions = [state.position, commands];
    let from_states = LogClaims::new(&altered).with_states(states).command_claims(&positions).unwrap();
    assert_eq!(from_states, LogClaims::new(&altered).command_claims(&positions).unwrap());
}

/// A state larger than the whole budget is not stored.
#[test]
fn a_state_larger_than_the_budget_is_not_stored() {
    let states = States::new(1);
    states.store(1, &Engine::new(), ([0; 32], [0; 32]), 0).unwrap();
    assert_eq!(states.held(), (Vec::new(), 0));
}

/// While the limit of replays runs, the next waits, and goes on once one ends.
#[test]
fn past_the_replays_at_once_a_replay_waits() {
    let states = Arc::new(States::new(usize::MAX));
    let running: Vec<_> = (0..states.replay_limit()).map(|_| states.replaying()).collect();
    let (started, waited) = std::sync::mpsc::channel();
    let next = std::thread::spawn({
        let states = states.clone();
        move || {
            let _replaying = states.replaying();
            started.send(()).unwrap();
        }
    });
    assert!(waited.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "the next waits");
    drop(running);
    waited.recv_timeout(std::time::Duration::from_secs(10)).expect("it goes on once one ends");
    next.join().unwrap();
}

/// While the limit of openings hold an engine, the next waits before it loads one, and goes on once one ends. An
/// opening's place is independent of a replay's: an opening that waits holds none of the replays' places.
#[test]
fn past_the_openings_at_once_an_opening_waits() {
    let states = Arc::new(States::new(usize::MAX));
    let holding: Vec<_> = (0..states.replay_limit()).map(|_| states.opening()).collect();
    let _replaying: Vec<_> = (0..states.replay_limit()).map(|_| states.replaying()).collect();
    let (started, waited) = std::sync::mpsc::channel();
    let next = std::thread::spawn({
        let states = states.clone();
        move || {
            let _opening = states.opening();
            started.send(()).unwrap();
        }
    });
    assert!(waited.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "the next waits");
    drop(holding);
    waited.recv_timeout(std::time::Duration::from_secs(10)).expect("it goes on once one ends");
    next.join().unwrap();
}

/// A log with stored states holds an opening's place while its command lives, so the engines games hold while they wait
/// for a replay are no more than the limit.
#[test]
fn a_command_holds_its_openings_place_until_it_drops() {
    let states = Arc::new(States::new(usize::MAX));
    let claims = LogClaims::new(&reference()).with_states(states.clone());
    let (_, commands) = checkpoints();
    let opened: Vec<_> = (0..states.replay_limit()).map(|_| claims.before(commands - 1).unwrap()).collect();
    let (started, waited) = std::sync::mpsc::channel();
    let next = std::thread::spawn({
        let claims = claims.clone();
        move || {
            drop(claims.before(commands - 1).unwrap());
            started.send(()).unwrap();
        }
    });
    assert!(waited.recv_timeout(std::time::Duration::from_millis(500)).is_err(), "the next opening waits");
    drop(opened);
    waited.recv_timeout(std::time::Duration::from_secs(60)).expect("it goes on once one drops");
    next.join().unwrap();
}

/// The replays at once leave two cores to the server, at least one replay runs, and no more than four.
#[test]
fn the_replays_at_once_follow_the_cores() {
    let at = super::replays_at_once;
    assert_eq!([at(1), at(2), at(3), at(4), at(6), at(15)], [1, 1, 1, 2, 4, 4]);
}

/// A follower whose owner stopped ends its pass at the next command, keeping what it applied. A stop after a pass
/// keeps the states and the claims it stored.
#[test]
fn a_stopped_follower_ends_its_pass_at_the_next_command() {
    let states = Arc::new(States::new(usize::MAX));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut follower = Follower::new(LogClaims::new(&reference()), states.clone()).stopping_with(stop.clone());
    drop(super::Stopper(stop));
    assert_eq!(follower.pass().unwrap(), 0, "no command applied once stopped");
    assert!(states.held().0.is_empty());

    let (_, commands) = checkpoints();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut follower = Follower::new(LogClaims::new(&reference()), states.clone()).stopping_with(stop.clone());
    assert_eq!(follower.pass().unwrap(), commands);
    let (held, generation) = (states.held(), states.generation());
    drop(super::Stopper(stop));
    assert_eq!(follower.pass().unwrap(), commands, "a stopped pass keeps what it applied");
    assert_eq!((states.held(), states.generation()), (held, generation), "and the states it stored");
}

/// A round stores a spare at each point that stands far enough before the next, and the round that narrows to one of
/// their ranges starts there. Past the budget, the state used longest ago goes, so a round's spares take the place of
/// the follower's oldest states.
#[test]
fn a_rounds_spares_start_its_next_round_and_outlive_old_checkpoints() {
    let (_, commands) = checkpoints();
    let claims = LogClaims::new(&reference()).with_states(Arc::new(States::new(usize::MAX))).with_spares_apart(4);
    let (lo, hi) = (commands - 20, commands);
    let positions = [lo, lo + 5, lo + 10, lo + 13, lo + 15, hi];
    claims.command_claims(&positions).unwrap();
    let held = states_of(&claims).held().0;
    assert_eq!(held, [lo, lo + 5, lo + 15], "the start and the points at least 4 before the next");
    let next = [lo + 5, lo + 7, lo + 10];
    assert_eq!(claims.command_claims(&next).unwrap(), LogClaims::new(&reference()).command_claims(&next).unwrap());
    let started = states_of(&claims).claims_at(&next).lock().unwrap().as_ref().map(|(_, started)| *started);
    assert_eq!(started, Some(lo + 5), "the next round starts at its own start");
    claims.forget_round(&positions);
    assert!(states_of(&claims).held().0.is_empty(), "a failed check forgets the states at the round's points");

    // A budget that the follower's states fill: a round's spares take the place of the follower's oldest states.
    let one = {
        let probe = States::new(usize::MAX);
        probe.store(1, &Engine::new(), ([0; 32], [0; 32]), 0).unwrap();
        probe.held().1
    };
    let states = States::new(3 * one);
    let store = |position| states.store(position, &Engine::new(), ([0; 32], [0; 32]), 0).unwrap();
    for checkpoint in [10, 20, 30] {
        store(checkpoint);
    }
    store(35);
    store(37);
    assert_eq!(states.held().0, [30, 35, 37], "the spares took the place of the oldest checkpoints' states");
    assert_eq!(states.before(36).unwrap().position, 35, "the next round reads its spare");
    store(40);
    store(45);
    assert_eq!(states.held().0, [35, 40, 45], "the spare the next round read outlives the one it did not");
}

/// A replay starts from a stored state where a newer daily snapshot cannot be read.
#[test]
fn a_stored_state_starts_a_replay_past_an_unreadable_snapshot() {
    let (checkpoints, _) = checkpoints();
    let states = Arc::new(States::new(usize::MAX));
    Follower::new(LogClaims::new(&reference()), states.clone()).pass().unwrap();
    let (at, _) = *checkpoints.last().unwrap();
    let dir = crate::test_support::scratch_dir("dispute-states-unreadable-snapshot");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{at:020}-{:010}.json", 0)), "not a snapshot").unwrap();
    let log = LogClaims::new(&reference()).with_snapshots(Some(dir)).with_states(states);
    // The snapshot stands after `at + 1` commands, past the state at `at`.
    assert_eq!(log.base(at + 1).3, at, "the stored state, not an empty engine");
}

/// A state stored before a command keeps the logged prefix apart from the computed one past a false entry, as a whole
/// replay does, and a failed check inside the command forgets it with the state its replay started from.
#[test]
fn a_state_stored_before_a_command_keeps_the_logged_prefix_and_is_forgotten_with_its_start() {
    let path = altered("dispute-states-before-command");
    let (_, commands) = checkpoints();
    let seq = commands - 1;
    let states = Arc::new(States::new(usize::MAX));
    Follower::new(LogClaims::new(&path), states.clone()).pass().unwrap();
    let claims = LogClaims::new(&path).with_states(states.clone());
    let started = states.before(seq).unwrap().position;
    claims.before(seq).unwrap();
    let stored = states.before(seq).unwrap();
    assert_eq!(stored.position, seq, "the state before the command stored");
    let whole = LogClaims::new(&path).command_claims(&[seq]).unwrap()[0];
    assert_eq!((B256::from(stored.prefix), B256::from(stored.logged)), (whole.prefix, whole.logged));
    assert_ne!(stored.prefix, stored.logged, "past the false entry the prefixes part");
    claims.forget_command(seq);
    let held = states.held().0;
    assert!(!held.contains(&seq) && !held.contains(&started), "both forgotten: {held:?}");
}

/// A follower that checks roots and meets checkpoint entries whose roots its replay does not reach starts again from
/// its base once. From its base it takes each such root as false and follows on past it, storing no state there. Its
/// later passes start again no more.
#[test]
fn false_checkpoint_roots_are_passed_once_the_follower_starts_again() {
    let (checkpoints, commands) = checkpoints();
    assert!(checkpoints.len() >= 4, "the reference log holds four checkpoints");
    let false_at = [checkpoints[1].0, checkpoints[2].0];
    let dir = crate::test_support::scratch_dir("dispute-states-false-roots");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    let lines: Vec<String> = lines()
        .iter()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["entry"] == "checkpoint" && false_at.iter().any(|at| value["seq"] == at - 1) {
                value["root"] = serde_json::json!(format!("{:#x}", B256::repeat_byte(0x55)));
            }
            serde_json::to_string(&value).unwrap() + "\n"
        })
        .collect();
    // The first pass stops before the first false root, so the next meets it with an engine from earlier passes.
    let (_, first_false) = command_and_checkpoint(&lines, false_at[0] - 1);
    std::fs::write(&path, lines[..first_false].concat()).unwrap();
    let states = Arc::new(States::new(usize::MAX));
    let mut follower = Follower::new(LogClaims::new(&path), states.clone()).checking_roots();
    assert_eq!(follower.pass().unwrap(), false_at[0]);
    std::fs::write(&path, lines.concat()).unwrap();
    let generation = states.generation();
    assert_eq!(follower.pass().unwrap(), commands);
    assert_eq!(states.generation(), generation + 1, "the states stored again once");
    let held = states.held().0;
    assert!(false_at.iter().all(|at| !held.contains(at)), "no state at a false checkpoint: {held:?}");
    assert!(held.contains(&checkpoints[0].0) && held.contains(&checkpoints.last().unwrap().0), "{held:?}");
    assert_eq!(follower.pass().unwrap(), commands);
    assert_eq!((states.generation(), states.held().0), (generation + 1, held), "nothing stored again");
}

/// A state a replay of a history the store has since forgotten is not stored.
#[test]
fn a_state_of_a_forgotten_history_is_not_stored() {
    let states = States::new(usize::MAX);
    let generation = states.generation();
    states.clear();
    states.store(5, &Engine::new(), ([0; 32], [0; 32]), generation).unwrap();
    assert!(states.held().0.is_empty(), "nothing of the forgotten history");
    states.store(5, &Engine::new(), ([0; 32], [0; 32]), states.generation()).unwrap();
    assert_eq!(states.held().0, [5]);
}

// ── Helpers ──

/// Returns a node reference log that holds checkpoints.
fn reference() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference/v120.jsonl")
}

/// Returns the positions right after each checkpoint entry that follows its own command, each with its root, and the
/// commands the log holds.
fn checkpoints() -> (Vec<(u64, String)>, u64) {
    let (mut checkpoints, mut commands) = (Vec::new(), 0);
    log::read_file(&reference(), |entry| {
        match entry {
            LogEntry::Command(_) => commands += 1,
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq + 1 == commands => {
                checkpoints.push((commands, checkpoint.root));
            }
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    (checkpoints, commands)
}

/// Returns the reference log's lines, each with its line break.
fn lines() -> Vec<String> {
    std::fs::read_to_string(reference()).unwrap().split_inclusive('\n').map(str::to_owned).collect()
}

/// Returns the index of the line after the command at `seq` and of its checkpoint entry's line, in `lines`.
fn command_and_checkpoint(lines: &[String], seq: u64) -> (usize, usize) {
    let command = lines
        .iter()
        .position(|line| {
            matches!(log::parse_line(0, line.as_bytes()), Ok(Some(LogEntry::Command(c))) if c.sequenced.seq == seq)
        })
        .unwrap();
    let checkpoint = lines
        .iter()
        .position(
            |line| matches!(log::parse_line(0, line.as_bytes()), Ok(Some(LogEntry::Checkpoint(c))) if c.seq == seq),
        )
        .unwrap();
    (command + 1, checkpoint)
}

/// Returns the store a log's claims hold.
fn states_of(claims: &LogClaims) -> Arc<States> {
    claims.states().expect("stored states")
}

/// Returns the altered reference log, whose entry at seq 4 carries events its command does not produce.
fn altered(name: &str) -> PathBuf {
    let dir = crate::test_support::scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("altered.jsonl");
    let text = std::fs::read_to_string(reference()).unwrap();
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["entry"] == "command" && value["seq"] == 4 {
                value["events"].as_array_mut().expect("the command's events").pop();
            }
            serde_json::to_string(&value).unwrap()
        })
        .collect();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    path
}

mod bases;
