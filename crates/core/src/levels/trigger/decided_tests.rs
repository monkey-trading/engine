//! These tests check that a level round's reads of the level and trail indexes need the market decided, and that a
//! witness builder's trial records none of the level index's rebuild.

use super::*;
use crate::account::{EntryKind, Left, Position, Probe};
use crate::levels::PositionLevels;
use crate::tracked::Missing;
use crate::types::AccountId;

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn a_level_rounds_reads_of_the_level_and_trail_indexes_need_the_market_decided() {
    let mut engine = engine();
    let acct = engine.accounts.entry(ACCOUNT).or_default();
    acct.positions.set_left(left(EntryKind::Position, Some(1), None));
    engine.ensure_level_index();
    let ends = |read: &dyn Fn()| catch_unwind(AssertUnwindSafe(read)).err().map(|p| *p.downcast().expect("a payload"));
    assert_eq!(ends(&|| _ = engine.holds_levels(MARKET)), Some(Missing::IndexUndecided(MARKET)));
    assert_eq!(
        ends(&|| _ = engine.level_candidates(MARKET, Fixed::from_int(100))),
        Some(Missing::IndexUndecided(MARKET))
    );
}

#[test]
fn a_trial_records_none_of_the_level_index_rebuild_and_the_reads_after_it() {
    let probe = Probe::default();
    let mut engine = engine();
    let acct = engine.accounts.entry(ACCOUNT).or_default();
    for market in [MARKET, MARKET + 1] {
        acct.positions.insert(market, Position { qty: Fixed::from_int(1), entry: Fixed::from_int(100) });
        let levels = PositionLevels { take_profit: Some(Fixed::from_int(200)), ..PositionLevels::default() };
        acct.levels.insert(market, levels);
    }
    acct.positions.set_left(left(EntryKind::Position, Some(0), Some(probe.clone())));
    acct.levels.set_left(left(EntryKind::Levels, None, Some(probe.clone())));
    acct.orders.set_left(left(EntryKind::Order, Some(0), Some(probe.clone())));
    engine.ensure_level_index();
    assert_eq!(probe.reads(), [], "the rebuild keys the levels given and reads only their markets");
    let read = engine.accounts.get(&ACCOUNT).and_then(|acct| acct.levels.get(&MARKET)).is_some();
    assert!(read);
    assert_eq!(probe.reads(), [(Some(ACCOUNT), EntryKind::Levels, Some(u64::from(MARKET)))], "a unit's own read");
}

// ── Helpers ──

const ACCOUNT: AccountId = AccountId([7; 20]);
const MARKET: crate::types::MarketId = 3;

/// Returns an engine at the latest protocol version, which keys levels.
fn engine() -> Engine {
    let mut engine = Engine::new();
    engine.protocol_version = ProtocolVersion::LATEST;
    engine
}

/// Returns what a witness left out of one of `ACCOUNT`'s maps, with no key proven absent.
fn left<K: Ord>(kind: EntryKind, count: Option<usize>, probe: Option<Probe>) -> Left<K> {
    Left { owner: ACCOUNT, kind, count, absent: BTreeSet::new(), probe }
}
