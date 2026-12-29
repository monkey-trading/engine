//! A crash that fills resting orders for every account, run unit by unit as a replay dispute dissects it. Each account
//! rests tier 0's limit of buys inside BTC-USD's first spread band, and a fall of a tenth triggers them all.
//!
//! A micro-step takes the next of a price's triggered orders from the trigger index's copy of them
//! (`HotIndexes::next_triggered`), in time logarithmic in their number. The case shows that the time of each unit of
//! the price stays flat however many orders it triggers, from a quarter of the orders to twice them.

use std::time::{Duration, Instant};

use engine_core::command::Sequenced;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Phase};

use crate::common::BTC;
use crate::common::launch_book::{Mix, NamedCounts, build, price_command};
use crate::support::{accounts, count, held};

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
/// The price BTC-USD falls to, a tenth below the book's mark.
const CRASH_MID: &str = "90";
/// How many times the time of a unit of the prices phase on the largest book may be that on the smallest. The largest
/// book triggers eight times the orders of the smallest, so a unit whose time grew with the triggered orders would take
/// about eight times as long.
const UNIT_TIME_SPREAD: f64 = 2.0;

/// What one crash run unit by unit did: the accounts on its book, the orders they rested, the orders it filled and
/// cancelled, and the units of its prices phase with their time.
struct Walked {
    accounts: usize,
    resting: usize,
    fills: usize,
    cancels: usize,
    units: u64,
    took: Duration,
}

impl Walked {
    /// The time of one unit of the prices phase, on average, in nanoseconds.
    fn unit_ns(&self) -> f64 {
        self.took.as_nanos() as f64 / self.units.max(1) as f64
    }
}

/// The crash on a book of `accounts` accounts, each resting tier 0's limit of buys inside BTC-USD's first band, run
/// unit by unit on the book's engine, which keeps its derived indexes between units as a node replaying a log does.
/// Each unit is timed, and the units of the prices phase, where the price's resting orders are visited, are summed.
fn stepped_crash(accounts: usize) -> Walked {
    let mix = Mix { only: Some(BTC), resting: 100, in_band: 100, tiers: vec![100], ..Mix::proposal(accounts) };
    let mut book = build(&mix, NAMED);
    book.h.advance(70_000);
    let cmd = price_command(&book.h, BTC, CRASH_MID, book.h.ts);
    let engine = &mut book.h.engine;
    let sequenced = Sequenced { seq: engine.last_seq().map_or(0, |seq| seq + 1), ts: book.h.ts, cmd };
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    let resting = engine.accounts().values().map(|account| account.orders.len()).sum();
    let mut walked = Walked { accounts, resting, fills: 0, cancels: 0, units: 0, took: Duration::ZERO };
    while continuation.halted().is_none() {
        let began = Instant::now();
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("an honest unit");
        if report.phase == Phase::Prices && !report.drain {
            walked.took += began.elapsed();
            walked.units += 1;
        }
        walked.fills += count(&report.events, |e| matches!(e, Event::Fill(fill) if !fill.liquidation));
        walked.cancels += count(&report.events, |e| matches!(e, Event::OrderCancelled { .. }));
    }
    let unit_ns = walked.unit_ns();
    println!(
        "UNIT_TIME mass_crash_triggered accounts={accounts} resting={resting} fills={} cancelled={} prices_units={} \
         prices_us={} ns_per_unit={unit_ns:.0} units={}",
        walked.fills,
        walked.cancels,
        walked.units,
        walked.took.as_micros(),
        continuation.units(),
    );
    walked
}

/// The crash on books of a quarter, a half, once and twice half `accounts()` accounts, so the largest book is
/// `accounts()` accounts, the launch book's size by default. Each fills nearly every account's orders, and the time of
/// a unit of its prices phase stays within `UNIT_TIME_SPREAD` across the four books.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_crash_triggered_units() {
    held("mass_crash_triggered_units", || {
        let full = accounts() / 2;
        let walks: Vec<Walked> = [full / 4, full / 2, full, full * 2].into_iter().map(stepped_crash).collect();
        for walk in &walks {
            let (fills, resting) = (walk.fills, walk.resting);
            assert!(resting >= walk.accounts * 20, "{} accounts rest {resting} orders", walk.accounts);
            assert!(fills * 10 >= resting * 9, "the crash fills nearly every order: {fills} of {resting}");
        }
        let times: Vec<f64> = walks.iter().map(Walked::unit_ns).collect();
        let (least, most) = times.iter().fold((f64::MAX, 0.0_f64), |(l, m), t| (l.min(*t), m.max(*t)));
        println!("UNIT_TIME mass_crash_triggered spread={:.2} bound={UNIT_TIME_SPREAD}", most / least);
        assert!(most <= least * UNIT_TIME_SPREAD, "a unit's time grows with the triggered orders: {times:?}");
    });
}
