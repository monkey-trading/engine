//! The corporate timeline's mass events on the launch book, as micro-steps: a weekend gap's start, which closes out
//! a fifth of its market's holders with the Friday rollover at the same instant, and a cash dividend's and a
//! two-for-one split's capture and adjustment on a market half the accounts hold. No unit of any reads more on a
//! larger book.

use engine_core::command::{AdminCommand, Command};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::event::Event;
use engine_core::types::{MarketId, Millis};

use crate::common::launch_book::{Book, Mix, NamedCounts, WEEKEND_MARGINS, Weak, WeakKind, benchmark_batch, build};
use crate::common::{f, ny};
use crate::mass::largest_read;

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
const WTI: MarketId = 32;
/// AAPL, which half the accounts hold in this book.
const AAPL: MarketId = 40;

#[test]
fn no_unit_of_a_weekend_gap_s_start_reads_more_on_a_larger_book() {
    let (small, small_closed) = weekend_reads(300);
    let (large, large_closed) = weekend_reads(900);
    assert!(small_closed > 0 && large_closed > 2 * small_closed, "{small_closed} and {large_closed} closed out");
    assert_eq!(small, large, "the gap's largest unit read {small} entries on 300 accounts, {large} on 900");
}

#[test]
fn no_unit_of_a_cash_dividend_reads_more_on_a_larger_book() {
    let dividend = Adjustment::Dividend { gross_per_unit: f("0.25"), withholding_rate: f("0.15") };
    let (close, open) = (ny(2026, 11, 18, 16, 0), ny(2026, 11, 19, 9, 30));
    let small = corporate_reads(300, dividend.clone(), close, open);
    let large = corporate_reads(900, dividend, close, open);
    assert_eq!(small, large, "the capture's and the payment's largest units on 300 accounts and on 900");
}

#[test]
fn no_unit_of_a_two_for_one_split_reads_more_on_a_larger_book() {
    let split = Adjustment::Split { new_units: 2, old_units: 1 };
    let (close, open) = (ny(2026, 11, 24, 16, 0), ny(2026, 11, 25, 9, 30));
    let small = corporate_reads(300, split.clone(), close, open);
    let large = corporate_reads(900, split, close, open);
    assert_eq!(small, large, "the capture's and the split's largest units on 300 accounts and on 900");
}

// ── Helpers ──

/// The most entries one unit of the first command at WTI's weekend gap's start reads, on a book of `accounts` a fifth
/// of whose WTI holders are below its weekend margin, and how many it closes out.
fn weekend_reads(accounts: usize) -> (u64, usize) {
    let mix = Mix {
        weak: Some(Weak { market: WTI, share: 20, kind: WeakKind::BelowWeekendMargin }),
        weekend_margins: WEEKEND_MARGINS.to_vec(),
        pre_open: false,
        ..Mix::proposal(accounts)
    };
    let mut book = build(&mix, NAMED);
    let gap = book.h.engine.markets()[&WTI].weekend_window().expect("WTI has a weekend gap");
    roll_to(&mut book, gap.close);
    let (largest, events) = largest_read(&mut book, Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::FinancingApplied { .. })), "the rollover charges");
    (largest, events.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count())
}

/// The most entries one unit reads of the command at `adjustment`'s previous close on AAPL, and of the one at its
/// ex-date open, on a book of `accounts` half of which hold AAPL.
fn corporate_reads(accounts: usize, adjustment: Adjustment, close: Millis, open: Millis) -> (u64, u64) {
    let mut book = build(&Mix { also_hold: vec![(AAPL, 50)], ..Mix::proposal(accounts) }, NAMED);
    let holders = book.holders[&AAPL];
    let action = CorporateAction { id: "mass".into(), market: AAPL, previous_close: close, ex_open: open, adjustment };
    let events = book.operate(AdminCommand::ScheduleCorporateAction(action));
    assert!(events.iter().any(|event| matches!(event, Event::CorporateActionScheduled { .. })), "{events:?}");
    roll_to(&mut book, close);
    let (capture, events) = largest_read(&mut book, Command::Tick);
    let captured =
        |event: &Event| matches!(event, Event::CorporateEntitlementsCaptured { accounts, .. } if *accounts == holders);
    assert!(events.iter().any(captured), "every holder is captured");
    roll_to(&mut book, open);
    let (adjusted, events) = largest_read(&mut book, Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::CorporateActionApplied { .. })), "the action applies");
    (capture, adjusted)
}

/// Walks the book's clock to `to` through the daily rollovers before it, each with its benchmark rates published
/// first, so the command at `to` is the first to find anything due; a rollover at `to` is left for it.
fn roll_to(book: &mut Book, to: Millis) {
    while let Some(due) = book.h.engine.next_rollover().filter(|due| *due <= to) {
        book.h.advance_to(due - 1);
        let batch = benchmark_batch(&book.h);
        assert!(book.operate(batch).contains(&Event::AdminApplied));
        if due == to {
            break;
        }
        book.h.advance_to(due);
        book.apply(Command::Tick);
    }
    book.h.advance_to(to);
}
