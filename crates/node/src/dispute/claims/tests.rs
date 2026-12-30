use std::path::PathBuf;

use engine_core::eip712::B256;

use super::*;

/// The newest node reference log, whose last commands run under a version whose steps have witnesses.
fn reference() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference/v120.jsonl")
}

/// Each logged checkpoint's seq and root, and the commands the log holds.
fn checkpoints() -> (Vec<(u64, String)>, u64) {
    let (mut checkpoints, mut commands) = (Vec::new(), 0);
    log::read_file(&reference(), |entry| {
        match entry {
            LogEntry::Command(_) => commands += 1,
            LogEntry::Checkpoint(checkpoint) => checkpoints.push((checkpoint.seq, checkpoint.root)),
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    (checkpoints, commands)
}

/// The claims after a checkpoint's commands carry its root, the prefix chains each command's identity, and no command
/// at all is an empty engine's root with the zero prefix.
#[test]
fn command_claims_carry_each_checkpoints_root_and_the_chained_prefix() {
    let (checkpoints, commands) = checkpoints();
    assert!(checkpoints.len() >= 2, "the reference log holds checkpoints");
    let claims = LogClaims::new(&reference());
    let mut positions: Vec<u64> = checkpoints.iter().map(|(seq, _)| seq + 1).collect();
    positions.insert(0, 0);
    let got = claims.command_claims(&positions).unwrap();
    let empty = B256::from(Engine::new().state_root());
    assert_eq!(got[0], CommandClaim { root: empty, prefix: B256::ZERO, logged: B256::ZERO });
    for ((_, root), claim) in checkpoints.iter().zip(&got[1..]) {
        assert_eq!(format!("{:#x}", claim.root), *root);
    }
    // The reference log's entries carry the events its replay computes, so both prefixes agree.
    assert!(got.iter().all(|claim| claim.logged == claim.prefix), "an honest log's prefixes agree");
    let (_, prefix, disputed) = claims.before(4).unwrap();
    let mut engine = LogClaims::new(&reference()).before(4).unwrap().0;
    let halt = disputed.halt(&mut engine).unwrap();
    let after = claims.command_claims(&[4, 5]).unwrap();
    assert_eq!(after[0].prefix, prefix);
    assert_eq!(after[1].prefix, B256::from(log::extend_command_prefix(prefix.0, halt.0)));
    let error = claims.command_claims(&[commands + 1]).unwrap_err();
    assert!(format!("{error:#}").contains("fewer than"), "{error:#}");
}

/// A command's claims step from INIT to HALT, whose digest is the entry's identity with the events the replay
/// computes; every step past the last is HALT's.
#[test]
fn step_claims_run_from_init_to_halt() {
    let (_, commands) = checkpoints();
    let claims = LogClaims::new(&reference());
    let seq = commands - 1;
    let (mut engine, _, disputed) = claims.before(seq).unwrap();
    let init = disputed.init();
    let got = disputed.claims(&mut engine, &[0, 1, 1 << 20, 1 << 32]).unwrap();
    assert_eq!(got[0].continuation, init.hash());
    assert_ne!(got[1], got[0], "a unit moves the continuation");
    assert_eq!(got[2], got[3], "HALT is a fixed point");
    let (mut fresh, _, _) = claims.before(seq).unwrap();
    let halt = disputed.halt(&mut fresh).unwrap();
    assert_eq!(B256::from(fresh.state_root()), got[3].root);
    let (mut again, _, _) = claims.before(seq).unwrap();
    let mut halted = disputed.init();
    while halted.halted().is_none() {
        halted = again.step(halted, &disputed.input).unwrap().0;
    }
    assert_eq!(halted.halted(), Some(halt));
    assert_eq!(halted.hash(), got[3].continuation);
}

/// A copy of the engine before a command, made through its encoding, stands where a second replay would: the same root,
/// and the same HALT and claims from it.
#[test]
fn a_copy_of_the_engine_runs_the_command_as_a_second_replay_does() {
    let (_, commands) = checkpoints();
    let claims = LogClaims::new(&reference());
    let seq = commands - 1;
    let (mut engine, _, disputed) = claims.before(seq).unwrap();
    let mut copy = LogClaims::copy(&engine).unwrap();
    assert_eq!(copy.state_root(), engine.state_root());
    let (mut fresh, _, _) = claims.before(seq).unwrap();
    let halt = disputed.halt(&mut engine).unwrap();
    assert_eq!(disputed.halt(&mut copy).unwrap(), halt);
    assert_eq!(copy.state_root(), engine.state_root(), "the same state after the command");
    let mut copy = LogClaims::copy(&fresh).unwrap();
    let points = [0, 1, 1 << 20];
    assert_eq!(disputed.claims(&mut copy, &points).unwrap(), disputed.claims(&mut fresh, &points).unwrap());
}

/// The guest's input of an honest list's step states the claims before and after the step, from both sides' lists,
/// and weighs what each list names.
#[test]
fn the_last_steps_input_from_the_honest_lists_states_the_next_claim() {
    let (_, commands) = checkpoints();
    let claims = LogClaims::new(&reference());
    let seq = commands - 1;
    let units = {
        let (mut engine, _, disputed) = claims.before(seq).unwrap();
        let mut continuation = disputed.init();
        while continuation.halted().is_none() {
            continuation = engine.step(continuation, &disputed.input).unwrap().0;
        }
        continuation.units()
    };
    let expected = {
        let (mut stepping, _, disputed) = claims.before(seq).unwrap();
        disputed.claims(&mut stepping, &(0..=units).collect::<Vec<_>>()).unwrap()
    };
    let mut proved = 0;
    for step in 0..units {
        let (mut lead, _, disputed) = claims.before(seq).unwrap();
        let (mut whole, _, _) = claims.before(seq).unwrap();
        let Ok(unit) = disputed.unit(&mut lead, &mut whole, step) else { continue };
        let Ok(list) = unit.honest_list(&whole, &disputed) else { continue };
        let posted = serde_json::to_vec(&list).unwrap();
        let binding = engine_core::guest::Binding { step, ..Default::default() };
        let input = unit.input(&whole, &disputed, binding, [posted.clone(), posted]).unwrap();
        let statement = engine_core::guest::run(&input).unwrap();
        let at = usize::try_from(step).unwrap();
        assert_eq!((statement.pre, statement.post), (expected[at], expected[at + 1]), "step {step}");
        assert_eq!(statement.weights[0], statement.weights[1]);
        assert_eq!(statement.halt.is_some(), step + 1 == units);
        assert!(!statement.malformed);
        proved += 1;
    }
    assert!(proved > 0, "some unit of the last command proves from its witness");
}

/// An entry whose logged events are not the ones its command produces parts the prefix over the entries' events from
/// the prefix over the replay's, from that entry on, and the challenger disputes a defender claiming the entries' own
/// prefix instead of taking it as a fork.
#[test]
fn an_entry_with_false_events_parts_the_logged_prefix_from_the_computed_one() {
    use crate::dispute::contract::GameClaim;
    use crate::dispute::play::answer_claims;
    let dir = crate::test_support::scratch_dir("dispute-false-events");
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
    let honest = LogClaims::new(&reference()).command_claims(&[4, 5, 6]).unwrap();
    let read = LogClaims::new(&altered).command_claims(&[4, 5, 6]).unwrap();
    assert_eq!(read[0], honest[0], "before the entry both prefixes agree");
    // The replay computes the true events, so its prefix is the honest one; the entries' own prefix parts from it.
    assert_eq!((read[1].prefix, read[2].prefix), (honest[1].prefix, honest[2].prefix));
    assert!(read[1..].iter().all(|claim| claim.logged != claim.prefix), "the entries' prefix parts from the entry on");
    let own: Vec<GameClaim> = read[1..].iter().copied().map(GameClaim::from).collect();
    let logged: Vec<B256> = read[1..].iter().map(|claim| claim.logged).collect();
    let theirs: Vec<GameClaim> =
        read[1..].iter().map(|claim| GameClaim { root: claim.root, second: claim.logged }).collect();
    assert_eq!(answer_claims((own.clone(), &logged), &theirs), own, "disputed, not taken as a fork");
}
