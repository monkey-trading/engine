//! An account's entries a witness leaves out (`account::Held`). A witness gives an account whole, or gives part of its
//! positions, bets, orders, open times and levels: those at every market it gives, those its unit reads by key, and
//! for each kind the keys at which it proves the account holds none. It states how many positions, bets and orders it
//! left out, which the account's leaf and count leaf commit, so the check binds those counts to the root.
//!
//! Every account given in part has its entries at every market given decided, given or proven absent, so a market's
//! holders, levels, trailing stops and bets, which the step's indexes take from the accounts given, are each a whole
//! market's among them. Only the entries a market's kind can hold: a binary strike's bets, which a CFD market holds
//! none of, and any other market's positions, open times and levels, which a strike holds none of, as a position and a
//! bet at one market share its position leaf and an open time or levels belong to a position. An account's orders are
//! keyed by id, not by market, so while the witness leaves out any account's orders a read of a market's resting
//! orders ends the step (`hot_indexes::triggers`).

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

/// Whether an account's map has its entry at `key` decided: held whole, given, or proven absent.
fn decided<V>(held: &Held<MarketId, V>, key: &MarketId) -> bool {
    held.given_get(key).is_some() || held.left().is_none_or(|left| left.absent.contains(key))
}

/// Checks that every account given in part has its entries at each market given decided, those its kind can hold.
/// Error cases:
/// - a market given whose spec is no spec
/// - an account given in part whose bet at a binary strike given, or position, open time or levels at another market
///   given, the witness neither gives nor proves absent
pub(super) fn check_decided(engine: &Engine) -> Result<(), WitnessError> {
    // A strike only in the range the engine lists them at (`Engine::lists_binary`).
    let binary: BTreeMap<MarketId, bool> = (*engine.markets)
        .iter()
        .map(|(id, market)| {
            let listed = if engine.in_binary_range(*id) { market.spec.is_binary() } else { Some(false) };
            listed.map(|binary| (*id, binary))
        })
        .collect::<Option<_>>()
        .ok_or_else(|| WitnessError::Malformed("a market's spec that is no spec".into()))?;
    for acct in (*engine.accounts).values() {
        for (market, binary) in &binary {
            let all = if *binary {
                decided(&acct.binaries, market)
            } else {
                decided(&acct.positions, market) && decided(&acct.opened_at, market) && decided(&acct.levels, market)
            };
            if !all {
                return Err(WitnessError::Malformed(format!(
                    "an account given in part with an entry at market {market} neither given nor proven absent"
                )));
            }
        }
    }
    Ok(())
}

/// The account `id` as a witness gives it under `keep`, with what it leaves out: whole, or its entries at each market
/// given and those `keep` names, with the keys of each kind proven absent among those.
pub(super) fn given(engine: &Engine, keep: &Keep, id: AccountId) -> Option<(Account, Option<LeftEntries>)> {
    let acct = (*engine.accounts).get(&id)?;
    if keep.whole_accounts.contains(&id) {
        return Some((acct.clone(), None));
    }
    let named = |kind: EntryKind| keep.entries.iter().filter(move |(of, k, _)| *of == id && *k == kind).map(|e| e.2);
    // The markets given of the kind that holds `kind`, as the step decides them (`check_decided`), and those named.
    let at = |kind: EntryKind| -> BTreeSet<MarketId> {
        let binary = |market: &MarketId| {
            engine.in_binary_range(*market) && (*engine.markets).get(market).is_some_and(|m| m.spec.binary.is_some())
        };
        let given = keep.markets.iter().copied().filter(|market| binary(market) == (kind == EntryKind::Bet));
        given.chain(named(kind).filter_map(|key| MarketId::try_from(key).ok())).collect()
    };
    let mut left = LeftEntries::default();
    let positions = pick(EntryKind::Position, at(EntryKind::Position), &acct.positions, &mut left.absent);
    let binaries = pick(EntryKind::Bet, at(EntryKind::Bet), &acct.binaries, &mut left.absent);
    let opened_at = pick(EntryKind::OpenTime, at(EntryKind::OpenTime), &acct.opened_at, &mut left.absent);
    let levels = pick(EntryKind::Levels, at(EntryKind::Levels), &acct.levels, &mut left.absent);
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
