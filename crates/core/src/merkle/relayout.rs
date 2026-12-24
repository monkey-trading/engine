//! `V114`'s activation moving the collections that take leaves of their own (`merkle::relaid`) one entry a unit, in
//! the order of their `Relaid` keys: each collection in turn, each by its key. The engine keeps the last entry moved,
//! which the remaining-state leaf commits, and finds the next from it with a lookup in that entry's collection, so a
//! unit reads the entry it moves and its neighbour. Two collections are not kept in their keys' order, and a unit scans
//! them whole: the binary underlyings' launch terms, one for each underlying the parameters have named, which only a
//! listed market can be from `V114`, and the changes waiting out their notice, at most
//! `governance::MAX_PENDING_CHANGES`.

use std::ops::Bound::{self, Excluded, Unbounded};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::merkle::Relaid;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

/// While `V114`'s activation moves entries into leaves of their own: the last it has moved, `None` before the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RelayoutCursor {
    pub last: Option<Relaid>,
}

/// The collections that move, in the order their `Relaid` keys sort in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Collection {
    Elections,
    Sets,
    Assignments,
    Refused,
    Faults,
    Served,
    Stints,
    Models,
    Launch,
    MarketBounds,
    Pending,
    Reversed,
}

const COLLECTIONS: [Collection; 12] = [
    Collection::Elections,
    Collection::Sets,
    Collection::Assignments,
    Collection::Refused,
    Collection::Faults,
    Collection::Served,
    Collection::Stints,
    Collection::Models,
    Collection::Launch,
    Collection::MarketBounds,
    Collection::Pending,
    Collection::Reversed,
];

impl Relaid {
    /// The collection the entry is of.
    fn collection(self) -> Collection {
        match self {
            Relaid::Election(_) => Collection::Elections,
            Relaid::RotationSet(_) => Collection::Sets,
            Relaid::Assignment(_) => Collection::Assignments,
            Relaid::RefusedTurn(_) => Collection::Refused,
            Relaid::Fault(_) => Collection::Faults,
            Relaid::Served(_) => Collection::Served,
            Relaid::Stint(_) => Collection::Stints,
            Relaid::Model(_) => Collection::Models,
            Relaid::Launch(_) => Collection::Launch,
            Relaid::MarketBounds(_) => Collection::MarketBounds,
            Relaid::Pending(_) => Collection::Pending,
            Relaid::Reversed(..) => Collection::Reversed,
        }
    }
}

/// The keys past `key`, or every key with none.
fn past<K>(key: Option<K>) -> (Bound<K>, Bound<K>) {
    (key.map_or(Unbounded, Excluded), Unbounded)
}

/// The least of `keys` past `after`, if any.
fn least_past<K: Ord + Copy>(keys: impl Iterator<Item = K>, after: Option<K>) -> Option<K> {
    keys.filter(|key| after.is_none_or(|after| *key > after)).min()
}

impl Engine {
    /// Whether `entry` is in a leaf of its own: never before `V114`, always from it but while its activation moves
    /// entries, then those up to the last it moved.
    pub(crate) fn is_relaid(&self, entry: Relaid) -> bool {
        if self.protocol_version < ProtocolVersion::V114 {
            return false;
        }
        match self.relayout {
            None => true,
            Some(cursor) => cursor.last.is_some_and(|last| entry <= last),
        }
    }

    /// At `V114`'s activation from `from`, once nothing else in it changes them: keeps binary state for the underlyings
    /// named only, and starts moving the collections' entries into leaves of their own, if there are any, one a unit
    /// of the command's early phase. An activation from before `V23` runs in its command's dispatch, which has no such
    /// units, so it moves them all at once.
    pub(crate) fn activate_relayout(&mut self, from: ProtocolVersion) {
        self.prune_binary_state();
        self.relayout = self.next_relaid(None).map(|_| RelayoutCursor { last: None });
        while from < ProtocolVersion::V23 && self.relayout_next().is_some() {}
    }

    /// Moves the next entry into its leaf, returning whether another is left to move; `None` with none moving. The
    /// activation's own unit may close a staking epoch after it starts the relayout, leaving none to move.
    pub(crate) fn relayout_next(&mut self) -> Option<bool> {
        let cursor = self.relayout?;
        let Some(entry) = self.next_relaid(cursor.last) else {
            self.relayout = None;
            return Some(false);
        };
        self.record_relaid(entry);
        if let Relaid::Reversed(account, _) = entry {
            // The account's reversed-deposit leaf holds those still to move.
            self.reversed_deposits.touched_mut().insert(account);
        }
        let more = self.next_relaid(Some(entry)).is_some();
        self.relayout = more.then_some(RelayoutCursor { last: Some(entry) });
        Some(more)
    }

    /// The least entry past `after` in the order the activation moves them, `None` past the last.
    fn next_relaid(&self, after: Option<Relaid>) -> Option<Relaid> {
        let from = after.map(Relaid::collection);
        COLLECTIONS.into_iter().filter(|collection| from.is_none_or(|from| *collection >= from)).find_map(
            |collection| {
                // Past `after` within its own collection, and from the first of each later one.
                let within = after.filter(|after| after.collection() == collection);
                self.next_in(collection, within)
            },
        )
    }

    /// The least entry of `collection` past `after`, an entry of it, or its first.
    fn next_in(&self, collection: Collection, after: Option<Relaid>) -> Option<Relaid> {
        let turns = &self.daily_turns;
        let faults = &self.operator_faults;
        let bounds = &self.operator_bounds;
        match (collection, after) {
            (Collection::Elections, after) => {
                let after = after.map(|after| if let Relaid::Election(epoch) = after { epoch } else { unreachable!() });
                // The waiting elections' epochs rise strictly, as each is mirrored after the last.
                let waiting = &self.operator_election.waiting;
                let at = waiting.partition_point(|election| after.is_some_and(|after| election.epoch <= after));
                waiting.get(at).map(|election| Relaid::Election(election.epoch))
            }
            (Collection::Sets, after) => {
                let key = if let Some(Relaid::RotationSet(set)) = after { Some(set) } else { None };
                turns.sets.range(past(key)).next().map(|(set, _)| Relaid::RotationSet(*set))
            }
            (Collection::Assignments, after) => {
                let key = if let Some(Relaid::Assignment(turn)) = after { Some(turn) } else { None };
                turns.assigned.range(past(key)).next().map(|(turn, _)| Relaid::Assignment(*turn))
            }
            (Collection::Refused, after) => {
                let key = if let Some(Relaid::RefusedTurn(turn)) = after { Some(turn) } else { None };
                turns.refused.range(past(key)).next().map(|(turn, _)| Relaid::RefusedTurn(*turn))
            }
            (Collection::Faults, after) => {
                let key = if let Some(Relaid::Fault(member)) = after { Some(member) } else { None };
                let haircut = faults.haircuts.range(past(key)).next().map(|(member, _)| *member);
                let withheld = faults.withheld.range(past(key)).next().map(|(member, _)| *member);
                haircut.into_iter().chain(withheld).min().map(Relaid::Fault)
            }
            (Collection::Served, after) => {
                let key = if let Some(Relaid::Served(account)) = after { Some(account) } else { None };
                let office = self.office()?;
                office.served.range(past(key)).next().map(|(account, _)| Relaid::Served(*account))
            }
            (Collection::Stints, after) => {
                let at = if let Some(Relaid::Stint(at)) = after { at + 1 } else { 0 };
                (at < self.office()?.later.len() as u64).then_some(Relaid::Stint(at))
            }
            (Collection::Models, after) => {
                let key = if let Some(Relaid::Model(model)) = after { Some(model) } else { None };
                self.binaries.models.range(past(key)).next().map(|(model, _)| Relaid::Model(*model))
            }
            (Collection::Launch, after) => {
                let after = after.map(|after| if let Relaid::Launch(market) = after { market } else { unreachable!() });
                least_past(self.launch_terms().iter().map(|terms| terms.market), after).map(Relaid::Launch)
            }
            (Collection::MarketBounds, after) => {
                let key = if let Some(Relaid::MarketBounds(market)) = after { Some(market) } else { None };
                let next = |keys: Option<&u32>| keys.copied();
                let markups = next(bounds.markups.range(past(key)).next().map(|(id, _)| id));
                let bands = next(bounds.launch_bands.range(past(key)).next().map(|(id, _)| id));
                let listings = next(bounds.proposed_listings.range(past(key)).next().map(|(id, _)| id));
                markups.into_iter().chain(bands).chain(listings).min().map(Relaid::MarketBounds)
            }
            (Collection::Pending, after) => {
                let after =
                    after.map(|after| if let Relaid::Pending(proposal) = after { proposal } else { unreachable!() });
                least_past(self.governance.pending.iter().map(|change| change.proposal), after).map(Relaid::Pending)
            }
            (Collection::Reversed, after) => {
                if let Some(Relaid::Reversed(account, at)) = after {
                    let held = self.reversed_deposits.get(&account).map_or(0, |kept| kept.deposits.len() as u64);
                    if at + 1 < held {
                        return Some(Relaid::Reversed(account, at + 1));
                    }
                }
                let key = if let Some(Relaid::Reversed(account, _)) = after { Some(account) } else { None };
                let next = self.reversed_deposits.range(past(key)).next();
                next.map(|(account, _)| Relaid::Reversed(*account, 0))
            }
        }
    }

    /// How many of `account`'s reversed deposits are in leaves of their own, of the `held` it has: they move last, so
    /// none while an earlier collection moves.
    pub(super) fn reversed_moved(&self, account: AccountId, held: usize) -> usize {
        if self.protocol_version < ProtocolVersion::V114 {
            return 0;
        }
        match self.relayout.map(|cursor| cursor.last) {
            None => held,
            Some(Some(Relaid::Reversed(last, at))) if last == account => usize::try_from(at).map_or(held, |at| at + 1),
            Some(Some(Relaid::Reversed(last, _))) if last > account => held,
            Some(_) => 0,
        }
    }
}
