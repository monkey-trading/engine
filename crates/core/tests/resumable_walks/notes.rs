//! The senior notes' accrual one holding a unit: to an epoch's end before the command acts, to the time of a waiting
//! change of terms before it is in force, and to now before terms a vote sets at once.

use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::notes::{NoteTerms, NoteTermsSet};
use engine_core::protocol::ProtocolVersion;

use crate::common::micro::{Stepped, replay_both_ways};
use crate::common::notes::{close_due, governed, holder, set_terms, subscribe, terms, vote_in};
use crate::common::{Client, Harness};

/// Notes open at k = 3 under the latest version, `holders` clients each holding 1,000 USD of them.
pub fn held(holders: u8) -> (Harness, Vec<Client>) {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let mut clients = Vec::new();
    for n in 0..holders {
        let lp = holder(&mut h, 0x80 + n, "2000");
        let events = subscribe(&mut h, &lp, "1000");
        assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
        clients.push(lp);
    }
    (h, clients)
}

/// The commands of `stepped` whose events hold one `matching`, with their events.
fn commands_with(stepped: &[Stepped], matching: impl Fn(&Event) -> bool) -> Vec<&Stepped> {
    stepped.iter().filter(|command| command.events.iter().any(&matching)).collect()
}

#[test]
fn each_holding_accrues_to_an_epochs_end_one_a_unit_before_the_command_acts() {
    let (mut h, clients) = held(5);
    close_due(&mut h);
    let stepped = replay_both_ways(&h.log);
    let accruing = commands_with(&stepped, |event| matches!(event, Event::NotesAccrued(_)));
    let last = accruing.last().expect("an epoch's end accrued the holdings");
    let epochs = last.events.iter().filter(|event| matches!(event, Event::NotesAccrued(_))).count();
    // Each epoch's end takes a unit a holding and one that finds none left and ends the epoch, and a last unit finds no
    // epoch's end left.
    assert_eq!(last.units_in(Phase::NotesSettle), epochs * (clients.len() + 1) + 1, "{epochs} epochs' ends");
    // The close that follows finds every holding accrued.
    let closing = commands_with(&stepped, |event| matches!(event, Event::DistributionEpochClosed { .. }));
    let close = closing.last().expect("the epoch closed");
    assert!(close.events.iter().all(|event| !matches!(event, Event::NotesAccrued(_))));
}

#[test]
fn terms_a_vote_sets_at_once_wait_for_every_holding_to_accrue_one_a_unit() {
    let (mut h, clients) = held(4);
    // A higher coupon is no worse for holders, so it is in force once the holdings have accrued under the old one.
    let better = NoteTerms { coupon_bps: 600, ..terms(30_000) };
    vote_in(&mut h, 2, &AdminCommand::SetNoteTerms(better.clone()));
    assert_eq!(h.engine.notes().expect("the notes are open").terms, better);
    let stepped = replay_both_ways(&h.log);
    let set = NoteTermsSet { terms: better, applies_at: None };
    let applying = commands_with(&stepped, |event| *event == Event::NoteTermsSet(set.clone()));
    let [applied] = applying[..] else { panic!("one command sets them: {}", applying.len()) };
    // A unit a holding, the first after the proposal is taken, and one that finds none and sets the terms.
    assert_eq!(applied.units_in(Phase::Dispatch), clients.len() + 1);
}

#[test]
fn a_waiting_change_of_terms_is_in_force_once_every_holding_has_accrued_to_its_time_one_a_unit() {
    let (mut h, clients) = held(3);
    // A lower coupon is worse for holders: it waits out the 35-day cut notice.
    let worse = NoteTerms { coupon_bps: 400, ..terms(30_000) };
    let events = vote_in(&mut h, 2, &AdminCommand::SetNoteTerms(worse.clone()));
    let applies_at = events
        .iter()
        .find_map(|event| match event {
            Event::NoteTermsSet(NoteTermsSet { applies_at, .. }) => *applies_at,
            _ => None,
        })
        .expect("the change waits");
    h.advance_to(applies_at);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    h.cmd(Command::Tick);
    assert_eq!(h.engine.notes().expect("the notes are open").terms, worse);
    let stepped = replay_both_ways(&h.log);
    let set = NoteTermsSet { terms: worse, applies_at: None };
    let applying = commands_with(&stepped, |event| *event == Event::NoteTermsSet(set.clone()));
    let [applied] = applying[..] else { panic!("one command puts it in force: {}", applying.len()) };
    // The holdings accrue to the change's time, then to each epoch's end the command reaches after it.
    let epochs = applied.events.iter().filter(|event| matches!(event, Event::NotesAccrued(_))).count();
    assert!(applied.units_in(Phase::NotesSettle) >= (epochs + 1) * clients.len(), "{epochs} epochs' ends");
}
