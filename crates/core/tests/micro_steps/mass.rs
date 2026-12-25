//! The mass events a single price sets off, on the launch book, as micro-steps: a crash that closes out a share of
//! a market's holders and fills the orders it reaches, and a price that raises every market's stress level. No unit
//! reads more on a larger book, and the crash replays unit by unit to the same events and root.

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation};
use engine_core::market::QuoteCurrency;
use engine_core::types::MarketId;

use crate::common::launch_book::{Book, Mix, NamedCounts, Weak, WeakKind, build, price_command};
use crate::common::micro::{entry_digest, step_through};
use crate::common::{BTC, f};

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
/// The price BTC-USD falls to, a tenth below the book's mark.
const CRASH_MID: &str = "90";

#[test]
fn no_unit_of_a_crash_reads_more_on_a_larger_book() {
    let (small, small_closed) = crash_reads(300);
    let (large, large_closed) = crash_reads(900);
    assert!(small_closed > 0 && large_closed > 2 * small_closed, "{small_closed} and {large_closed} closed out");
    assert_eq!(small, large, "the crash's largest unit read {small} entries on 300 accounts, {large} on 900");
}

#[test]
fn no_unit_of_a_stress_level_change_reads_more_on_a_larger_book() {
    let small = stress_change_reads(300);
    let large = stress_change_reads(900);
    assert_eq!(small, large, "the change's largest unit read {small} entries on 300 accounts, {large} on 900");
}

/// The dev scenario's crash: 3,000 accounts, a fifth of BTC-USD's holders below the close-out level, replayed whole
/// and unit by unit, each unit from its continuation's encoding.
#[test]
#[ignore = "about a minute: run by scripts/dev-micro-steps.sh"]
fn a_3000_account_crash_replays_both_ways() {
    let mut book = crash_book(3_000);
    let cmd = crash_command(&mut book);
    let sequenced = Sequenced { seq: book.h.engine.last_seq().map_or(0, |seq| seq + 1), ts: book.h.ts, cmd };
    let mut stepped = copy(&book.h.engine);
    let events = book.h.engine.apply(&sequenced).expect("in sequence");
    let units = step_through(&mut stepped, &sequenced, None, true, false);
    let closed = events.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count();
    assert!(closed > 0, "the crash closes accounts out");
    assert_eq!(units.events, events, "the units release the crash's events");
    assert_eq!(stepped.state_root(), book.h.engine.state_root(), "the units reach the crash's root");
    assert_eq!(units.digest, entry_digest(&sequenced, &events, None, true));
    println!("CRASH accounts=3000 closed_out={closed} units={} largest_read={}", units.units, units.largest_read);
}

// ── Helpers ──

/// The launch book of `accounts` accounts, a fifth of BTC-USD's holders falling below their close-out level at
/// `CRASH_MID`, every other market priced at the mark a little later.
fn crash_book(accounts: usize) -> Book {
    let mix = Mix {
        weak: Some(Weak { market: BTC, share: 20, kind: WeakKind::FallsBelowAt(f(CRASH_MID)) }),
        ..Mix::proposal(accounts)
    };
    let mut book = build(&mix, NAMED);
    book.h.advance(70_000);
    let ids: Vec<MarketId> = book.h.engine.markets().keys().copied().filter(|id| *id != BTC).collect();
    for id in ids {
        let cmd = price_command(&book.h, id, "100", book.h.ts);
        book.apply(cmd);
    }
    book
}

/// The crash's price command.
fn crash_command(book: &mut Book) -> Command {
    price_command(&book.h, BTC, CRASH_MID, book.h.ts)
}

/// The most entries one unit of the crash reads on a book of `accounts`, and how many accounts it closes out.
fn crash_reads(accounts: usize) -> (u64, usize) {
    let mut book = crash_book(accounts);
    let cmd = crash_command(&mut book);
    let (largest, events) = largest_read(&mut book, cmd);
    (largest, events.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count())
}

/// The most entries one unit reads of a price five per cent the way the clients of the USD market with the most net
/// client quantity gain, which puts the house behind on the day and raises every market's stress level.
fn stress_change_reads(accounts: usize) -> u64 {
    let mut book = build(&Mix::proposal(accounts), NAMED);
    let (market, mid) = book
        .h
        .engine
        .markets()
        .iter()
        .filter(|(_, market)| matches!(market.spec.quote_currency, QuoteCurrency::Usd))
        .map(|(id, market)| (*id, market.client_qty))
        .max_by_key(|(_, qty)| qty.abs())
        .map(|(id, qty)| (id, if qty.is_positive() { "105" } else { "95" }))
        .expect("a USD market");
    book.h.advance(70_000);
    let ids: Vec<MarketId> = book.h.engine.markets().keys().copied().filter(|id| *id != market).collect();
    for id in ids {
        let cmd = price_command(&book.h, id, "100", book.h.ts);
        book.apply(cmd);
    }
    let cmd = price_command(&book.h, market, mid, book.h.ts);
    let (largest, events) = largest_read(&mut book, cmd);
    assert!(events.iter().any(|event| matches!(event, Event::StressChanged { level: 2, .. })), "the price raises");
    largest
}

/// Runs `cmd` on `book` unit by unit, from INIT to HALT, and returns the most entries one unit read and its events.
pub(crate) fn largest_read(book: &mut Book, cmd: Command) -> (u64, Vec<Event>) {
    let sequenced = Sequenced { seq: book.h.engine.last_seq().map_or(0, |seq| seq + 1), ts: book.h.ts, cmd };
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    let (mut largest, mut events) = (0, Vec::new());
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = book.h.engine.step(continuation, &input).expect("a unit");
        largest = largest.max(report.reads.entries());
        events.extend(report.events);
    }
    (largest, events)
}

/// A copy of `engine` from its encoding, with the indexes the encoding leaves out rebuilt.
fn copy(engine: &Engine) -> Engine {
    let mut copy: Engine = serde_json::from_slice(&serde_json::to_vec(engine).expect("encodes")).expect("decodes");
    copy.rebuild_resting();
    copy.restore_indexes();
    copy
}
