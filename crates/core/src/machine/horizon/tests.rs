use super::*;

use crate::command::Command;
use crate::corporate::TimelineWalk;
use crate::machine::{Frame, InputCommitment};

#[test]
fn the_release_horizon_keeps_its_reserve_and_warns_at_a_sixteenth() {
    let horizon = Horizon::RELEASE;
    assert_eq!(horizon.guard_at(), TRACE_HORIZON - TRACE_RESERVE);
    assert_eq!(horizon.near() * 16, TRACE_HORIZON);
    if !cfg!(feature = "short-horizon") {
        assert_eq!((TRACE_HORIZON, TRACE_RESERVE), (1 << 32, 1 << 12));
    }
}

#[test]
fn the_largest_input_leaves_room_below_the_guard_for_the_return_and_the_halt() {
    // Input chunks, the first phase, the return, the refusal's drain and the halt.
    let chunks = (crate::bounds::MAX_COMMAND_BYTES as u64).div_ceil(crate::machine::INPUT_CHUNK as u64);
    assert!(chunks + 4 <= Horizon::RELEASE.guard_at(), "{chunks} chunks against {}", Horizon::RELEASE.guard_at());
}

#[test]
fn apply_counts_from_the_fewest_units_the_guard_can_be_due_at_when_that_is_under_a_sixteenth() {
    let horizon = Horizon { units: 1 << 20, reserve: 1 << 8 };
    let mut engine = Engine { horizon, ..Engine::default() };
    assert_eq!(engine.guard_floor(), horizon.guard_at());
    assert!(!engine.counts(horizon.near() - 1) && engine.counts(horizon.near()));
    // Enough accounts that their room, were each filled, would bring the guard under a sixteenth of the horizon.
    let accounts = (horizon.guard_at() - horizon.near()) / TAIL_UNITS_PER_FILLED_ACCOUNT + 2;
    for n in 0..accounts {
        let mut key = [0u8; 20];
        key[..8].copy_from_slice(&n.to_be_bytes());
        engine.accounts.insert(AccountId(key), crate::account::Account::default());
    }
    let floor = horizon.guard_at() - accounts * TAIL_UNITS_PER_FILLED_ACCOUNT;
    assert_eq!(engine.guard_floor(), floor);
    assert!(floor < horizon.near());
    assert!(!engine.counts(floor - 1) && engine.counts(floor));
}

#[test]
fn a_boundary_point_keeps_room_for_the_filled_accounts_a_deferral_checks() {
    let horizon = Horizon { units: 1 << 20, reserve: 1 << 8 };
    let mut engine = Engine { horizon, ..Engine::default() };
    let input = CommandInput::new(Sequenced { seq: 0, ts: 0, cmd: Command::Tick }, None);
    let mut continuation = at_boundary(&input, 3, 2);
    let tail = 2 * TAIL_UNITS_PER_FILLED_ACCOUNT;
    // With room for the check, the point moves here and holds it.
    continuation.units = horizon.guard_at() - tail - 1;
    engine.keep_boundary(&mut continuation, Mode::Count, &input);
    let point = continuation.guard.as_ref().and_then(|guard| guard.boundary.as_ref()).expect("kept");
    assert_eq!((point.started(), point.tail), (3, tail));
    // The guard is due that much earlier, and here it defers in place.
    assert!(!continuation.guard_due(horizon));
    continuation.units += 1;
    assert!(continuation.guard_due(horizon));
    assert_eq!(continuation.verdict(), (Verdict::Defer { boundary: 4 }, false));
    // At the next boundary's start, with a third filled account and no room left for it, the point stays where it
    // was, and the command returns there.
    let mut later = at_boundary(&input, 4, 3);
    later.guard = continuation.guard.clone();
    later.units = continuation.units;
    engine.keep_boundary(&mut later, Mode::Count, &input);
    let point = later.guard.as_ref().and_then(|guard| guard.boundary.as_ref()).expect("kept");
    assert_eq!(point.started(), 3);
    assert_eq!(later.verdict(), (Verdict::Defer { boundary: 4 }, true));
}

#[test]
fn without_a_boundary_point_a_catch_up_inside_its_first_boundary_names_it_and_any_other_command_does_not() {
    let input = CommandInput::new(Sequenced { seq: 0, ts: 0, cmd: Command::Tick }, None);
    let mut continuation = at_boundary(&input, 1, 0);
    continuation.guard.as_mut().expect("on").boundary = None;
    // Draining the first boundary's events.
    continuation.stream.pending.push_back(crate::machine::stream::Segment::Bytes(vec![b'x']));
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: Some(7) }, false));
    // Past the timeline of one boundary, the command's own work reached it.
    continuation.program.frames[0].phase = Phase::Markouts;
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: None }, false));
    // Before any boundary.
    continuation.program.locals.timeline = None;
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: None }, false));
}

// ── Helpers ──

/// A continuation of `input` at the start of the timeline's boundary after its `started`-th, with `filled` accounts
/// a fill touched and the guard open at INIT.
fn at_boundary(input: &CommandInput, started: u64, filled: u8) -> Continuation {
    let commitment: InputCommitment = input.commitment();
    let mut continuation = Continuation::init(0, 0, commitment, false);
    continuation.read = input.chunks();
    continuation.program.frames = vec![Frame { phase: Phase::Begin, cursor: None, left: 0 }];
    let init = Restore::at(&continuation, B256::ZERO);
    continuation.guard = Some(Guard { init, boundary: None, fired: false });
    continuation.program.frames = vec![Frame { phase: Phase::Timeline, cursor: None, left: 0 }];
    continuation.program.locals.timeline =
        Some(TimelineWalk { started, walked: started, first: Some(7), between: true });
    continuation.filled_accounts = (1..=filled).map(|n| AccountId([n; 20])).collect();
    continuation
}
