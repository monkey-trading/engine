//! This case runs a crash that fills resting orders for every account, one unit at a time, in the same way as a replay
//! dispute. Each account places as many resting buy orders as tier 0's limit allows, inside BTC-USD's first spread
//! band. A fall of a tenth triggers them all.
//!
//! A price visits its market's triggered orders in order id order. This pass over the orders is the price's walk. A
//! micro-step takes the walk's next order from the trigger index's copy of the triggered orders
//! (`HotIndexes::next_triggered`). The walk's first unit builds the copy, and each later unit searches it in time
//! logarithmic in the number of triggered orders. The case runs the crash on four books, from an eighth of
//! `MASS_ACCOUNTS` accounts to all of them, so the largest book triggers eight times the orders of the smallest. It
//! holds the average time of a unit of the prices phase to within `UNIT_TIME_SPREAD` across the four books. It also
//! prints the slowest single unit of each run. On a large book, that is the unit that builds the copy.
//!
//! The book, the timed run and the check that the unit time stays flat are shared with the reopening's case
//! (`mass_events_benchmark/reopening.rs`).

use std::time::{Duration, Instant};

use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Phase};
use engine_core::types::MarketId;

use crate::common::BTC;
use crate::common::launch_book::{Book, Mix, NamedCounts, build, price_command};
use crate::support::{accounts, count, held};

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
/// The price BTC-USD falls to, a tenth below the book's mark.
const CRASH_MID: &str = "90";
/// The house capital credited to each book, in whole USD. It gives the house about $2 billion of NAV. BTC-USD's
/// exposure cap is 30% of NAV, so the cap then accepts every buy of the largest book. That book rests about 2.5 million
/// buys of $100 each.
const HOUSE_CAPITAL_USD: i64 = 2_000_000_000;
/// The largest ratio allowed between the average unit times of any two books, which is two. A unit whose time grew
/// with the triggered orders would take about eight times as long on the largest book as on the smallest.
const UNIT_TIME_SPREAD: f64 = 2.0;

/// What one price did when it ran unit by unit.
pub(crate) struct SteppedPrice {
    /// The accounts on the book, the orders they rested, and the orders the price filled and cancelled.
    accounts: usize,
    resting: usize,
    fills: usize,
    cancels: usize,
    /// The markets the price reopened.
    pub(crate) reopened: usize,
    /// The units of the prices phase, their total time, and the time of the slowest of them.
    units: u64,
    took: Duration,
    slowest: Duration,
}

impl SteppedPrice {
    /// Returns the average time of a unit of the prices phase, in nanoseconds.
    fn unit_ns(&self) -> f64 {
        self.took.as_nanos() as f64 / self.units.max(1) as f64
    }
}

/// Returns the sizes of the four books a case runs on: an eighth, a quarter, a half and all of `largest` accounts.
pub(crate) fn books(largest: usize) -> [usize; 4] {
    [largest / 8, largest / 4, largest / 2, largest]
}

/// Builds a book of `accounts` accounts that each have a position in `market` alone. Each account rests as many buys
/// as tier 0's limit allows, inside the market's first band, so a fall of a tenth triggers them all.
pub(crate) fn resting_book(market: MarketId, accounts: usize) -> Book {
    let mix = Mix {
        only: Some(market),
        resting: 100,
        in_band: 100,
        tiers: vec![100],
        house_capital: HOUSE_CAPITAL_USD,
        ..Mix::proposal(accounts)
    };
    build(&mix, NAMED)
}

/// Runs `cmd` at the book's clock unit by unit on the book's engine, and prints what it did as `UNIT_TIME <name> ...`.
/// That engine stores its derived indexes between units, in the same way as a node replaying a log. Each unit of the
/// prices phase, where the price's resting orders are visited, is timed.
pub(crate) fn step_price(name: &str, book: &mut Book, cmd: Command) -> SteppedPrice {
    let engine = &mut book.h.engine;
    let sequenced = Sequenced { seq: engine.last_seq().map_or(0, |seq| seq + 1), ts: book.h.ts, cmd };
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    let accounts = engine.accounts().len();
    let resting = engine.accounts().values().map(|account| account.orders.len()).sum();
    let mut walked = SteppedPrice {
        accounts,
        resting,
        fills: 0,
        cancels: 0,
        reopened: 0,
        units: 0,
        took: Duration::ZERO,
        slowest: Duration::ZERO,
    };
    while continuation.halted().is_none() {
        let began = Instant::now();
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("an honest unit");
        let took = began.elapsed();
        if report.phase == Phase::Prices && !report.drain {
            walked.took += took;
            walked.slowest = walked.slowest.max(took);
            walked.units += 1;
        }
        walked.fills += count(&report.events, |e| matches!(e, Event::Fill(fill) if !fill.liquidation));
        walked.cancels += count(&report.events, |e| matches!(e, Event::OrderCancelled { .. }));
        walked.reopened += count(&report.events, |e| matches!(e, Event::MarketReopened { .. }));
    }
    let unit_ns = walked.unit_ns();
    println!(
        "UNIT_TIME {name} accounts={accounts} resting={resting} fills={} cancelled={} prices_units={} prices_us={} \
         ns_per_unit={unit_ns:.0} slowest_us={} units={}",
        walked.fills,
        walked.cancels,
        walked.units,
        walked.took.as_micros(),
        walked.slowest.as_micros(),
        continuation.units(),
    );
    walked
}

/// Checks that each of `walks` filled nearly every order its book rests, and that the average time of a unit of the
/// prices phase stays within `UNIT_TIME_SPREAD` across them. Prints the spread as `UNIT_TIME <name> spread=...`.
pub(crate) fn hold_flat(name: &str, walks: &[SteppedPrice]) {
    for walk in walks {
        let (fills, resting) = (walk.fills, walk.resting);
        assert!(resting >= walk.accounts * 20, "{} accounts rest {resting} orders", walk.accounts);
        assert!(fills * 10 >= resting * 9, "the price fills nearly every order: {fills} of {resting}");
    }
    let times: Vec<f64> = walks.iter().map(SteppedPrice::unit_ns).collect();
    let (least, most) = times.iter().fold((f64::MAX, 0.0_f64), |(l, m), t| (l.min(*t), m.max(*t)));
    println!("UNIT_TIME {name} spread={:.2} bound={UNIT_TIME_SPREAD}", most / least);
    assert!(most <= least * UNIT_TIME_SPREAD, "a unit's average time grows with the triggered orders: {times:?}");
}

/// Runs the crash on a book of `accounts` accounts, each resting its buys inside BTC-USD's first band.
fn stepped_crash(accounts: usize) -> SteppedPrice {
    let mut book = resting_book(BTC, accounts);
    book.h.advance(70_000);
    let cmd = price_command(&book.h, BTC, CRASH_MID, book.h.ts);
    step_price("mass_crash_triggered", &mut book, cmd)
}

/// Runs the crash on books of an eighth, a quarter, a half and all of `accounts()` accounts. By default these are
/// 12,500, 25,000, 50,000 and 100,000 accounts, so the largest book is the launch book's size. Each crash fills
/// nearly every order its book rests. The average time of a unit of the prices phase stays within `UNIT_TIME_SPREAD`
/// across the four books.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_crash_triggered_units() {
    held("mass_crash_triggered_units", || {
        let walks: Vec<SteppedPrice> = books(accounts()).into_iter().map(stepped_crash).collect();
        hold_flat("mass_crash_triggered", &walks);
    });
}
