//! The check that an index built from the accounts given is complete for a market, and the holders reads that call it.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::Fixed;
use crate::account::{EntryKind, Left, Position, Probe};
use crate::closeout::Site;
use crate::engine::Engine;
use crate::tracked::Missing;
use crate::types::{AccountId, MarketId};

const HELD: MarketId = 1;
const ABSENT: MarketId = 2;
const UNDECIDED: MarketId = 3;

/// Returns an engine with one account given in part. The account holds a position at `HELD`, is proven to hold none
/// at `ABSENT`, and has its positions at every other market left out. Its other maps are left out with no key decided.
fn partial() -> (Engine, AccountId) {
    let account = AccountId([7; 20]);
    let mut engine = Engine::new();
    let acct = engine.accounts.entry(account).or_default();
    acct.positions.insert(HELD, Position { qty: Fixed::from_int(1), entry: Fixed::from_int(100) });
    let left = |kind, count| Left { owner: account, kind, count, absent: BTreeSet::from([ABSENT]), probe: None };
    acct.positions.set_left(left(EntryKind::Position, Some(1)));
    acct.binaries.set_left(Left { absent: BTreeSet::from([HELD, ABSENT]), ..left(EntryKind::Bet, Some(1)) });
    acct.opened_at.set_left(Left { absent: BTreeSet::from([HELD, ABSENT]), ..left(EntryKind::OpenTime, None) });
    acct.levels.set_left(Left { absent: BTreeSet::from([HELD, ABSENT]), ..left(EntryKind::Levels, None) });
    engine.build_indexes_but_levels();
    (engine, account)
}

/// The payload a read ends with, or `None` when the read finishes.
fn ends(read: impl FnOnce()) -> Option<Missing> {
    catch_unwind(AssertUnwindSafe(read)).err().map(|payload| *payload.downcast().expect("a payload"))
}

#[test]
fn a_market_is_decided_only_where_every_account_given_in_part_has_every_entry_given_or_proven_absent() {
    let (engine, _) = partial();
    assert_eq!(ends(|| engine.require_decided(HELD)), None, "every entry given or proven absent");
    assert_eq!(ends(|| engine.require_decided(ABSENT)), None, "every entry proven absent");
    assert_eq!(ends(|| engine.require_decided(UNDECIDED)), Some(Missing::Undecided(UNDECIDED)));
    // An engine that gives every account whole decides every market.
    let mut whole = Engine::new();
    whole.accounts.entry(AccountId([7; 20])).or_default();
    whole.build_indexes_but_levels();
    assert_eq!(ends(|| whole.require_decided(UNDECIDED)), None);
}

#[test]
fn a_walk_of_a_markets_holders_or_a_weekend_gaps_needs_the_market_decided_and_a_walk_of_every_holder_does_not() {
    let (mut engine, account) = partial();
    assert_eq!(ends(|| drop(engine.next_holder(&Site::Market(HELD), None))), None);
    assert_eq!(engine.next_holder(&Site::Market(HELD), None), Some(account));
    let undecided = Some(Missing::Undecided(UNDECIDED));
    assert_eq!(ends(|| drop(engine.next_holder(&Site::Market(UNDECIDED), None))), undecided);
    let closing = BTreeSet::from([HELD, UNDECIDED]);
    let weekend = Site::Weekend { at: 0, closing: closing.clone() };
    assert_eq!(ends(|| drop(engine.next_holder(&weekend, None))), undecided);
    assert_eq!(ends(|| drop(engine.weekend_holders(&closing))), undecided);
    // An account whose positions were left out is found through its count, whatever market holds them.
    assert_eq!(ends(|| drop(engine.next_holder(&Site::All, None))), None);
}

#[test]
fn a_trial_records_each_market_whose_index_a_unit_reads() {
    let account = AccountId([7; 20]);
    let probe = Probe::default();
    let mut engine = Engine::new();
    let acct = engine.accounts.entry(account).or_default();
    acct.orders.set_left(Left {
        owner: account,
        kind: EntryKind::Order,
        count: Some(0),
        absent: BTreeSet::new(),
        probe: Some(probe.clone()),
    });
    engine.build_indexes_but_levels();
    engine.require_decided(UNDECIDED);
    assert_eq!(probe.reads(), [(None, EntryKind::Position, Some(u64::from(UNDECIDED)))]);
}
