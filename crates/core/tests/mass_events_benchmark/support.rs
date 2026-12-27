//! What the mass cases share: the book's size, the bar and its guard, the clock's walk to an event, and
//! the tally of what it emitted.

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::types::Millis;

use crate::common::launch_book::{Book, benchmark_batch};
use crate::common::micro::{Stepped, step_through};
use crate::common::rerun::{rerun_once, runner_permille, scaled_with};
use crate::report::{noted, timed};

thread_local! {
    /// A book size this thread's cases take in place of the proposal's, for the check of their reads.
    static SMALL_BOOK: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// The proposal's book size; `MASS_ACCOUNTS` runs a smaller one, and `small_book` one on this thread.
pub fn accounts() -> usize {
    SMALL_BOOK
        .get()
        .unwrap_or_else(|| std::env::var("MASS_ACCOUNTS").ok().map_or(100_000, |n| n.parse().expect("a count")))
}

/// Runs this thread's cases on a book of `accounts`.
pub fn small_book(accounts: usize) {
    SMALL_BOOK.set(Some(accounts));
}

/// #904's bar for any single command, the largest budget today (microseconds), and the guard CI holds a
/// mass event to where the book is known to miss it, six times the bar, scaled to the runner under
/// `ENGINE_BENCH_SCALE_TO_RUNNER` (`common::rerun`). The report keeps the unscaled bar.
pub const BAR_US: u128 = 500_000;
pub const GUARD_US: u128 = 3_000_000;

thread_local! {
    /// The cases over the guard, or a held case over the bar, so far in this test, which `finish` fails it for once
    /// every case has printed. Each test runs on its own thread, so one's excess is never another's.
    static OVER_GUARD: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The entries a unit of a mass event's walk may read past every listed market, which a step's witness holds whole:
/// the unit's own member and what it reads of it, bounded whatever the book's size.
pub const UNIT_READS: u64 = 64;

/// Runs the command `cmd` at `ts` on `engine`, a copy of the book before the mass event, unit by unit, and checks that
/// no unit of `phase` read more than every market listed before or after it and `UNIT_READS` entries. Prints the units
/// and the largest read as `UNITS <name> ...`, and returns the events, which the caller holds to the command's whole
/// run once its timed run is done, the copy dropped first so it does not weigh on the timing.
pub fn unit_reads(name: &str, engine: Engine, at: (Millis, Command), phase: Phase) -> Vec<Event> {
    stepped_reads(name, engine, at, phase).events
}

/// `unit_reads`, returning what the command did unit by unit.
pub fn stepped_reads(name: &str, mut engine: Engine, (ts, cmd): (Millis, Command), phase: Phase) -> Stepped {
    let before = engine.markets().len() as u64;
    let sequenced = Sequenced { seq: engine.last_seq().map_or(0, |seq| seq + 1), ts, cmd };
    let stepped = step_through(&mut engine, &sequenced, None, true, false);
    let bound = before.max(engine.markets().len() as u64) + UNIT_READS;
    let largest = stepped.largest_read_in.get(&phase).copied().unwrap_or_default();
    let walked = stepped.units_in(phase);
    println!("UNITS {name} units={} {phase:?}={walked} largest_read={largest} bound={bound}", stepped.units);
    assert!(largest <= bound, "{name}: a unit of {phase:?} read {largest} entries, past {bound}");
    stepped
}

/// Prints `name`'s time and what it emitted, its standing against the bar, and notes it if over the guard.
pub fn report(name: &str, us: u128, events: &[Event], extra: &str) {
    report_at(name, us, events, extra, runner_permille());
}

/// As `report`, for a runner whose scale is `permille` thousandths.
pub fn report_at(name: &str, us: u128, events: &[Event], extra: &str, permille: u128) {
    report_limited(name, us, events, extra, scaled_with(GUARD_US, permille));
}

/// As `report`, held to the bar itself, scaled to the runner, rather than the guard: for a case the engine splits
/// across commands so that each stays inside it.
pub fn report_held(name: &str, us: u128, events: &[Event], extra: &str) {
    report_limited(name, us, events, extra, scaled_with(BAR_US, runner_permille()));
}

/// Prints `name`'s time and what it emitted and its standing against the bar, and notes it if over `limit_us`.
fn report_limited(name: &str, us: u128, events: &[Event], extra: &str, limit_us: u128) {
    println!("MASS {name} us={us} events={} {} {extra}", events.len(), tally(events));
    noted(name, us, BAR_US);
    // A case whose units are being proved from their witnesses is timed with the proofs, so no limit holds it.
    if us > limit_us && !crate::common::reads::proving() {
        OVER_GUARD.with_borrow_mut(|over| over.push(format!("{name} took {us}us against {limit_us}us")));
    }
}

/// Runs `measure`, a test's cases and its `finish`, and once more if it fails, as the other 100k
/// benchmarks do (`rerun_once`); the second run fails the test. A first run that fails before `finish`
/// leaves no excess for the second.
pub fn held(name: &str, mut measure: impl FnMut()) {
    rerun_once(name, || {
        OVER_GUARD.with_borrow_mut(Vec::clear);
        measure();
    });
}

/// Ends a test: fails it if any case it ran was over the guard. Drains the notes, so one test's excess
/// fails only that test.
pub fn finish() {
    let over = OVER_GUARD.with_borrow_mut(std::mem::take);
    assert!(over.is_empty(), "over the guard: {over:?}");
}

/// As `report`, with no guard: the owner accepted this case over the bar (#904).
pub fn report_accepted(name: &str, us: u128, events: &[Event], extra: &str) {
    println!("MASS {name} us={us} events={} {} {extra}", events.len(), tally(events));
    noted(name, us, BAR_US);
}

/// The counts of the events a mass case emits, in the order the issue lists them.
pub fn tally(events: &[Event]) -> String {
    let count = |matches: fn(&Event) -> bool| events.iter().filter(|e| matches(e)).count();
    format!(
        "close_outs={} fills={} cancelled={} financing={} stress_changes={} dividends={} cash_in_lieu={} \
         emissions={} distributions={}",
        count(|e| matches!(e, Event::CloseOut { .. })),
        count(|e| matches!(e, Event::Fill(_))),
        count(|e| matches!(e, Event::OrderCancelled { .. })),
        financed(events),
        count(|e| matches!(e, Event::StressChanged { .. })),
        count(|e| matches!(e, Event::CorporateDividend { .. })),
        count(|e| matches!(e, Event::CorporateCashInLieu { .. })),
        count(|e| matches!(e, Event::EmissionAllocated { .. })),
        count(|e| matches!(e, Event::DistributionAllocated { .. })),
    )
}

/// How many events of `matches` `events` hold.
pub fn count(events: &[Event], matches: fn(&Event) -> bool) -> usize {
    events.iter().filter(|e| matches(e)).count()
}

/// Walks the book's clock to `to` through the daily rollovers before it, each with its benchmark rates
/// published first, as the rollover case does, so the command at `to` is the first to find anything
/// due. A rollover at `to` itself is left for that command, its rates already published.
pub fn roll_to(book: &mut Book, to: Millis) {
    while let Some(due) = book.h.engine.next_rollover() {
        if due > to {
            break;
        }
        book.h.advance_to(due - 1);
        let batch = benchmark_batch(&book.h);
        let events = book.operate(batch);
        assert!(events.contains(&Event::AdminApplied), "{events:?}");
        if due == to {
            break;
        }
        book.h.advance_to(due);
        book.apply(Command::Tick);
    }
    book.h.advance_to(to);
}

/// Checks the positions a rollover financed (`financed`) against those held before it: one for each, or one for
/// each but those the command's own close-outs closed first (`closed`, one fill each).
pub fn assert_financed(events: &[Event], held: usize, closed: usize) {
    let financed = financed(events);
    assert!(financed == held || financed + closed == held, "{financed} financed, {closed} closed, of {held}");
}

/// The positions `events` financed: an `Event::Financing` each before `V80`, and from it the rows each
/// rollover's `Event::FinancingApplied` covers.
pub fn financed(events: &[Event]) -> usize {
    events
        .iter()
        .map(|e| match e {
            Event::Financing { .. } => 1,
            Event::FinancingApplied { positions, .. } => usize::try_from(*positions).expect("a count"),
            _ => 0,
        })
        .sum()
}

/// The positions the book holds now.
pub fn positions_held(book: &crate::common::launch_book::Book) -> usize {
    book.h.engine.accounts().values().map(|account| account.positions.len()).sum()
}

/// Applies `cmd` to the book and times it, after holding its units, counted on a copy of the engine, to the bound
/// from which the live path decides to count (`Engine::trace_bound`), which a mass event reaches first, at the
/// command's own input, so the bound's part from the state is held to the count.
pub fn bounded_apply(book: &mut Book, cmd: Command) -> (Vec<Event>, u128) {
    let seq = book.h.engine.last_seq().map_or(0, |seq| seq + 1);
    let sequenced = Sequenced { seq, ts: book.h.ts, cmd };
    let (bound, units) = (book.h.engine.trace_bound_at_own_size(&sequenced), book.h.engine.count_units(&sequenced));
    println!("MASS trace units={units} bound={bound}");
    assert!(units <= bound, "{units} units past the bound of {bound}");
    timed(|| book.apply(sequenced.cmd))
}

/// A runner's scale moves the guard, and a case over it gets one more run: 3.3 s is over the unscaled 3 s
/// guard and within it at 1.8x; a case over on both runs fails, and one over on the first only passes.
#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    fn case(us: u128, permille: u128) {
        report_at("mass_stub", us, &[], "", permille);
        finish();
    }

    #[test]
    fn a_case_over_the_unscaled_guard_holds_on_a_runner_whose_scale_covers_it() {
        let runs = Cell::new(0);
        held("mass_stub", || {
            runs.set(runs.get() + 1);
            case(3_300_000, 1_800);
        });
        assert_eq!(runs.get(), 1, "within the scaled guard on the first run");
        let unscaled = catch_unwind(AssertUnwindSafe(|| case(3_300_000, 1_000))).expect_err("over the unscaled guard");
        let said = unscaled.downcast_ref::<String>().expect("an assertion's message");
        assert!(said.contains("mass_stub took 3300000us against 3000000us"), "{said}");
    }

    #[test]
    fn a_case_over_the_scaled_guard_is_run_once_more_and_fails_when_that_breaks_it_too() {
        let runs = Cell::new(0);
        held("mass_stub", || {
            runs.set(runs.get() + 1);
            case(if runs.get() == 1 { 3_900_000 } else { 2_000_000 }, 1_000);
        });
        assert_eq!(runs.get(), 2, "the second run held it");
        let runs = Cell::new(0);
        let failed = catch_unwind(AssertUnwindSafe(|| {
            held("mass_stub", || {
                runs.set(runs.get() + 1);
                case(3_900_000, 1_000);
            })
        }));
        assert!(failed.is_err() && runs.get() == 2, "both runs over the guard fail the test after one rerun");
    }
}
