//! The notes' terms: set in genesis or by a passed normal vote alone, within the version's bounds, and a change worse
//! for holders waiting out the cut notice while notes are outstanding.

use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::notes::{NoteTerms, NoteTermsSet, NotesAccrued};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;

use crate::common::notes::{
    DAY_MS, apply, governed, holder, pass, redeem, set_terms, subscribe, switch_rotation, terms, voting,
};
use crate::common::{Client, Harness, f};
use crate::opened;

type Build = fn() -> Harness;

fn refused(events: &[Event], reason: &str) {
    let found = matches!(events.last(), Some(Event::ProposalRefused { reason: r, .. }) if r.contains(reason));
    assert!(found, "{reason}: {events:?}");
}

#[test]
fn the_operator_and_the_node_never_set_or_start_the_notes_in_any_state() {
    let commands = [AdminCommand::SetNoteTerms(terms(50_000)), AdminCommand::InitNotes(terms(50_000))];
    let states: [(&str, Build); 5] = [
        ("before V95", || voting(ProtocolVersion::V93, "90000000")),
        ("V95 with rotation off", || voting(ProtocolVersion::V95, "90000000")),
        ("V95 with rotation on and no set", || {
            let mut h = voting(ProtocolVersion::V95, "90000000");
            switch_rotation(&mut h, true);
            h
        }),
        ("V95 while votes govern", || governed(ProtocolVersion::V95, "90000000")),
        ("V95 with notes a vote opened", || {
            let mut h = governed(ProtocolVersion::V95, "90000000");
            set_terms(&mut h, 1, terms(30_000));
            h
        }),
    ];
    for (state, build) in states {
        for command in &commands {
            let mut h = build();
            let before = h.engine.notes().map(|notes| notes.terms.clone());
            let nonce = h.engine.next_request_nonce(Client::operator().account);
            let signed = h.operate(command.clone());
            assert!(matches!(signed.last(), Some(Event::AdminRejected { .. })), "{state}: {signed:?}");
            assert_eq!(h.engine.next_request_nonce(Client::operator().account), nonce + 1, "{state}: nonce spent");
            let unsigned = h.cmd(Command::Admin(command.clone()));
            assert!(matches!(unsigned.last(), Some(Event::AdminRejected { .. })), "{state}: {unsigned:?}");
            assert_eq!(h.engine.notes().map(|notes| notes.terms.clone()), before, "{state}");
        }
    }
}

#[test]
fn the_fast_path_refuses_the_terms_and_before_v95_no_vote_carries_them() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    refused(&pass(&mut h, 30, true, &AdminCommand::SetNoteTerms(terms(30_000))), "the fast path takes only");
    let mut before = governed(ProtocolVersion::V93, "90000000");
    refused(&pass(&mut before, 31, false, &AdminCommand::SetNoteTerms(terms(30_000))), "a normal vote changes only");
    // Only the node starts the notes, in genesis: no vote carries `InitNotes`.
    refused(&pass(&mut h, 32, false, &AdminCommand::InitNotes(terms(30_000))), "a normal vote changes only");
    assert!(h.engine.notes().is_none() && before.engine.notes().is_none());
    assert!(h.engine.governance().pending.is_empty() && h.engine.governance().restrictions.is_empty());
}

#[test]
fn a_vote_starts_the_notes_seven_days_after_it_is_logged_and_terms_outside_the_bounds_are_refused_when_mirrored() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    let outside = [
        NoteTerms { coupon_bps: 2_001, ..terms(30_000) },
        NoteTerms { tier_boosts_bps: vec![500, 400], ..terms(30_000) },
        NoteTerms { coverage_bps: 50_001, ..terms(30_000) },
        NoteTerms { redemption_notice_ms: 6 * DAY_MS, ..terms(30_000) },
        NoteTerms { cut_notice_ms: 28 * DAY_MS, ..terms(30_000) },
    ];
    for (proposal, terms) in (10..).zip(outside) {
        let events = pass(&mut h, proposal, false, &AdminCommand::SetNoteTerms(terms));
        assert!(matches!(events.last(), Some(Event::ProposalRefused { .. })), "{events:?}");
    }
    let command = AdminCommand::SetNoteTerms(terms(30_000));
    let logged = h.ts;
    let events = pass(&mut h, 20, false, &command);
    assert_eq!(events.last(), Some(&Event::ProposalScheduled { proposal: 20, applies_at: logged + NOTICE_MS }));
    h.advance(NOTICE_MS - 1);
    assert!(matches!(apply(&mut h, 20, &command).last(), Some(Event::AdminRejected { .. })));
    assert!(h.engine.notes().is_none(), "nothing starts before the notice has run");
    h.advance(1);
    let events = apply(&mut h, 20, &command);
    let set = Event::NoteTermsSet(NoteTermsSet { terms: terms(30_000), applies_at: None });
    assert!(events.contains(&set) && events.last() == Some(&Event::AdminApplied), "{events:?}");
    assert_eq!(h.engine.notes().map(|notes| &notes.terms), Some(&terms(30_000)));
}

#[test]
fn init_notes_starts_them_only_in_genesis_before_anything_is_credited() {
    let mut h = fresh();
    let events = h.cmd(Command::Admin(AdminCommand::InitNotes(NoteTerms { coupon_bps: 2_001, ..terms(0) })));
    assert!(matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("coupon")), "{events:?}");
    let events = h.cmd(Command::Admin(AdminCommand::InitNotes(terms(0))));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    let again = h.cmd(Command::Admin(AdminCommand::InitNotes(terms(0))));
    assert!(matches!(again.last(), Some(Event::AdminRejected { reason }) if reason.contains("already")), "{again:?}");

    // Once anything is credited, genesis is over.
    let mut credited = fresh();
    credited.cmd(Command::HouseCapital { amount: f("1000"), chain_ref: "genesis".into() });
    let events = credited.cmd(Command::Admin(AdminCommand::InitNotes(terms(0))));
    assert!(matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("genesis")), "{events:?}");
}

#[test]
fn a_change_worse_for_holders_waits_out_the_cut_notice_and_a_better_one_applies_at_once() {
    let (mut h, _lp) = opened(0x51, "1000000");
    let cut = NoteTerms { coupon_bps: 400, ..terms(30_000) };
    let events = set_terms(&mut h, 2, cut.clone());
    let applies_at = h.ts + 35 * DAY_MS;
    let waiting = Event::NoteTermsSet(NoteTermsSet { terms: cut.clone(), applies_at: Some(applies_at) });
    assert!(events.contains(&waiting), "{events:?}");
    assert_eq!(h.engine.notes().unwrap().terms.coupon_bps, 500, "the coupon in force stays until the cut notice runs");

    // A better change applies at once and replaces the waiting cut.
    let raise = NoteTerms { coupon_bps: 600, ..terms(30_000) };
    let events = set_terms(&mut h, 3, raise.clone());
    let set = Event::NoteTermsSet(NoteTermsSet { terms: raise.clone(), applies_at: None });
    assert!(events.contains(&set), "{events:?}");
    assert!(h.engine.notes().unwrap().waiting.is_none());

    // A cut voted again waits from its own application, and applies with the first command past its time.
    set_terms(&mut h, 4, cut.clone());
    let applies_at = h.ts + 35 * DAY_MS;
    h.advance_to(applies_at - 1);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.notes().unwrap().terms.coupon_bps, 600);
    h.advance_to(applies_at);
    let events = h.cmd(Command::Tick);
    assert!(events.contains(&Event::NoteTermsSet(NoteTermsSet { terms: cut.clone(), applies_at: None })), "{events:?}");
    let notes = h.engine.notes().unwrap();
    assert_eq!((notes.terms.coupon_bps, notes.waiting.is_none()), (400, true));
    // Every holding accrued to the cut's time under the coupon it replaced.
    assert!(notes.holdings().values().all(|holding| holding.accrued_to == applies_at));
}

#[test]
fn a_waiting_change_applies_before_the_command_that_reaches_its_time_acts() {
    let (mut h, lp) = opened(0x52, "1000000");
    let longer = NoteTerms { redemption_notice_ms: 30 * DAY_MS, ..terms(30_000) };
    set_terms(&mut h, 2, longer.clone());
    let applies_at = h.ts + 35 * DAY_MS;
    // The first command at the change's time is a redemption, which the longer notice already governs.
    h.advance_to(applies_at);
    let events = redeem(&mut h, &lp, "100000");
    let set =
        events.iter().position(|e| *e == Event::NoteTermsSet(NoteTermsSet { terms: longer.clone(), applies_at: None }));
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    assert!(set.is_some_and(|set| set + 1 < events.len()), "{events:?}");
    assert_eq!(queued.due, applies_at + 30 * DAY_MS);
    // The holding accrued to the change's time under the coupon it replaced, and not past it.
    assert_eq!(h.engine.notes().unwrap().holdings()[&lp.account].accrued_to, applies_at);
}

#[test]
fn an_epoch_close_before_a_waiting_change_accrues_under_the_terms_then_in_force() {
    let (mut h, lp) = opened(0x53, "1000000");
    crate::common::notes::close_due(&mut h);
    let cut = NoteTerms { coupon_bps: 0, ..terms(30_000) };
    set_terms(&mut h, 2, cut.clone());
    let applies_at = h.ts + 35 * DAY_MS;
    let held = h.engine.notes().unwrap().holdings()[&lp.account];
    // One command long after the cut's time closes the epochs since, the first of them ending before it.
    h.advance_to(applies_at + 3 * DAY_MS);
    let events = crate::common::notes::close_due(&mut h);
    let accruals: Vec<NotesAccrued> = events
        .iter()
        .filter_map(|e| if let Event::NotesAccrued(accrual) = e { Some(*accrual) } else { None })
        .collect();
    let (first, last) = (accruals[0], accruals[accruals.len() - 1]);
    assert!(first.until < applies_at, "{first:?}");
    assert!(first.accrued.is_positive() && first.claims == held.claim + first.accrued, "{first:?}");
    // The close whose epoch takes in the cut's time accrues to it under the old coupon, and none after it accrues.
    assert!(last.until >= applies_at && last.until < applies_at + DAY_MS, "{accruals:?}");
    let notes = h.engine.notes().unwrap();
    assert_eq!((notes.terms.coupon_bps, notes.claims), (0, last.claims));
}

#[test]
fn a_cut_waits_until_the_last_queued_redemption_is_due() {
    // Notices of 90 and 91 days, then a vote shortening them to 7 and 8, which waits the 91.
    let mut h = governed(ProtocolVersion::V95, "90000000");
    let long = NoteTerms { redemption_notice_ms: 90 * DAY_MS, cut_notice_ms: 91 * DAY_MS, ..terms(30_000) };
    set_terms(&mut h, 1, long.clone());
    let lp = holder(&mut h, 0x54, "1001000");
    subscribe(&mut h, &lp, "1000000");
    let short = NoteTerms { redemption_notice_ms: 7 * DAY_MS, cut_notice_ms: 8 * DAY_MS, ..long };
    set_terms(&mut h, 2, short.clone());
    let switch = h.ts + 91 * DAY_MS;
    // A redemption asked a minute before the switch is due 90 days on.
    h.advance_to(switch - 60_000);
    let events = redeem(&mut h, &lp, "1000");
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    let due = queued.due;
    h.advance_to(switch);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.notes().unwrap().terms, short);
    // A coupon cut then waits past its 8-day notice, until that redemption is due.
    let cut = NoteTerms { coupon_bps: 400, ..short };
    let events = set_terms(&mut h, 3, cut.clone());
    assert!(h.ts + 8 * DAY_MS < due, "the queue's horizon is the later");
    assert!(events.contains(&Event::NoteTermsSet(NoteTermsSet { terms: cut, applies_at: Some(due) })), "{events:?}");
}

#[test]
fn with_no_notes_outstanding_a_cut_applies_at_once() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let cut = NoteTerms { coupon_bps: 100, coverage_bps: 50_000, ..terms(30_000) };
    let events = set_terms(&mut h, 2, cut.clone());
    let set = Event::NoteTermsSet(NoteTermsSet { terms: cut.clone(), applies_at: None });
    assert!(events.contains(&set), "{events:?}");
    assert_eq!(h.engine.notes().unwrap().terms, cut);
}

/// An engine that has recorded its client auth and operator and activated `V95`, as a node's does before genesis.
fn fresh() -> Harness {
    let mut h = Harness::empty();
    let auth = engine_core::auth::ClientAuth::Eip712 { chain_id: crate::common::CHAIN_ID, vault: crate::common::VAULT };
    h.admin(AdminCommand::SetClientAuth(auth));
    h.admin(AdminCommand::SetOperator(crate::common::operator()));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V95 });
    h
}
