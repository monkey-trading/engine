use super::*;

use crate::command::{Command, Sequenced};
use crate::corporate::{Timeline, TimelineWalk};
use crate::machine::{Frame, InputCommitment};
use crate::params::ProtocolParams;
use crate::params::tests::params;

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
    // A rollover before the stamp, a catch-up boundary, whose deferral checks the accounts fills touched.
    engine.next_rollover = Some(1_000);
    let ts = 2_000;
    assert_eq!(engine.guard_floor(ts), horizon.guard_at());
    assert!(!engine.counts(horizon.near() - 1, ts) && engine.counts(horizon.near(), ts));
    // Enough accounts that their room, were each filled, would bring the guard under a sixteenth of the horizon.
    let accounts = (horizon.guard_at() - horizon.near()) / TAIL_UNITS_PER_FILLED_ACCOUNT + 2;
    for n in 0..accounts {
        let mut key = [0u8; 20];
        key[..8].copy_from_slice(&n.to_be_bytes());
        engine.accounts.insert(AccountId(key), crate::account::Account::default());
    }
    let floor = horizon.guard_at() - accounts * TAIL_UNITS_PER_FILLED_ACCOUNT;
    assert_eq!(engine.guard_floor(ts), floor);
    assert!(floor < horizon.near());
    assert!(!engine.counts(floor - 1, ts) && engine.counts(floor, ts));
    // With no boundary before the stamp no deferral checks them, so a command is counted from a sixteenth.
    assert_eq!(engine.guard_floor(1_000), horizon.guard_at());
    assert!(!engine.counts(horizon.near() - 1, 1_000));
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
    engine.keep_boundary(&mut continuation, Mode::Count, &input, None);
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
    engine.keep_boundary(&mut later, Mode::Count, &input, None);
    let point = later.guard.as_ref().and_then(|guard| guard.boundary.as_ref()).expect("kept");
    assert_eq!(point.started(), 3);
    assert_eq!(later.verdict(), (Verdict::Defer { boundary: 4 }, true));

    // Proving, the point keeps the engine's state where the bound from here reaches the guard less the point's room,
    // under a horizon wide enough that the bound from the first unit leaves it.
    let wide = Horizon { units: 1 << 40, reserve: 1 << 12 };
    let mut engine = Engine { horizon: wide, ..Engine::default() };
    let mut early = at_boundary(&input, 3, 2);
    early.units = 1;
    engine.keep_boundary(&mut early, Mode::Prove, &input, None);
    assert!(engine.restore_states.boundary.is_none(), "the bound from here leaves the room");
    let mut proving = at_boundary(&input, 3, 2);
    proving.units = wide.guard_at() - tail - 1;
    engine.keep_boundary(&mut proving, Mode::Prove, &input, None);
    assert!(engine.restore_states.boundary.is_some(), "the bound reaches the guard from here");
    // A step from a witness, which knows the root, keeps no state at the same point.
    let mut witnessed = at_boundary(&input, 3, 2);
    witnessed.units = proving.units;
    let mut sparse = Engine { horizon: wide, ..Engine::default() };
    sparse.keep_boundary(&mut witnessed, Mode::Prove, &input, Some(B256::ZERO));
    assert!(sparse.restore_states.boundary.is_none(), "a step from a witness keeps no state");

    // The return to that point takes up the accounts it keeps, not those filled since, and names the deferral at the
    // next boundary on the timeline it stands at.
    let kept = proving.guard.as_ref().and_then(|guard| guard.boundary.clone()).expect("kept");
    let mut returning = at_boundary(&input, 4, 3);
    returning.guard = proving.guard.clone();
    returning.units = wide.guard_at();
    assert_eq!(returning.verdict(), (Verdict::Defer { boundary: 4 }, true));
    let (restored, refusal) = engine.return_to_restore_point(&mut returning, &input, false).expect("the state is kept");
    assert_eq!((restored, refusal), (Some(kept.stream.events), None));
    assert_eq!(
        (returning.filled_accounts.noted, returning.filled_accounts.checking),
        (kept.filled_accounts, FilledRoot::default())
    );
    let Some(Task::Timeline(timeline)) = returning.program.work.tasks.first() else {
        panic!("at the point's timeline")
    };
    assert_eq!((timeline.started, timeline.defer_at), (3, Some(4)));
}

#[test]
fn a_restore_point_whose_touched_accounts_root_is_not_a_set_s_is_refused_alone() {
    let horizon = Horizon { units: 1 << 20, reserve: 1 << 8 };
    let engine = &mut Engine { horizon, ..Engine::default() };
    let input = CommandInput::new(Sequenced { seq: 0, ts: 0, cmd: Command::Tick }, None);
    let mut continuation = at_boundary(&input, 3, 2);
    engine.keep_boundary(&mut continuation, Mode::Count, &input, None);
    let guard = continuation.guard.as_ref().expect("on");
    let point = guard.boundary.clone().expect("kept");
    assert!(point.well_formed(Phase::Timeline), "the point as kept");
    // Its count and room kept, its root the empty tree's.
    let mut empty_root = point.clone();
    empty_root.filled_accounts.root = crate::merkle::EMPTY;
    assert!(!empty_root.well_formed(Phase::Timeline), "two accounts at the empty tree's root");
    // INIT's point holds no account, its room none, at a root other than the empty tree's.
    let mut init = guard.init.clone();
    assert!(init.well_formed(Phase::Begin), "INIT as opened");
    init.filled_accounts.root = B256::with_last_byte(7);
    assert!(!init.well_formed(Phase::Begin), "no account at another root");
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
    continuation.program.work = Default::default();
    continuation.program.locals.timeline = Some(TimelineWalk { started: 1, first: 7 });
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: None }, false));
    // Draining the first boundary's last events in the phase after the timeline still counts as inside it.
    continuation.program.frames[0].phase = Phase::Prices;
    continuation.stream.pending.push_back(crate::machine::stream::Segment::Bytes(vec![b'x']));
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: Some(7) }, false));
    continuation.stream.pending.clear();
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: None }, false));
    // Before any boundary.
    continuation.program.locals.timeline = None;
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: None }, false));
}

#[test]
fn without_a_boundary_point_a_catch_up_that_began_two_boundaries_names_its_first_inside_them_or_after() {
    let input = CommandInput::new(Sequenced { seq: 0, ts: 0, cmd: Command::Tick }, None);
    // At the third boundary's start, at the guard's threshold, the filled account leaves no room for a point.
    let horizon = Horizon { units: 1 << 20, reserve: 1 << 8 };
    let mut continuation = at_boundary(&input, 2, 1);
    continuation.units = horizon.guard_at();
    assert!(!continuation.keep_point(horizon, || B256::ZERO));
    assert!(continuation.guard.as_ref().expect("on").boundary.is_none());
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: Some(7) }, false));
    // Past the timeline, the command's own work reached it.
    continuation.program.frames[0].phase = Phase::Markouts;
    continuation.program.work = Default::default();
    continuation.program.locals.timeline = Some(TimelineWalk { started: 2, first: 7 });
    assert_eq!(continuation.verdict(), (Verdict::Refuse { boundary: Some(7) }, false));
}

#[test]
fn a_level_round_is_taken_again_at_most_once_a_level_under_a_cooldown_and_twice_a_candidate_without() {
    let mut engine = Engine::default();
    let levels = params().stress_levels.len() as u64;
    // With a cooldown a level that moved holds through the stamp: once down and then once a level up, at most.
    engine.params = Some(ProtocolParams { stress_cooldown_ms: 60_000, ..params() });
    assert_eq!(engine.level_rounds(1_000), levels + 3);
    // With none it may move after each fill, a level's or an order's, and an order's fill may attach a level.
    engine.params = Some(ProtocolParams { stress_cooldown_ms: 0, ..params() });
    assert_eq!(engine.level_rounds(1_000), 2_000 + 3);
}

// ── Helpers ──

/// A continuation of `input` at the start of the timeline's boundary after its `started`-th, the timeline alone under
/// way, with `filled` accounts a fill touched and the guard open at INIT.
fn at_boundary(input: &CommandInput, started: u64, filled: u8) -> Continuation {
    let commitment: InputCommitment = input.commitment();
    let mut continuation = Continuation::init(0, 0, commitment, false);
    continuation.read = input.chunks();
    continuation.program.frames = vec![Frame { phase: Phase::Begin, cursor: None, left: 0 }];
    let init = Restore::at(&continuation, B256::ZERO);
    continuation.guard = Some(Guard { init, boundary: None, fired: false });
    continuation.program.frames = vec![Frame { phase: Phase::Timeline, cursor: None, left: 0 }];
    let stage = TimelineStage::Next { at: 50, due: Vec::new() };
    let timeline = Timeline { target: 100, walked: started, stage, started, first: Some(7), defer_at: None };
    continuation.program.work.tasks = vec![Task::Timeline(timeline)];
    continuation.filled_accounts.noted = FilledSet::of((1..=filled).map(|n| AccountId([n; 20])).collect()).root();
    continuation
}
