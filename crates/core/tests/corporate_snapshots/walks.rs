//! Every scan of the pending corporate actions walks them all, a command that finds none due included: the timeline's
//! discovery of the next boundary and of the actions due at it, scheduling's check against the actions pending and a
//! price's check for a pending split, each an iteration over every action the remaining-state leaf counts; and none of
//! them reads a holder's leaf, which only a capture, a payment and an action's removal touch, each reading only its
//! own action's.

use engine_core::Engine;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Phase, Read, ReadMode};
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;

use crate::common::{AAPL, Client, Harness, ny};
use crate::support::{
    DAY_MS, PRICE, capture_at, decoded, dividend, ex_open, friday_close, genesis, holders, next_ex_open,
    next_friday_close, schedule, split,
};

/// A log at the latest version with two AAPL holders and three actions pending, none of them due: a dividend going ex
/// on Monday, and a dividend and a split together the week after.
fn three_pending() -> Harness {
    let mut h = genesis(ProtocolVersion::LATEST);
    holders(&mut h, 2);
    schedule(&mut h, dividend("monday", friday_close(), ex_open()));
    schedule(&mut h, dividend("next-cash", next_friday_close(), next_ex_open()));
    schedule(&mut h, split("next-split", 2, 1, next_friday_close(), next_ex_open()));
    assert_eq!(h.engine.corporate_actions().len(), 3);
    h
}

#[test]
fn a_command_that_finds_none_due_walks_all_three_pending_actions() {
    let mut h = three_pending();
    h.advance(60_000);
    let reads = reads_of(&mut h, Command::Tick);
    assert!(walked(&reads, Phase::Timeline, 3), "the timeline's discovery walks every action: {reads:#?}");

    // A price checks the actions for a split pending on its market, and finds none due.
    let quotes = (0..2)
        .map(|venue| SourceQuote {
            source: format!("venue{venue}"),
            mid: PRICE.parse().unwrap(),
            ts: h.ts,
            contract: None,
        })
        .collect();
    let reads = reads_of(&mut h, Command::Prices { market: AAPL, quotes });
    assert!(walked(&reads, Phase::Prices, 3), "{reads:#?}");

    // Scheduling a fourth checks it against the three pending: a dividend seven days or more from its capture, which
    // no cap on short-notice dividends walks them for.
    let thursday = dividend("thursday", ny(2026, 10, 29, 16, 0), ny(2026, 10, 30, 9, 30));
    let operator = Client { expires_at: h.ts + 60_000, ..Client::operator() };
    let nonce = h.engine.next_request_nonce(operator.account);
    let signed = h.admin_by(&operator, nonce, AdminCommand::ScheduleCorporateAction(thursday));
    let reads = reads_of(&mut h, signed);
    assert!(walked(&reads, Phase::Dispatch, 3), "{reads:#?}");
    let walks = reads.iter().filter(|(at, read)| *at == Phase::Dispatch && read.collection == "corporate_actions");
    assert_eq!(walks.filter(|(_, read)| read.mode == ReadMode::Iteration).count(), 1, "scheduling's own walk alone");
    assert_eq!(h.engine.corporate_actions().len(), 4);
}

#[test]
fn a_captured_action_counts_its_open_alone_toward_a_deferred_catch_up_as_the_engine_does() {
    let mut h = genesis(ProtocolVersion::LATEST);
    holders(&mut h, 2);
    schedule(&mut h, dividend("monday", friday_close(), ex_open()));
    capture_at(&mut h, friday_close(), 2);
    assert_eq!(h.engine.corporate_actions()["monday"].holders, Some(2));
    // Rollovers fall every day, so each day adds one boundary to the catch-up, and the captured action its open
    // alone: its passed close is no boundary left to walk.
    let first_due = h.engine.next_rollover().expect("rollovers are scheduled");
    for days in 362..=368 {
        let mut engine = decoded(&h.engine);
        let ts = first_due + days * DAY_MS;
        let pending = engine.catch_up_pending(ts);
        let seq = engine.last_seq().expect("applied") + 1;
        let events = engine.apply(&Sequenced { seq, ts, cmd: Command::Tick }).expect("in sequence");
        let deferred = events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. }));
        assert_eq!(pending, deferred, "{days} days");
    }
}

#[test]
fn the_boundary_that_captures_walks_every_action_and_writes_only_its_own_holders() {
    let mut h = three_pending();
    h.advance_to(friday_close());
    let reads = reads_of(&mut h, Command::Tick);
    assert!(walked(&reads, Phase::Timeline, 3), "{reads:#?}");
    let written: Vec<_> = reads
        .iter()
        .filter(|(_, read)| read.collection == "corporate_holdings" && read.mode == ReadMode::Key)
        .filter_map(|(_, read)| read.key.clone())
        .collect();
    assert_eq!(written.len(), 2, "{written:?}");
    assert!(written.iter().all(|key| key.contains("\"monday\"")), "{written:?}");

    // Between the capture and its open, with the holders' leaves in the root, a quiet command, a price and a
    // scheduling each walk the three actions and read none of those leaves.
    h.advance(60_000);
    let quotes = (0..2)
        .map(|venue| SourceQuote {
            source: format!("venue{venue}"),
            mid: PRICE.parse().unwrap(),
            ts: h.ts,
            contract: None,
        })
        .collect();
    let later = dividend("later", ny(2026, 11, 5, 16, 0), ny(2026, 11, 6, 9, 30));
    let operator = Client { expires_at: h.ts + 60_000, ..Client::operator() };
    let nonce = h.engine.next_request_nonce(operator.account);
    let scheduling = h.admin_by(&operator, nonce, AdminCommand::ScheduleCorporateAction(later));
    for (command, phase) in [
        (Command::Tick, Phase::Timeline),
        (Command::Prices { market: AAPL, quotes }, Phase::Prices),
        (scheduling, Phase::Dispatch),
    ] {
        let reads = reads_of(&mut h, command);
        assert!(walked(&reads, phase, 3), "{phase:?}: {reads:#?}");
        assert!(!reads.iter().any(|(_, read)| read.collection == "corporate_holdings"), "{reads:#?}");
    }
    assert_eq!(h.engine.captured_quantities("monday").len(), 2);
    // The open pays the captured holders from their leaves, read as the action's range of them.
    h.advance_to(ex_open());
    let ranges = holder_ranges(&reads_of(&mut h, Command::Tick));
    assert!(!ranges.is_empty() && ranges.iter().all(|range| *range == ("\"monday\"".into(), 2)), "{ranges:?}");
    assert_eq!(h.engine.corporate_actions().len(), 3);

    // The next close captures the dividend's and the split's holders together, and at the open each action's reads of
    // its holders cover its own two, the other's two in their leaves beside them.
    capture_at(&mut h, next_friday_close(), 2);
    h.advance_to(next_ex_open());
    let ranges = holder_ranges(&reads_of(&mut h, Command::Tick));
    for id in ["next-cash", "next-split"] {
        assert!(ranges.contains(&(format!("\"{id}\""), 2)), "{id}: {ranges:?}");
    }
    assert!(ranges.iter().all(|(_, entries)| *entries == 2), "{ranges:?}");
    assert!(h.engine.corporate_actions().keys().eq(["later"]));
}

// ── Helpers ──

/// Applies `command` to the harness and, from the state before it, unit by unit, returning each read of each unit
/// with the phase it ran in.
fn reads_of(h: &mut Harness, command: Command) -> Vec<(Phase, Read)> {
    let mut engine: Engine = decoded(&h.engine);
    let events = h.cmd(command);
    let sequenced: Sequenced = h.log.last().expect("applied").clone();
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let (mut reads, mut released) = (Vec::new(), Vec::new());
    engine.rebuild_transients();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        released.extend(report.events);
        reads.extend(report.reads.reads.into_iter().map(|read| (report.phase, read)));
    }
    assert_eq!(released, events);
    reads
}

/// Each iteration of the holders' leaves among `reads`: the group it covered and how many entries.
fn holder_ranges(reads: &[(Phase, Read)]) -> Vec<(String, u64)> {
    let ranges = reads.iter().filter(|(_, read)| read.collection == "corporate_holdings");
    let ranges = ranges.filter(|(_, read)| read.mode == ReadMode::Iteration);
    ranges.map(|(_, read)| (read.key.clone().expect("an action's group"), read.entries)).collect()
}

/// Whether a unit of `phase` walked every one of `pending` corporate actions.
fn walked(reads: &[(Phase, Read)], phase: Phase, pending: u64) -> bool {
    reads.iter().any(|(at, read)| {
        *at == phase
            && read.collection == "corporate_actions"
            && read.mode == ReadMode::Iteration
            && read.entries == pending
    })
}
