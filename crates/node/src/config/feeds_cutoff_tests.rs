//! The production build's venue check leaves out the contracts the config's `quoted_from` says serve only the backfill.

use chrono::DateTime;
use engine_core::futures::FuturesContract;

use super::feeds_tests::with_vendors;
use super::*;

/// A futures market's contract that a later one replaced at or before the config's `quoted_from` needs no venue, as
/// the genesis listing's earlier contracts serve only the price history; one in force then, or after, still does,
/// and with no cutoff every contract is asked.
#[test]
fn a_production_build_asks_a_venue_only_of_the_contracts_in_force_at_the_cutoff_or_after() {
    let mut cfg = with_vendors();
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.genesis.markets.retain(|market| market.id == 20);
    let at = |ms| DateTime::from_timestamp_millis(ms).expect("in range");
    let us500 = &mut cfg.genesis.markets[0];
    us500.contracts = [("ESU6", 0), ("ESZ6", 100), ("ESH7", 200)]
        .map(|(contract, from)| FuturesContract { contract: contract.into(), from: at(from) })
        .to_vec();
    us500.price_rules.min_sources = 1;
    cfg.feeds.venues.as_mut().unwrap().connections.iter_mut().for_each(|conn| conn.symbols.retain(|s| s.market != 20));
    let mut unmet = |cutoff: Option<i64>| {
        cfg.feeds.venues.as_mut().unwrap().quoted_from = cutoff.map(at);
        cfg.refuse_unmet_min_sources(true).unwrap_err().to_string()
    };
    // With no cutoff all three need one. At 150 the first is behind and the second is in force; at 250 only the
    // last counts, and it is refused at every cutoff.
    let err = unmet(None);
    assert!(["ESU6", "ESZ6", "ESH7"].iter().all(|c| err.contains(&format!("contract {c} has no venue"))), "{err}");
    let err = unmet(Some(150));
    assert!(!err.contains("ESU6") && err.contains("ESZ6") && err.contains("ESH7"), "{err}");
    let err = unmet(Some(250));
    assert!(!err.contains("ESU6") && !err.contains("ESZ6") && err.contains("ESH7"), "{err}");
    // A cutoff at a roll time counts that roll as made: ESZ6 is in force at 100, and ESU6 is behind it.
    let err = unmet(Some(100));
    assert!(!err.contains("ESU6") && err.contains("ESZ6") && err.contains("ESH7"), "{err}");
    // A cutoff before every roll exempts none.
    let err = unmet(Some(-1));
    assert!(err.contains("ESU6") && err.contains("ESZ6") && err.contains("ESH7"), "{err}");
}
