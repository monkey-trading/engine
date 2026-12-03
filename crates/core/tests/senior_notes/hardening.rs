//! From `V100`: a subscription refused while staking is not initialised, an epoch's excess that leaves what the
//! notes are owed out of NAV out whole, and the accrual of a long gap's epochs in bounded commands.

use alloy_primitives::B256;
use engine_core::Fixed;
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::notes::{MAX_NOTE_EPOCHS_PER_COMMAND, NoteTerms};
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakingConfig;
use engine_core::types::{Millis, Side};

use crate::common::close_spread::{source_key, trade};
use crate::common::notes::{DAY_MS, governed, holder, redeem_whole, rejection, set_terms, subscribe, terms};
use crate::common::{BTC, CHAIN_ID, Client, Harness, VAULT, f, operator};

/// Notes open at k = 3 from genesis with no staking, at `version`, and a holder of 5,000 USD.
fn without_staking(version: ProtocolVersion) -> (Harness, Client) {
    let mut h = Harness::empty();
    h.admin(AdminCommand::SetClientAuth(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT }));
    h.admin(AdminCommand::SetOperator(operator()));
    h.admin(AdminCommand::ActivateProtocol { version });
    h.admin(AdminCommand::InitNotes(terms(30_000)));
    h.cmd(Command::HouseCapital { amount: f("100000000"), chain_ref: "genesis".into() });
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * DAY_MS }));
    let lp = holder(&mut h, 0xa1, "5000");
    (h, lp)
}

#[test]
fn a_subscription_is_refused_while_staking_is_not_initialised_and_pays_its_coupon_once_it_is() {
    let (mut h, lp) = without_staking(ProtocolVersion::V100);
    assert!(rejection(&subscribe(&mut h, &lp, "1000")).contains("until staking is initialised"));
    assert!(h.engine.notes().unwrap().holdings().is_empty());
    assert_eq!(h.balance(lp.account), f("5000"));
    assert_eq!(h.engine.notes_capacity(), f("0"), "no capacity is read where no subscription is accepted");

    h.operator_admin(AdminCommand::InitStaking(StakingConfig {
        liquidity_floor: f("1000"),
        epoch_ms: DAY_MS,
        start_ms: h.ts,
        cooldown_ms: 3 * DAY_MS,
    }));
    assert!(h.engine.notes_capacity().is_positive());
    let events = subscribe(&mut h, &lp, "1000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
    // A whole redemption across its 28-day notice takes the coupon each day's end accrued.
    let events = redeem_whole(&mut h, &lp, "1000");
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    h.advance_to(queued.due);
    // A node's ticks first accrue the 28 epochs in bounded commands.
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    let events = h.cmd(Command::Tick);
    let paid = events.iter().find_map(|e| if let Event::NotesRedeemed(paid) = e { Some(*paid) } else { None });
    let paid = paid.unwrap_or_else(|| panic!("paid at its due time: {events:?}"));
    assert!(paid.paid > f("1000"), "{paid:?}");
    assert_eq!(h.engine.notes().unwrap().accrued_epochs, 28);
}

#[test]
fn before_v100_a_subscription_is_accepted_with_no_staking_and_accrues_nothing() {
    let (mut h, lp) = without_staking(ProtocolVersion::V98);
    assert!(h.engine.notes_capacity().is_positive());
    let events = subscribe(&mut h, &lp, "1000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
    h.advance(60 * DAY_MS);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.notes().unwrap().claims, f("1000"));
}

/// Notes of 3,000,000 USD claims at a floor of 0.001 USD, written down by a trader's win to a house NAV of about
/// 1,500,000 USD whose rounding dust is more than the floor: where a note's value, rounded down to nine decimals, holds
/// back less than the notes are owed out of NAV.
fn written_down_with_dust(version: ProtocolVersion) -> Harness {
    let mut h = governed(version, "0.001");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0xb1, "3001000");
    let events = subscribe(&mut h, &lp, "3000000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
    let trader = holder(&mut h, 0xb2, "10000000");
    h.price(BTC, "100000");
    // A size of four decimals moves NAV by amounts that are not whole steps of a note's value, whose rounding then
    // leaves different dust with each price.
    let events = trade(&mut h, &trader, BTC, Side::Buy, "500.0001", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let claims = h.engine.notes().unwrap().claims;
    // The win takes NAV from over the claims to under them near 301,000; from there each price lands the dust anywhere in
    // a note's value's step of 0.003 USD.
    for price in 300_000..306_000 {
        h.price(BTC, &price.to_string());
        let nav = h.engine.house_nav();
        if nav.is_positive() && nav < claims && nav - h.engine.notes_value() > f("0.002") {
            return h;
        }
    }
    panic!(
        "no price leaves the notes' rounding dust above the floor: NAV {} against claims {claims}",
        h.engine.house_nav()
    );
}

#[test]
fn the_excess_leaves_what_the_notes_are_owed_out_of_nav_whole_from_v100() {
    let h = written_down_with_dust(ProtocolVersion::V100);
    let (nav, claims) = (h.engine.house_nav(), h.engine.notes().unwrap().claims);
    assert!(nav < claims && h.engine.junior_nav().is_zero(), "the junior equity is gone");
    assert!(nav > h.engine.notes_value(), "the notes' value rounds down");
    assert_eq!(h.engine.distributable_excess(), Some(Fixed::ZERO), "no rounding dust of the notes is distributed");

    // Before `V100` the rounded value was held back, and the dust above the floor was distributed.
    let before = written_down_with_dust(ProtocolVersion::V98);
    assert!(before.engine.distributable_excess().unwrap().is_positive(), "{:?}", before.engine.distributable_excess());
}

/// The harness with notes held, a mirror frontier ten epochs ahead of it and the clock ten epochs on, at `version`.
fn after_a_gap(version: ProtocolVersion) -> Harness {
    let mut h = governed(version, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0xc1, "2001000");
    let events = subscribe(&mut h, &lp, "2000000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
    let end = h.ts + 10 * DAY_MS;
    let progress = Command::StakingProgress {
        block: h.log.len() as u64,
        block_hash: B256::repeat_byte(9),
        block_time: Some(end),
        named_turn: None,
    };
    let events = h.cmd(progress);
    assert!(!events.iter().any(|e| matches!(e, Event::AdminRejected { .. })), "{events:?}");
    h.advance_to(end + 1);
    h
}

fn accruals(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::NotesAccrued(_))).count()
}

fn closes(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::DistributionEpochClosed { .. })).count()
}

fn deferred(events: &[Event]) -> Option<Millis> {
    events.iter().find_map(|e| if let Event::CatchUpDeferred { due } = e { Some(*due) } else { None })
}

#[test]
fn a_gap_of_epochs_accrues_in_bounded_commands_and_no_close_sees_a_partly_accrued_epoch() {
    let mut h = after_a_gap(ProtocolVersion::V100);
    let config = h.engine.staking().unwrap().config;
    let behind = |h: &Harness| config.epochs_elapsed(h.ts) - h.engine.notes().unwrap().accrued_epochs;
    assert_eq!(behind(&h), 10);
    let start = h.engine.notes().unwrap().accrued_epochs;
    let bound = MAX_NOTE_EPOCHS_PER_COMMAND as usize;
    let mut walked = Vec::new();
    while h.engine.catch_up_pending(h.ts) {
        let events = h.cmd(Command::Tick);
        let due = deferred(&events).expect("a command past more epochs than the bound is deferred");
        assert_eq!(due, config.epoch_end(h.engine.notes().unwrap().accrued_epochs), "{events:?}");
        assert_eq!((accruals(&events), closes(&events)), (bound, 0), "{events:?}");
        walked.push(h.engine.notes().unwrap().accrued_epochs - start);
    }
    assert_eq!(walked, [4, 8]);
    // The bound's own remainder: the command accrues the rest and closes every epoch due, in turn, on whole claims.
    let events = h.cmd(Command::Tick);
    let closed = closes(&events);
    assert!(deferred(&events).is_none(), "{events:?}");
    assert_eq!(accruals(&events), 2, "{events:?}");
    assert!(closed > 0, "{events:?}");
    assert_eq!(behind(&h), 0);

    // The coupon compounds as it does when one command accrues every epoch.
    let mut whole = after_a_gap(ProtocolVersion::V98);
    let events = whole.cmd(Command::Tick);
    assert_eq!(accruals(&events), 10, "{events:?}");
    assert_eq!(closes(&events), closed, "the same epochs close");
    assert_eq!(h.engine.notes().unwrap().claims, whole.engine.notes().unwrap().claims);
    assert_eq!(h.engine.notes().unwrap().holdings(), whole.engine.notes().unwrap().holdings());
}

#[test]
fn a_command_past_exactly_the_bounds_epochs_is_not_deferred() {
    let mut h = governed(ProtocolVersion::V100, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0xc2, "2001000");
    subscribe(&mut h, &lp, "2000000");
    let config = h.engine.staking().unwrap().config;
    let start = h.engine.notes().unwrap().accrued_epochs;
    h.advance_to(config.epoch_end(start + MAX_NOTE_EPOCHS_PER_COMMAND - 1));
    assert!(!h.engine.catch_up_pending(h.ts));
    let events = h.cmd(Command::Tick);
    assert!(deferred(&events).is_none(), "{events:?}");
    assert_eq!(accruals(&events), MAX_NOTE_EPOCHS_PER_COMMAND as usize);
    // One epoch more is deferred, accrues the bound's worth and leaves the last for the next command.
    h.advance_to(config.epoch_end(start + 2 * MAX_NOTE_EPOCHS_PER_COMMAND));
    assert!(h.engine.catch_up_pending(h.ts));
    let events = h.cmd(Command::Tick);
    assert!(deferred(&events).is_some(), "{events:?}");
    assert!(!h.engine.catch_up_pending(h.ts));
}

#[test]
fn a_change_of_terms_waiting_inside_a_gap_applies_between_the_epochs_as_it_does_in_one_command() {
    let run = |version: ProtocolVersion| {
        let mut h = governed(version, "90000000");
        set_terms(&mut h, 1, terms(30_000));
        let lp = holder(&mut h, 0xc3, "2001000");
        subscribe(&mut h, &lp, "2000000");
        // A cut waits out its notice, which falls inside the gap.
        set_terms(&mut h, 2, NoteTerms { coupon_bps: 300, ..terms(30_000) });
        let applies_at = h.engine.notes().unwrap().waiting.as_ref().expect("the cut waits").applies_at;
        h.advance_to(applies_at + 3 * DAY_MS);
        let mut events = Vec::new();
        while h.engine.catch_up_pending(h.ts) {
            events.extend(h.cmd(Command::Tick));
        }
        events.extend(h.cmd(Command::Tick));
        let notes = h.engine.notes().unwrap();
        assert!(notes.waiting.is_none() && notes.terms.coupon_bps == 300, "the cut applied");
        let kept = |event: &&Event| matches!(event, Event::NotesAccrued(_) | Event::NoteTermsSet(_));
        (events.iter().filter(kept).cloned().collect::<Vec<_>>(), notes.claims)
    };
    let (bounded, claims) = run(ProtocolVersion::V100);
    let (whole, whole_claims) = run(ProtocolVersion::V98);
    assert!(bounded.iter().any(|event| matches!(event, Event::NoteTermsSet(_))), "{bounded:?}");
    assert_eq!(bounded, whole, "each epoch accrues under the terms in force at its end");
    assert_eq!(claims, whole_claims);
}

#[test]
fn a_benchmark_snapshot_stamped_past_epochs_the_notes_have_yet_to_accrue_is_applied_and_deferred() {
    let mut h = after_a_gap(ProtocolVersion::V100);
    let events = h.operate(crate::common::launch_book::benchmark_batch(&h));
    let [.., deferral, outcome] = events.as_slice() else { panic!("{events:?}") };
    assert!(matches!(deferral, Event::CatchUpDeferred { .. }), "{events:?}");
    assert_eq!(
        outcome,
        &Event::AdminApplied,
        "the snapshot's outcome follows the deferral, which the sequencer drains on"
    );
    assert_eq!(closes(&events), 0, "{events:?}");
}

#[test]
fn a_command_at_the_end_of_an_epoch_the_notes_have_yet_to_accrue_to_carries_a_mass_event() {
    let mut h = governed(ProtocolVersion::V100, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0xc4, "2001000");
    subscribe(&mut h, &lp, "2000000");
    let config = h.engine.staking().unwrap().config;
    let epoch_end = |h: &Harness| config.epoch_end(h.engine.notes().unwrap().accrued_epochs);
    // The daily rollover is a mass event too: go past it, so the epoch's end falls before the next.
    while h.engine.next_rollover().is_some_and(|rollover| rollover <= epoch_end(&h)) {
        h.advance_to(h.engine.next_rollover().unwrap());
        h.cmd(Command::Tick);
    }
    let end = epoch_end(&h);
    assert!(h.engine.next_rollover().is_some_and(|rollover| rollover > end));
    assert!(!h.engine.mass_event_due(end - 1));
    assert!(h.engine.mass_event_due(end), "the first command at the epoch's end accrues every holding");
}

#[test]
fn an_activation_and_a_turn_taken_while_the_notes_are_behind_accrue_their_share_and_are_not_deferred() {
    let mut h = after_a_gap(ProtocolVersion::V100);
    assert!(h.engine.catch_up_pending(h.ts));
    // The sequencer stamps an activation with no drain before it and a turn taken with none either, so the engine
    // answers each with its own outcome, never a deferral the sequencer would refuse; no close runs in either.
    let before = h.engine.notes().unwrap().accrued_epochs;
    let activation = h.cmd(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V100 }));
    assert!(matches!(activation.last(), Some(Event::AdminRejected { .. })), "{activation:?}");
    assert!(deferred(&activation).is_none() && closes(&activation) == 0, "{activation:?}");
    assert_eq!(h.engine.notes().unwrap().accrued_epochs, before + MAX_NOTE_EPOCHS_PER_COMMAND);
    let turn = h.cmd(Command::TurnTaken { turn: 1, release: B256::repeat_byte(1) });
    assert!(matches!(turn.last(), Some(Event::TurnTakenRejected { .. })), "{turn:?}");
    assert!(deferred(&turn).is_none() && closes(&turn) == 0, "{turn:?}");
    assert_eq!(h.engine.notes().unwrap().accrued_epochs, before + 2 * MAX_NOTE_EPOCHS_PER_COMMAND);
}
