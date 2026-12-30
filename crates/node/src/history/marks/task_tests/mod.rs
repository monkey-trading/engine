//! These tests run the marks task end to end. They cover recovery seeding from a short log, live maintenance through
//! the sequencer's mark reports, and a member's catch-up beside them.

mod backfill_fault;
mod catch_up;
mod fold;
mod key_change;
mod live;
mod recovery;

use std::sync::Arc;

use engine_core::command::Command;
use engine_core::price::SourceQuote;
use engine_core::types::MarketId;

use crate::clock::test_clock::TestClock;
use crate::sequencer::genesis_commands;
use crate::test_support::{TestSequencer, dev_config, sources_of};

/// Starts a dev-genesis sequencer on a clock that the test moves. Each test therefore sets the time of each mark
/// sample, and so the bucket that the sample lands in. The clock starts on a minute boundary, so the minute a sample
/// lands in never depends on when the test runs. Panics when the sequencer cannot start on the log in `dir`.
fn priced_node(dir: &std::path::Path) -> (TestSequencer, Arc<TestClock>) {
    let clock = Arc::new(TestClock::at(1_792_489_800_000));
    let node = TestSequencer::start_at(dir, 1024, clock.clone(), genesis_commands(&dev_config().genesis));
    (node, clock)
}

/// Returns a price command for `market` with one quote at `mid` from each source that `sources_of` gives, each
/// timestamped `ts`, in milliseconds. `sources_of` gives two sources for every market. The engine takes the median of
/// the quotes. Panics when `mid` is not a decimal.
fn prices(market: MarketId, ts: i64, mid: &str) -> Command {
    let quotes = sources_of(market)
        .iter()
        .map(|source| SourceQuote { source: source.to_string(), mid: mid.parse().unwrap(), ts, contract: None })
        .collect();
    Command::Prices { market, quotes }
}
