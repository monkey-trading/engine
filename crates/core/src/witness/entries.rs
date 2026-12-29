//! This module sets which of an account's entries a witness leaves out (`account::Held`).
//!
//! A witness gives an account whole or in part. For an account given in part, it gives positions, bets, open times and
//! levels by market. At each market where it gives one of them, it gives or proves absent every entry of all four
//! kinds. That market is then decided for the account. A market where the unit queries an index built from the
//! accounts is decided for every account given in part. The market of a keyed read is decided only for the account
//! whose entry the unit reads.
//!
//! The witness gives the orders that the unit looks up by id in the account's orders. It gives all of the account's
//! orders when the unit reads a market's resting orders. It also gives all of them when the unit looks up, in the
//! account's orders, an id that another account holds. For each kind, the witness also proves the keys at which the
//! account holds no entry.
//!
//! The witness states how many positions, bets, orders and pending markouts it left out. The account's leaf and count
//! leaf commit those counts, so the check binds them to the root.
//!
//! Several indexes are built from the accounts given: a market's holders, a strike's holders, and the level and trail
//! indexes. Each is complete for a market only when every account given in part has its entries there decided. A
//! query of an index is a read that learns which accounts the index holds at a market. Each query first calls
//! `Engine::require_decided`, which ends the step while an account given in part has an entry undecided there. A read
//! of one account's own place in an index is no query. A witness builder's trial finds the markets where the unit
//! queries an index, and the builder decides every account's entries there.
//!
//! A walk of every account that holds a position queries no one market, so it makes no such call. It also visits each
//! account whose positions the witness left out (`HotIndexes::positions_left_out`).
//!
//! An account's orders are keyed by id, not by market. While the witness leaves out any account's orders, a read of a
//! market's resting orders therefore ends the step (`hot_indexes::triggers`).

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::account::{Account, EntryKind, Held, Left, Probe};
use crate::engine::Engine;
use crate::merkle::{binary_holding_key, levels_key, open_time_key, order_key, position_key};
use crate::types::{AccountId, MarketId};
use crate::witness::{Keep, WitnessError};

/// What a witness leaves out of one account given in part.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeftEntries {
    /// How many positions, bets, orders and pending markouts the account holds that the witness leaves out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) positions: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) bets: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) orders: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) markouts: u32,
    /// The keys at which the witness proves the account holds no entry of each kind.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) absent: BTreeSet<(EntryKind, u64)>,
}

/// Whether `n` is zero, for serde.
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Sets on each account `left` names what the witness left out of its entries.
/// Error cases:
/// - an account the witness does not give, or a key that is no key of its kind's, or that the witness both gives and
///   proves absent
pub(super) fn apply(engine: &mut Engine, left: &BTreeMap<AccountId, LeftEntries>) -> Result<(), WitnessError> {
    let malformed = |what: &str| WitnessError::Malformed(format!("an account's entries left out: {what}"));
    for (account, entries) in left {
        let acct = engine.accounts.get_mut(account).ok_or_else(|| malformed("an account it does not give"))?;
        let keys = |kind: EntryKind| entries.absent.iter().filter(move |(of, _)| *of == kind).map(|(_, key)| *key);
        let markets = |kind: EntryKind| -> Result<BTreeSet<MarketId>, WitnessError> {
            keys(kind).map(|key| MarketId::try_from(key).map_err(|_| malformed("a market id"))).collect()
        };
        let count = |n: u32| Some(usize::try_from(n).expect("a count fits"));
        set(
            &mut acct.positions,
            *account,
            EntryKind::Position,
            count(entries.positions),
            markets(EntryKind::Position)?,
        )?;
        set(&mut acct.binaries, *account, EntryKind::Bet, count(entries.bets), markets(EntryKind::Bet)?)?;
        set(&mut acct.orders, *account, EntryKind::Order, count(entries.orders), keys(EntryKind::Order).collect())?;
        set(&mut acct.opened_at, *account, EntryKind::OpenTime, None, markets(EntryKind::OpenTime)?)?;
        set(&mut acct.levels, *account, EntryKind::Levels, None, markets(EntryKind::Levels)?)?;
        if entries.absent.iter().any(|(kind, _)| *kind == EntryKind::Markout) {
            return Err(malformed("a markout proven absent, which is keyed by its place"));
        }
        if entries.markouts > 0 {
            engine.markouts_left.insert(*account, entries.markouts);
        }
    }
    Ok(())
}

/// Sets what the witness left out of one of an account's maps.
/// Error cases:
/// - an entry that the witness both gives and proves absent
fn set<K: Ord + Copy, V>(
    held: &mut Held<K, V>,
    owner: AccountId,
    kind: EntryKind,
    count: Option<usize>,
    absent: BTreeSet<K>,
) -> Result<(), WitnessError> {
    if held.given().any(|(key, _)| absent.contains(key)) {
        return Err(WitnessError::Malformed("an account's entry both given and proven absent".into()));
    }
    // A map the witness leaves nothing out of, as its leaves count, is whole.
    if count != Some(0) {
        held.set_left(Left { owner, kind, count, absent, probe: None });
    }
    Ok(())
}

/// Prepares the engine of a witness builder's trial (`witness::Builder::prove`).
///
/// The trial's witness gives every account whole. This function marks each of an account's maps with `probe` as its
/// record. The trial then reads each account as it is, and records each read that would end a step whose witness gave
/// the account in part. The positions, bets and orders count no entry left out, as the account's leaves count them.
/// The open times and levels have no count, so the trial records any read of all of them.
pub(super) fn probe(engine: &mut Engine, probe: &Probe) {
    let ids: Vec<AccountId> = (*engine.accounts).keys().copied().collect();
    for id in ids {
        let acct = engine.accounts.get_mut(&id).expect("an account given");
        trial(&mut acct.positions, id, EntryKind::Position, Some(0), probe);
        trial(&mut acct.binaries, id, EntryKind::Bet, Some(0), probe);
        trial(&mut acct.orders, id, EntryKind::Order, Some(0), probe);
        trial(&mut acct.opened_at, id, EntryKind::OpenTime, None, probe);
        trial(&mut acct.levels, id, EntryKind::Levels, None, probe);
    }
    engine.clear_touched();
}

/// Marks one of an account's maps for a trial, unless a witness already left entries out of the map.
fn trial<K: Ord, V>(held: &mut Held<K, V>, owner: AccountId, kind: EntryKind, count: Option<usize>, probe: &Probe) {
    if held.left().is_none() {
        held.set_left(Left { owner, kind, count, absent: BTreeSet::new(), probe: Some(probe.clone()) });
    }
}

/// The key of the leaf of each entry `account` holds none of at a key the witness proves absent.
pub(super) fn absent_keys(acct: &Account, account: AccountId) -> Vec<B256> {
    let mut keys: Vec<B256> = Vec::new();
    keys.extend(absent(&acct.positions).map(|market| position_key(account, market)));
    keys.extend(
        absent(&acct.binaries).flat_map(|market| [position_key(account, market), binary_holding_key(account, market)]),
    );
    keys.extend(absent(&acct.opened_at).map(|market| open_time_key(account, market)));
    keys.extend(absent(&acct.levels).map(|market| levels_key(account, market)));
    keys.extend(absent(&acct.orders).map(order_key));
    keys
}

/// The keys at which the witness proves an account's map holds no entry.
fn absent<K: Ord + Copy, V>(held: &Held<K, V>) -> impl Iterator<Item = K> + '_ {
    held.left().into_iter().flat_map(|left| left.absent.iter().copied())
}

/// Returns the account `id` as a witness gives it under `keep`, with what it leaves out. The account is given whole,
/// or in part as the module doc describes. In part, it has every position, bet, open time and levels at each market
/// that `keep.decided` contains. It has the same at the market of each such entry of this account that `keep.entries`
/// contains. It has the orders whose ids `keep.entries` lists for this account. It has all of its orders when
/// `keep.orders_whole` is set. It also has all of them when another account holds an order id that `keep.entries`
/// lists for this account. The keys among those at which the account holds no entry are proven absent.
pub(super) fn given(engine: &Engine, keep: &Keep, id: AccountId) -> Option<(Account, Option<LeftEntries>)> {
    let acct = (*engine.accounts).get(&id)?;
    if keep.whole_accounts.contains(&id) {
        return Some((acct.clone(), None));
    }
    let named = |kind: EntryKind| keep.entries.iter().filter(move |(of, k, _)| *of == id && *k == kind).map(|e| e.2);
    // The witness decides every kind of entry together at each market where it decides any of them. A position and a
    // bet at one market would share the position's leaf. A position's open time and levels have leaves of their own,
    // which a root writes beside the position's leaf. The markets are those where the unit queries an index built
    // from the accounts (`Engine::require_decided`). They also include the markets of this account's positions, bets,
    // open times and levels that the unit reads.
    let kinds = [EntryKind::Position, EntryKind::Bet, EntryKind::OpenTime, EntryKind::Levels];
    let named_markets = kinds.into_iter().flat_map(named).filter_map(|key| MarketId::try_from(key).ok());
    let markets: BTreeSet<MarketId> = keep.decided.iter().copied().chain(named_markets).collect();
    let mut left = LeftEntries::default();
    let positions = pick(EntryKind::Position, markets.clone(), &acct.positions, &mut left.absent);
    let binaries = pick(EntryKind::Bet, markets.clone(), &acct.binaries, &mut left.absent);
    let opened_at = pick(EntryKind::OpenTime, markets.clone(), &acct.opened_at, &mut left.absent);
    let levels = pick(EntryKind::Levels, markets, &acct.levels, &mut left.absent);
    // An order's leaf is keyed by the order's id alone. Where another account holds an order id that this account's
    // unit reads, no witness can prove that this account holds none there. The witness then gives all of this
    // account's orders, and the account's count leaf shows that they are all there are.
    let elsewhere = |order: u64| {
        (*engine.accounts).iter().any(|(other, held)| *other != id && held.orders.given_get(&order).is_some())
    };
    let orders = if keep.orders_whole
        || named(EntryKind::Order).any(|order| acct.orders.given_get(&order).is_none() && elsewhere(order))
    {
        acct.orders.given().map(|(id, order)| (*id, order.clone())).collect()
    } else {
        pick(EntryKind::Order, named(EntryKind::Order).collect(), &acct.orders, &mut left.absent)
    };
    let count = |given: usize, all: usize| u32::try_from(all - given).expect("an account's entries fit a u32");
    left.positions = count(positions.len(), acct.positions.given().count());
    left.bets = count(binaries.len(), acct.binaries.given().count());
    left.orders = count(orders.len(), acct.orders.given().count());
    // The pending markouts the unit reads by place, which the builder gives; its count leaf counts the rest.
    let markouts = engine.markouts_of(id).filter(|at| keep.markouts.contains(at)).count();
    left.markouts = count(markouts, engine.markouts_of(id).count());
    let part = Account {
        positions: positions.into(),
        binaries: binaries.into(),
        opened_at: opened_at.into(),
        levels: levels.into(),
        orders: orders.into(),
        ..acct.clone()
    };
    Some((part, Some(left)))
}

/// The entries of `from` at `keys`, each key it holds none at proven absent.
fn pick<K: Ord + Copy + Into<u64>, V: Clone>(
    kind: EntryKind,
    keys: BTreeSet<K>,
    from: &Held<K, V>,
    absent: &mut BTreeSet<(EntryKind, u64)>,
) -> BTreeMap<K, V> {
    let mut picked = BTreeMap::new();
    for key in keys {
        match from.given_get(&key) {
            Some(value) => drop(picked.insert(key, value.clone())),
            None => drop(absent.insert((kind, key.into()))),
        }
    }
    picked
}
