//! A market's committed holder count (`MarketState::holders`, from `V116`) follows every fill, close, binary order and
//! settlement: the accounts holding a position in a market, or in a binary market its contracts.

use std::collections::BTreeMap;

use super::settlement::{expiry_of, straddling, through_the_window};
use super::trading::{buy, market_ready, sell};
use super::*;
use crate::common::close_spread::{attest, fund, trade};
use engine_core::types::Side;

/// Fails unless every market's `holders` is the number of accounts holding a position or a bet in it.
fn counted(h: &Harness, after: &str) {
    let mut held: BTreeMap<MarketId, u32> = BTreeMap::new();
    for account in h.engine.accounts().values() {
        for market in account.positions.keys().chain(account.binaries.keys()) {
            *held.entry(*market).or_default() += 1;
        }
    }
    for (id, market) in h.engine.markets() {
        let holders = held.get(id).copied().unwrap_or(0);
        assert_eq!(market.holders, holders, "market {id} after {after}");
    }
}

/// The holders `market` counts.
fn holders(h: &Harness, market: MarketId) -> u32 {
    h.engine.markets()[&market].holders
}

#[test]
fn the_holder_count_follows_positions_opened_and_closed_and_binary_holdings_to_their_settlement() {
    let (mut h, first, _) = market_ready();
    let second = Client::new(8);
    attest(&mut h, &second);
    fund(&mut h, &second, "100000");
    counted(&h, "the funding");
    let (below, above) = straddling(&h);

    // CFD positions: two accounts open, one adds, one closes in part and then whole, a reversal.
    trade(&mut h, &first, BTC, Side::Buy, "0.01", "100000");
    counted(&h, "the first account's open");
    trade(&mut h, &second, BTC, Side::Sell, "0.02", "100000");
    assert_eq!(holders(&h, BTC), 2);
    trade(&mut h, &first, BTC, Side::Buy, "0.01", "100000");
    assert_eq!(holders(&h, BTC), 2, "an add holds the count");
    trade(&mut h, &first, BTC, Side::Sell, "0.01", "100000");
    assert_eq!(holders(&h, BTC), 2, "a partial close holds the count");
    trade(&mut h, &first, BTC, Side::Sell, "0.01", "100000");
    assert_eq!(holders(&h, BTC), 1, "a full close leaves one holder");
    trade(&mut h, &second, BTC, Side::Buy, "0.04", "100000");
    counted(&h, "a reversal");
    let btc = h.engine.accounts()[&second.account].positions[&BTC].qty;
    assert_eq!(btc, crate::common::f("0.02"), "the reversal filled, leaving the second account long");
    assert_eq!(holders(&h, BTC), 1, "a reversal holds the count");

    // Binary holdings: bought by two accounts, partly sold, wholly sold, then held to settlement.
    buy(&mut h, &first, below, "10");
    buy(&mut h, &second, below, "10");
    buy(&mut h, &first, above, "5");
    assert_eq!((holders(&h, below), holders(&h, above)), (2, 1));
    counted(&h, "the binary buys");
    sell(&mut h, &second, below, "4");
    assert_eq!(holders(&h, below), 2, "a partial sale holds the count");
    sell(&mut h, &second, below, "6");
    assert_eq!(holders(&h, below), 1, "a whole sale leaves one holder");
    counted(&h, "the binary sales");
    buy(&mut h, &second, below, "3");

    // Settlement removes each strike's holdings and its market; the CFD holder stays.
    let expiry = expiry_of(&h, below);
    through_the_window(&mut h, expiry, "100000");
    counted(&h, "the settlement");
    assert_eq!(holders(&h, BTC), 1);
    assert!(!h.engine.markets().contains_key(&below), "the settled strike is removed");
}

#[test]
fn a_rollover_charges_the_positions_it_finds_and_holds_every_count() {
    let (mut h, client) = launched(params());
    h.operate(engine_core::command::AdminCommand::SetBenchmarkRate { benchmark: "SOFR".into(), annual_bps: 430 });
    trade(&mut h, &client, BTC, Side::Buy, "0.01", "100000");
    assert_eq!(holders(&h, BTC), 1);
    let mut charged = false;
    for _ in 0..2 {
        let due = h.engine.params().unwrap().rollover.next_after(h.ts);
        h.advance_to(due);
        let mut events = h.price(BTC, "100000");
        events.extend(h.cmd(engine_core::command::Command::Tick));
        charged |= events.iter().any(|event| matches!(event, Event::FinancingApplied { .. }));
        counted(&h, "a rollover");
    }
    assert!(charged, "a rollover charged the open position");
    assert_eq!(holders(&h, BTC), 1);
}
