//! The bound's allowance for a level round taken again each time a fill moves its market's stress level: every
//! position held and every resting order, which may open one in the command, is a candidate, and with no cooldown
//! the round may be taken again twice a candidate, with one at most once a level.

use engine_core::command::OrderKind;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{rest, trade};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{client, genesis_with, globex};
use crate::common::{BTC, Harness, f};
use crate::support::price_command;

/// The clients holding BTC-USD, each with `RESTING` limit orders resting below it.
const HOLDERS: u8 = 10;
const RESTING: u64 = 4;
/// The units the bound allows a round for each candidate, and the candidates' worth a market's round takes of its own.
const UNITS_PER_ROUND_CANDIDATE: u64 = 2;
const ROUND_CANDIDATES_PER_MARKET: u64 = 2;

#[test]
fn with_no_cooldown_the_bound_takes_every_held_and_resting_candidate_again_twice_for_each() {
    let (no_cooldown, cooldown) = (book(0), book(300_000));
    let candidates = u64::from(HOLDERS) * (1 + RESTING);
    let levels = cooldown.engine.params().expect("parameters").stress_levels.len() as u64;
    let price = price_command(&no_cooldown, BTC, "100100");
    let (without, with) = (no_cooldown.engine.trace_bound(&price), cooldown.engine.trace_bound(&price));
    // The two books differ only in the cooldown: under one, a round begins again at most once a level; under none,
    // twice a candidate, the resting orders' among them, in every pass the command makes.
    // Every command makes at least three passes, and the books differ by the same in each.
    let taken = candidates + no_cooldown.engine.markets().len() as u64 * ROUND_CANDIDATES_PER_MARKET;
    let more = taken * (2 * candidates - levels) * UNITS_PER_ROUND_CANDIDATE;
    let (passes, rest) = ((without - with) / more, (without - with) % more);
    assert!(
        rest == 0 && passes >= 3,
        "{without} without a cooldown against {with}: {candidates} candidates' rounds take {more} more units a pass"
    );
    for book in [&no_cooldown, &cooldown] {
        let (units, bound) = (book.engine.count_units(&price), book.engine.trace_bound_at_own_size(&price));
        assert!(units <= bound, "{units} units past the bound of {bound}");
    }
}

/// A book at the latest version under the harness's stress levels and a cooldown of `cooldown_ms`: `HOLDERS` clients
/// each holding BTC-USD with `RESTING` limit buys resting below it.
fn book(cooldown_ms: i64) -> Harness {
    let params = ProtocolParams { stress_cooldown_ms: cooldown_ms, ..v54_params() };
    let mut h = genesis_with(ProtocolVersion::LATEST, globex(vec![]), 0, 0, params);
    h.price(BTC, "100000");
    for seed in 1..=HOLDERS {
        let holder = client(&mut h, seed, "100000");
        trade(&mut h, &holder, BTC, Side::Buy, "0.1", "100000");
        for _ in 0..RESTING {
            rest(&mut h, &holder, BTC, Side::Buy, "0.01", OrderKind::Limit { price: f("90000") });
        }
    }
    let positions: usize = h.engine.accounts().values().map(|account| account.positions.len()).sum();
    let resting: usize = h.engine.markets().values().map(|market| market.resting.len()).sum();
    assert_eq!((positions as u64, resting as u64), (u64::from(HOLDERS), u64::from(HOLDERS) * RESTING));
    h
}
