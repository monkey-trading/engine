//! Redemptions: the whole claim or a part of it, queued after the notice in ticket order, paid on the claim as last
//! accrued at a note's value then while house cash covers it, at most 64 a command.

use engine_core::Fixed;
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::fixed::Rounding;
use engine_core::notes::{MAX_PAYMENTS_PER_COMMAND, NoteTerms, NotesRedeemed};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{fund, trade};
use crate::common::notes::{DAY_MS, governed, holder, redeem, redeem_whole, rejection, set_terms, subscribe, terms};
use crate::common::{BTC, Client, Harness, f};
use crate::flows::{compounded, redeemed};
use crate::opened;

#[test]
fn a_redemption_is_paid_after_its_notice_at_a_notes_value_then_in_ticket_order() {
    let (mut h, first) = opened(0x68, "2000000");
    let second = holder(&mut h, 0x69, "1001000");
    subscribe(&mut h, &second, "1000000");
    h.price(BTC, "100000");
    let queued = redeem(&mut h, &first, "500000");
    assert!(matches!(queued.last(), Some(Event::NotesRedemptionQueued(_))), "{queued:?}");
    assert!(rejection(&redeem(&mut h, &first, "100")).contains("already queued"));
    let due = h.ts + 28 * DAY_MS;
    let claim = h.engine.notes().unwrap().holdings()[&second.account].claim;
    redeem(&mut h, &second, &claim.to_string());

    h.advance_to(due - 1);
    let events = h.cmd(Command::Tick);
    assert!(!events.iter().any(|e| matches!(e, Event::NotesRedeemed(_))), "nothing is paid before it is due");
    let balance = h.balance(first.account);
    h.advance_to(due + DAY_MS);
    let events = h.cmd(Command::Tick);
    let paid: Vec<&NotesRedeemed> =
        events.iter().filter_map(|e| if let Event::NotesRedeemed(paid) = e { Some(paid) } else { None }).collect();
    assert_eq!(
        paid.iter().map(|p| (p.ticket, p.account)).collect::<Vec<_>>(),
        [(0, first.account), (1, second.account)]
    );
    assert_eq!((paid[0].amount, paid[0].value, paid[0].paid), (f("500000"), Fixed::ONE, f("500000")));
    assert_eq!(h.balance(first.account), balance + f("500000"));
    // The whole claim takes the coupon it accrued while it waited, and the holding is gone.
    assert!(paid[1].amount >= claim && paid[1].claim.is_zero(), "{:?}", paid[1]);
    let notes = h.engine.notes().unwrap();
    assert!(!notes.holdings().contains_key(&second.account) && notes.queue().is_empty());
    assert_eq!(notes.claims, notes.holdings()[&first.account].claim);
    h.assert_conserved(f("0"));
}

#[test]
fn a_redemption_needs_a_holding_and_at_least_the_minimum_or_the_whole_claim() {
    let (mut h, lp) = opened(0x6a, "1000");
    let other = holder(&mut h, 0x6b, "1000");
    assert!(rejection(&redeem(&mut h, &other, "100")).contains("holds no notes"));
    assert!(rejection(&redeem(&mut h, &lp, "9")).contains("at least 10"));
    // An amount past the claim asks for the whole claim.
    let events = redeem(&mut h, &lp, "1000.1");
    assert!(matches!(events.last(), Some(Event::NotesRedemptionQueued(q)) if q.amount == f("1000")), "{events:?}");
    assert!(h.engine.notes().unwrap().queue().values().all(|queued| queued.whole));
}

#[test]
fn a_redemption_of_the_claim_as_last_accrued_takes_the_coupon_it_accrues_while_it_waits_and_leaves_nothing() {
    let (mut h, lp) = opened(0x70, "1000000");
    // Half a day on, the claim a client reads is the one its subscription left, short of the coupon since.
    h.advance(DAY_MS / 2);
    let shown = h.engine.notes().unwrap().holdings()[&lp.account].claim;
    let events = redeem(&mut h, &lp, &shown.to_string());
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    let queued = *queued;
    let held = h.engine.notes().unwrap().holdings()[&lp.account];
    assert!(held.claim > shown && queued.amount == held.claim, "{queued:?} against {held:?}");
    h.advance_to(queued.due);
    let paid = redeemed(&h.cmd(Command::Tick)).expect("paid at its due time");
    // The claim with the coupon of each epoch's end it waited through, and none since the last.
    let claim = compounded(&h, held.claim, held.accrued_to, queued.due);
    assert!(claim > held.claim);
    assert_eq!((paid.amount, paid.paid, paid.claim), (claim, claim, Fixed::ZERO));
    assert!(h.engine.notes().unwrap().holdings().is_empty());
}

#[test]
fn a_whole_redemption_read_before_an_epochs_end_takes_the_claim_with_that_epochs_coupon() {
    let (mut h, lp) = opened(0x7f, "1000000");
    let shown = h.engine.notes().unwrap().holdings()[&lp.account].claim;
    // The account read before the epoch's end; the request after it, which accrues the claim first.
    let config = h.engine.staking().unwrap().config;
    h.advance_to(config.epoch_end(config.epochs_elapsed(h.ts)));
    let events = redeem_whole(&mut h, &lp, &shown.to_string());
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    let claim = h.engine.notes().unwrap().holdings()[&lp.account].claim;
    assert!(claim > shown && queued.amount == claim, "{queued:?} against {shown}");
    assert!(h.engine.notes().unwrap().queue().values().all(|queued| queued.whole));
    // Without `whole` the same amount is a part of the claim.
    let other = holder(&mut h, 0x80, "1001000");
    subscribe(&mut h, &other, "1000000");
    let shown = h.engine.notes().unwrap().holdings()[&other.account].claim;
    h.advance_to(config.epoch_end(config.epochs_elapsed(h.ts)));
    let events = redeem(&mut h, &other, &shown.to_string());
    assert!(matches!(events.last(), Some(Event::NotesRedemptionQueued(q)) if q.amount == shown), "{events:?}");
}

#[test]
fn an_account_with_a_redemption_queued_subscribes_no_more_until_it_is_paid() {
    let (mut h, lp) = opened(0x71, "1000");
    fund(&mut h, &lp, "100000");
    redeem(&mut h, &lp, "1000");
    assert!(rejection(&subscribe(&mut h, &lp, "100000")).contains("redemption of the account's notes is queued"));
    h.advance(28 * DAY_MS);
    assert!(redeemed(&h.cmd(Command::Tick)).is_some());
    let events = subscribe(&mut h, &lp, "100000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
}

#[test]
fn a_due_redemption_house_cash_cannot_pay_waits_with_its_coupon_whole_and_is_paid_once_cash_comes_in() {
    let (mut h, lp) = opened(0x73, "10000000");
    let (winner, loser) = (holder(&mut h, 0x74, "20000000"), holder(&mut h, 0x75, "220000000"));
    h.price(BTC, "100000");
    for (client, side) in [(&winner, Side::Buy), (&loser, Side::Sell)] {
        let events = trade(&mut h, client, BTC, side, "500", "100000");
        assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    }
    let events = redeem(&mut h, &lp, "10000000");
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    let due = queued.due;
    let held = h.engine.notes().unwrap().holdings()[&lp.account];
    let claim_at = |h: &Harness| compounded(h, held.claim, held.accrued_to, h.ts);
    // The winner takes 150,000,000 USD out of house cash while the loser's loss stays open: house NAV covers the
    // claim and house cash does not.
    h.advance_to(due - DAY_MS);
    h.price(BTC, "400000");
    let events = trade(&mut h, &winner, BTC, Side::Sell, "500", "400000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    assert!(h.engine.house_cash() < held.claim && h.engine.note_value() == Fixed::ONE);
    assert_eq!(h.engine.notes_redemption_held(), None, "a redemption not yet due is not held");
    h.advance_to(due);
    for _ in 0..5 {
        assert!(redeemed(&h.cmd(Command::Tick)).is_none(), "nothing is paid past house cash");
        let held_head = h.engine.notes_redemption_held().expect("the due head waits for house cash");
        assert_eq!((held_head.ticket, held_head.account, held_head.due), (0, lp.account, due));
        assert_eq!(held_head.available, h.engine.house_cash());
        assert!(held_head.owed > held_head.available, "{held_head:?}");
        let claim = h.engine.notes().unwrap().holdings()[&lp.account].claim;
        assert_eq!(claim, claim_at(&h), "an unpaid attempt accrues nothing; only an epoch's end does");
        h.advance(10);
    }
    // The loser's close brings the cash in, and the claim is paid with every epoch's coupon it waited through.
    h.price(BTC, "400000");
    let paid = redeemed(&trade(&mut h, &loser, BTC, Side::Buy, "500", "400000")).expect("paid once cash covers it");
    let claim = claim_at(&h);
    assert_eq!((paid.amount, paid.value, paid.paid, paid.claim), (claim, Fixed::ONE, claim, Fixed::ZERO));
    assert_eq!(h.engine.notes_redemption_held(), None, "a paid ticket is no longer held");
}

#[test]
fn a_redemption_due_while_the_notes_are_written_down_is_paid_at_their_value_then() {
    let (mut h, lp) = opened(0x76, "1000000");
    let trader = holder(&mut h, 0x77, "10000000");
    h.price(BTC, "100000");
    let events = trade(&mut h, &trader, BTC, Side::Buy, "500", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let events = redeem(&mut h, &lp, "1000000");
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    let due = queued.due;
    // The trader's open win of 100,750,000 USD takes house NAV below the claim as the redemption falls due.
    h.advance_to(due);
    let events = h.price(BTC, "301500");
    let paid = redeemed(&events).expect("paid at its due time");
    assert!(paid.value.is_positive() && paid.value < Fixed::ONE, "{paid:?}");
    assert_eq!((paid.paid, paid.claim), (paid.amount.mul_rounded(paid.value, Rounding::Down), Fixed::ZERO));
    assert!(h.engine.notes().unwrap().holdings().is_empty());
    // NAV over the claims as the price left them, before the payment took its cash and its claim.
    assert_eq!(paid.value, value_before(&h, &[paid]));
}

#[test]
fn holders_redeeming_together_from_written_down_notes_are_paid_pro_rata() {
    let (mut h, first) = opened(0x78, "1000000");
    let second = holder(&mut h, 0x79, "1001000");
    subscribe(&mut h, &second, "1000000");
    let trader = holder(&mut h, 0x7a, "10000000");
    h.price(BTC, "100000");
    let events = trade(&mut h, &trader, BTC, Side::Buy, "500", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    for lp in [&first, &second] {
        redeem(&mut h, lp, "1000000");
    }
    let due = h.ts + 28 * DAY_MS;
    // The trader's open win of 101,000,000 USD leaves house NAV short of the two claims as both fall due.
    h.advance_to(due);
    let events = h.price(BTC, "302000");
    let paid: Vec<NotesRedeemed> =
        events.iter().filter_map(|e| if let Event::NotesRedeemed(paid) = e { Some(*paid) } else { None }).collect();
    assert_eq!(paid.len(), 2, "{events:?}");
    assert!(paid[0].value < Fixed::ONE && paid[0].amount == paid[1].amount, "{paid:?}");
    // Each is paid at NAV over the claims as it found them, so the second at the value the first left, the same but
    // for a note's value rounding to nine decimals.
    assert_eq!((paid[0].value, paid[1].value), (value_before(&h, &paid), value_before(&h, &paid[1..])));
    assert!((paid[0].paid - paid[1].paid).abs() <= f("0.01"), "{paid:?}");
}

/// A note's value before the payments `paid` of the last command, the last of them made last: house NAV and the
/// claims with each payment's cash and claim put back, NAV over the claims rounded down.
fn value_before(h: &Harness, paid: &[NotesRedeemed]) -> Fixed {
    let nav = h.engine.house_nav() + paid.iter().map(|p| p.paid).sum::<Fixed>();
    let claims = h.engine.notes().unwrap().claims + paid.iter().map(|p| p.amount).sum::<Fixed>();
    Fixed::ONE.mul_div(nav, claims, Rounding::Down)
}

#[test]
fn a_redemption_is_due_no_earlier_than_the_ticket_before_it_when_a_vote_shortens_the_notice() {
    let (mut h, first) = opened(0x7c, "1000000");
    let second = holder(&mut h, 0x7d, "1001000");
    subscribe(&mut h, &second, "1000000");
    let events = redeem(&mut h, &first, "1000000");
    let Some(Event::NotesRedemptionQueued(head)) = events.last() else { panic!("queued: {events:?}") };
    let head = *head;
    // A shorter notice is better for holders and applies at once, seven days on.
    set_terms(&mut h, 2, NoteTerms { redemption_notice_ms: 7 * DAY_MS, ..terms(30_000) });
    let events = redeem(&mut h, &second, "1000000");
    let Some(Event::NotesRedemptionQueued(later)) = events.last() else { panic!("queued: {events:?}") };
    assert!(h.ts + 7 * DAY_MS < head.due && later.due == head.due, "{later:?} behind {head:?}");
    h.advance_to(head.due);
    let paid: Vec<u64> = h
        .cmd(Command::Tick)
        .iter()
        .filter_map(|e| if let Event::NotesRedeemed(paid) = e { Some(paid.ticket) } else { None })
        .collect();
    assert_eq!(paid, [head.ticket, later.ticket]);
}

#[test]
fn at_most_sixty_four_redemptions_are_paid_by_one_command_and_the_rest_by_the_next_in_ticket_order() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let holders: Vec<Client> = (0..=MAX_PAYMENTS_PER_COMMAND as u8)
        .map(|at| {
            let lp = holder(&mut h, 0x80 + at, "10");
            subscribe(&mut h, &lp, "10");
            redeem(&mut h, &lp, "10");
            lp
        })
        .collect();
    h.advance(28 * DAY_MS);
    let paid = |events: &[Event]| -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| if let Event::NotesRedeemed(paid) = e { Some(paid.ticket) } else { None })
            .collect()
    };
    let first = paid(&h.cmd(Command::Tick));
    assert_eq!(first, (0..MAX_PAYMENTS_PER_COMMAND as u64).collect::<Vec<_>>());
    assert_eq!(paid(&h.cmd(Command::Tick)), [MAX_PAYMENTS_PER_COMMAND as u64]);
    assert!(holders.iter().all(|lp| h.balance(lp.account) >= f("10")));
    assert!(h.engine.notes().unwrap().holdings().is_empty());
}
