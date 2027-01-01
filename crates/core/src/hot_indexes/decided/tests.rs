//! These tests check that an index built from the accounts given is complete for a market before a read of it, at the
//! check itself and at the holders reads that call it.

use super::*;
use crate::Fixed;
use crate::account::{Left, Position, Probe};
use crate::closeout::Site;
use crate::types::AccountId;

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn a_market_is_decided_only_where_every_account_given_in_part_has_every_entry_given_or_proven_absent() {
    let (engine, _) = partial();
    assert_eq!(ends(|| engine.require_decided(HELD)), None, "every entry given or proven absent");
    assert_eq!(ends(|| engine.require_decided(ABSENT)), None, "every entry proven absent");
    // Each kind of entry left undecided on its own ends the check.
    for market in [NO_POSITION, NO_BET, NO_OPEN_TIME, NO_LEVELS] {
        assert_eq!(ends(|| engine.require_decided(market)), Some(Missing::IndexUndecided(market)), "market {market}");
    }
    // An engine that gives every account whole decides every market.
    let mut whole = Engine::new();
    whole.accounts.entry(AccountId([7; 20])).or_default();
    whole.build_indexes_but_levels();
    assert_eq!(ends(|| whole.require_decided(NO_POSITION)), None);
}

#[test]
fn a_walk_of_a_markets_holders_or_a_weekend_gaps_needs_the_market_decided_and_a_walk_of_every_holder_does_not() {
    let (mut engine, account) = partial();
    assert_eq!(ends(|| _ = engine.next_holder(&Site::Market(HELD), None)), None);
    assert_eq!(engine.next_holder(&Site::Market(HELD), None), Some(account));
    let undecided = Some(Missing::IndexUndecided(NO_POSITION));
    assert_eq!(ends(|| _ = engine.next_holder(&Site::Market(NO_POSITION), None)), undecided);
    let closing = BTreeSet::from([HELD, NO_POSITION]);
    let weekend = Site::Weekend { at: 0, closing: closing.clone() };
    assert_eq!(ends(|| _ = engine.next_holder(&weekend, None)), undecided);
    assert_eq!(ends(|| drop(engine.weekend_holders(&closing))), undecided);
    // An account whose positions were left out is found through its count, whatever market holds them.
    assert_eq!(ends(|| _ = engine.next_holder(&Site::All, None)), None);
}

#[test]
fn a_trial_records_each_market_whose_index_a_unit_reads() {
    let account = AccountId([7; 20]);
    let probe = Probe::default();
    let mut engine = Engine::new();
    let acct = engine.accounts.entry(account).or_default();
    let trial = Left {
        owner: account,
        kind: EntryKind::Order,
        count: Some(0),
        absent: BTreeSet::new(),
        probe: Some(probe.clone()),
    };
    acct.orders.set_left(trial);
    engine.build_indexes_but_levels();
    engine.require_decided(NO_POSITION);
    assert_eq!(probe.reads(), [(None, EntryKind::Position, Some(u64::from(NO_POSITION)))]);
}

// ── Helpers ──

/// A market where the account holds a position and is proven to hold no other kind of entry.
const HELD: MarketId = 1;
/// A market where the account is proven to hold no entry of any kind.
const ABSENT: MarketId = 2;
/// Markets where every kind of entry is decided except the kind in the constant's name.
const NO_POSITION: MarketId = 3;
const NO_BET: MarketId = 4;
const NO_OPEN_TIME: MarketId = 5;
const NO_LEVELS: MarketId = 6;

/// Returns an engine with one account given in part, with each kind of entry decided at `HELD` and `ABSENT`, and at
/// each of the other markets every kind decided but one.
fn partial() -> (Engine, AccountId) {
    let account = AccountId([7; 20]);
    let mut engine = Engine::new();
    let acct = engine.accounts.entry(account).or_default();
    acct.positions.insert(HELD, Position { qty: Fixed::from_int(1), entry: Fixed::from_int(100) });
    let all = [ABSENT, NO_POSITION, NO_BET, NO_OPEN_TIME, NO_LEVELS];
    let absent = |but: MarketId, also: &[MarketId]| -> BTreeSet<MarketId> {
        all.iter().chain(also).copied().filter(|market| *market != but).collect()
    };
    let left = |kind, count, absent| Left { owner: account, kind, count, absent, probe: None };
    acct.positions.set_left(left(EntryKind::Position, Some(1), absent(NO_POSITION, &[])));
    acct.binaries.set_left(left(EntryKind::Bet, Some(1), absent(NO_BET, &[HELD])));
    acct.opened_at.set_left(left(EntryKind::OpenTime, None, absent(NO_OPEN_TIME, &[HELD])));
    acct.levels.set_left(left(EntryKind::Levels, None, absent(NO_LEVELS, &[HELD])));
    engine.build_indexes_but_levels();
    (engine, account)
}

/// Returns the payload a read ends with, or `None` when the read finishes.
fn ends(read: impl FnOnce()) -> Option<Missing> {
    catch_unwind(AssertUnwindSafe(read)).err().map(|payload| *payload.downcast().expect("a payload"))
}
