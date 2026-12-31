//! From `V114`, the collections that move out of the remaining-state leaf, and an account's reversed deposits out of
//! its own leaf, into leaves of their own, so each of those leaves stays bounded however many entries the mirrors and
//! listings record:
//!
//! - kind 45, a waiting election (its `uint64` epoch, which orders them);
//! - kind 46, a rotation set (`uint32` set);
//! - kind 47, a turn assignment (`uint64` turn);
//! - kind 51, a refused turn's set (`uint64` turn);
//! - kind 48, a penalised member's haircut and withheld share (`address` candidate);
//! - kind 52, an account's time in office in the open epoch (`address` account);
//! - kind 53, a stint in office after the open epoch's end (`uint64` place in their order);
//! - kind 54, a frozen binary model (`uint32` model);
//! - kind 57, an underlying's binary launch terms (`uint32` market) with their place in the order first named;
//! - kind 55, a market's pending listing notice, launch bands and proposed listing (`uint32` market);
//! - kind 49, a pending governance change (`uint64` proposal) with its place in the order the changes apply from;
//! - kind 56, an account's reversed deposit (`address` account, `uint64` place in their order), the account's
//!   reversed-deposit leaf then holding their count (`merkle::reversed`).
//!
//! Each value hashes its JSON encoding.
//!
//! `V114`'s activation moves them one a unit (`merkle::relayout`), in that order, each collection by its key. Until the
//! last has moved the remaining-state leaf and the reversed-deposit leaves hold those still to move and the
//! remaining-state leaf the last moved, so every unit's root commits them all.

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::binary::BinaryUnderlying;
use crate::engine::Engine;
use crate::governance::PendingChange;
use crate::listing_bounds::{LaunchBands, ListingNotice};
use crate::market::MarketSpec;
use crate::merkle::tree::LeafUpdate;
use crate::merkle::{json_hash, keccak};
use crate::protocol::ProtocolVersion;
use crate::staking::TimeInOffice;
use crate::tracked::{Missing, missing};
use crate::types::{AccountId, MarketId, Millis};

const WAITING_ELECTION: u8 = 45;
const ROTATION_SET: u8 = 46;
const TURN_ASSIGNMENT: u8 = 47;
const OPERATOR_FAULT: u8 = 48;
const PENDING_CHANGE: u8 = 49;
const REFUSED_TURN: u8 = 51;
const OFFICE_SERVED: u8 = 52;
const OFFICE_STINT: u8 = 53;
const FROZEN_MODEL: u8 = 54;
const MARKET_BOUNDS: u8 = 55;
const REVERSED_DEPOSIT: u8 = 56;
const LAUNCH_TERMS: u8 = 57;

/// An entry of a collection that has a leaf of its own from `V114`, by the key its leaf is under. The order the variants
/// and their keys sort in is the order `V114`'s activation moves them in (`merkle::relayout`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Relaid {
    /// A waiting election, by epoch.
    Election(u64),
    RotationSet(u32),
    /// A turn assignment, by turn.
    Assignment(u64),
    /// A refused turn's set, by turn.
    RefusedTurn(u64),
    /// A penalised member's haircut and withheld share, by candidate.
    Fault(AccountId),
    /// An account's time in office in the open epoch.
    Served(AccountId),
    /// A stint in office after the open epoch's end, by its place in their order.
    Stint(u64),
    /// A frozen binary model, by id.
    Model(u32),
    /// An underlying's binary launch terms, by market.
    Launch(MarketId),
    /// A market's pending listing notice, launch bands and proposed listing.
    MarketBounds(MarketId),
    /// A pending governance change, by proposal.
    Pending(u64),
    /// An account's reversed deposit, by its place in their order.
    Reversed(AccountId, u64),
}

/// A penalised member's leaf: when its haircut started decaying, and what the haircuts withheld of its share in the
/// open epoch.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
struct FaultLeaf {
    #[serde(skip_serializing_if = "Option::is_none")]
    haircut_since: Option<Millis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    withheld: Option<i64>,
}

/// A pending change's leaf: the change, and its place in the order the changes apply from.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
struct PendingLeaf<'a> {
    position: u64,
    change: &'a PendingChange,
}

/// An underlying's launch terms' leaf: the terms, and their place in the order the underlyings were first named.
#[derive(Serialize)]
struct LaunchLeaf<'a> {
    position: u64,
    terms: &'a BinaryUnderlying,
}

/// A market's leaf of the bounds the operator and the votes hold its listing to.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
struct MarketBoundsLeaf<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<&'a ListingNotice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_bands: Option<&'a LaunchBands>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposed_listing: Option<&'a MarketSpec>,
}

impl Relaid {
    /// The key of the entry's leaf.
    pub fn key(self) -> B256 {
        match self {
            Relaid::Election(epoch) => keccak(&[&[WAITING_ELECTION], &epoch.to_be_bytes()]),
            Relaid::RotationSet(set) => keccak(&[&[ROTATION_SET], &set.to_be_bytes()]),
            Relaid::Assignment(turn) => keccak(&[&[TURN_ASSIGNMENT], &turn.to_be_bytes()]),
            Relaid::RefusedTurn(turn) => keccak(&[&[REFUSED_TURN], &turn.to_be_bytes()]),
            Relaid::Fault(candidate) => keccak(&[&[OPERATOR_FAULT], &candidate.0]),
            Relaid::Served(account) => keccak(&[&[OFFICE_SERVED], &account.0]),
            Relaid::Stint(at) => keccak(&[&[OFFICE_STINT], &at.to_be_bytes()]),
            Relaid::Model(model) => keccak(&[&[FROZEN_MODEL], &model.to_be_bytes()]),
            Relaid::Launch(market) => keccak(&[&[LAUNCH_TERMS], &market.to_be_bytes()]),
            Relaid::MarketBounds(market) => keccak(&[&[MARKET_BOUNDS], &market.to_be_bytes()]),
            Relaid::Pending(proposal) => keccak(&[&[PENDING_CHANGE], &proposal.to_be_bytes()]),
            Relaid::Reversed(account, at) => keccak(&[&[REVERSED_DEPOSIT], &account.0, &at.to_be_bytes()]),
        }
    }
}

impl Engine {
    /// Every entry of the collections that move, in the order `V114`'s activation moves them.
    pub(crate) fn relaid_entries(&self) -> Vec<Relaid> {
        let turns = &self.daily_turns;
        let office = self.office();
        let mut entries: Vec<Relaid> =
            self.operator_election.waiting.iter().map(|e| Relaid::Election(e.epoch)).collect();
        entries.extend(turns.sets.keys().map(|set| Relaid::RotationSet(*set)));
        entries.extend(turns.assigned.keys().map(|turn| Relaid::Assignment(*turn)));
        entries.extend(turns.refused.keys().map(|turn| Relaid::RefusedTurn(*turn)));
        entries.extend(self.penalised().map(Relaid::Fault));
        entries.extend(office.into_iter().flat_map(|office| office.served.keys().map(|id| Relaid::Served(*id))));
        entries.extend(office.into_iter().flat_map(|office| (0..office.later.len() as u64).map(Relaid::Stint)));
        entries.extend(self.binaries.models.keys().map(|model| Relaid::Model(*model)));
        entries.extend(self.launch_terms().iter().map(|terms| Relaid::Launch(terms.market)));
        entries.extend(self.bounded_markets().into_iter().map(Relaid::MarketBounds));
        entries.extend(self.governance.pending.iter().map(|change| Relaid::Pending(change.proposal)));
        for (account, reversed) in self.reversed_deposits.iter() {
            entries.extend((0..reversed.deposits.len() as u64).map(|at| Relaid::Reversed(*account, at)));
        }
        entries
    }

    /// The members with a haircut or a share withheld, by candidate.
    pub(crate) fn penalised(&self) -> impl Iterator<Item = AccountId> + '_ {
        let faults = &self.operator_faults;
        let members: BTreeSet<AccountId> = faults.haircuts.keys().chain(faults.withheld.keys()).copied().collect();
        members.into_iter()
    }

    /// The markets with a pending listing notice, launch bands or a proposed listing.
    pub(crate) fn bounded_markets(&self) -> BTreeSet<MarketId> {
        let bounds = &self.operator_bounds;
        // With those a micro-step's witness proves held and leaves out (`OperatorBounds::left_out`).
        let markups = (*bounds.markups).keys().chain(bounds.markups.left_out());
        let bands = (*bounds.launch_bands).keys().chain(bounds.launch_bands.left_out());
        let listings = (*bounds.proposed_listings).keys().chain(bounds.proposed_listings.left_out());
        markups.chain(bands).chain(listings).copied().collect()
    }

    /// The binary launch terms of each underlying, in the order first named.
    pub(crate) fn launch_terms(&self) -> &[BinaryUnderlying] {
        self.binaries.launch.as_ref().map_or(&[], |launch| &launch.underlyings)
    }

    /// The open epoch's time in office, once staking counts it.
    pub(crate) fn office(&self) -> Option<&TimeInOffice> {
        self.staking.as_ref().and_then(|staking| staking.office.as_ref())
    }

    /// Records that `entry` changed, for the state root. A market's bounds a micro-step's witness left out end the step,
    /// as their leaf would be written from none of them.
    pub(crate) fn record_relaid(&mut self, entry: Relaid) {
        if let Relaid::MarketBounds(market) = entry
            && self.operator_bounds.left_out().contains(&market)
        {
            missing(Missing::Entries);
        }
        self.changed.relaid.insert(entry);
    }

    /// Records the leaves of every refused turn, before and after a change that may drop some.
    pub(crate) fn record_refused_turns(&mut self) {
        let turns: Vec<u64> = self.daily_turns.refused.keys().copied().collect();
        self.changed.relaid.extend(turns.into_iter().map(Relaid::RefusedTurn));
    }

    /// Records the leaves of the open epoch's time in office, before and after a change that may drop some.
    pub(crate) fn record_office(&mut self) {
        let Some(office) = self.office() else { return };
        let served: Vec<Relaid> = office.served.keys().map(|id| Relaid::Served(*id)).collect();
        let stints = (0..office.later.len() as u64).map(Relaid::Stint);
        let entries: Vec<Relaid> = served.into_iter().chain(stints).collect();
        self.changed.relaid.extend(entries);
    }

    /// Records the leaves of `account`'s reversed deposits, before and after a change that may move or drop some.
    pub(crate) fn record_reversed(&mut self, account: AccountId) {
        let held = self.reversed_deposits.get(&account).map_or(0, |reversed| reversed.deposits.len());
        self.changed.relaid.extend((0..held as u64).map(|at| Relaid::Reversed(account, at)));
    }

    /// The leaf writes of `entries`, each its value's hash while it is in a leaf of its own, `None` once it is not.
    pub(super) fn relaid_updates(&self, entries: &BTreeSet<Relaid>) -> Vec<LeafUpdate> {
        if self.protocol_version < ProtocolVersion::V114 {
            return Vec::new();
        }
        let hash = |entry: Relaid| self.is_relaid(entry).then(|| self.relaid_hash(entry)).flatten();
        entries.iter().map(|&entry| LeafUpdate::hashed(entry.key(), hash(entry))).collect()
    }

    /// Every entry in a leaf of its own, for a tree built afresh.
    pub(super) fn every_relaid(&self) -> BTreeSet<Relaid> {
        if self.protocol_version < ProtocolVersion::V114 {
            return BTreeSet::new();
        }
        self.relaid_entries().into_iter().filter(|entry| self.is_relaid(*entry)).collect()
    }

    /// The hash of `entry`'s value, `None` while it is not recorded.
    fn relaid_hash(&self, entry: Relaid) -> Option<B256> {
        match entry {
            Relaid::Election(epoch) => {
                // The waiting elections' epochs rise strictly (`relayout`).
                let waiting = &self.operator_election.waiting;
                waiting.binary_search_by_key(&epoch, |election| election.epoch).ok().map(|at| json_hash(&waiting[at]))
            }
            Relaid::RotationSet(set) => self.daily_turns.sets.get(&set).map(json_hash),
            Relaid::Assignment(turn) => self.daily_turns.assigned.get(&turn).map(json_hash),
            Relaid::RefusedTurn(turn) => self.daily_turns.refused.get(&turn).map(json_hash),
            Relaid::Fault(candidate) => {
                let faults = &self.operator_faults;
                let leaf = FaultLeaf {
                    haircut_since: faults.haircuts.get(&candidate).copied(),
                    withheld: faults.withheld.get(&candidate).copied(),
                };
                (leaf.haircut_since.is_some() || leaf.withheld.is_some()).then(|| json_hash(&leaf))
            }
            Relaid::Served(account) => self.office()?.served.get(&account).map(json_hash),
            Relaid::Stint(at) => self.office()?.later.get(usize::try_from(at).ok()?).map(json_hash),
            Relaid::Model(model) => self.binaries.models.get(&model).map(json_hash),
            Relaid::Launch(market) => {
                let launched = self.launch_terms();
                let position = launched.iter().position(|terms| terms.market == market)?;
                Some(json_hash(&LaunchLeaf { position: position as u64, terms: &launched[position] }))
            }
            Relaid::MarketBounds(market) => {
                let bounds = &self.operator_bounds;
                let leaf = MarketBoundsLeaf {
                    notice: (*bounds.markups).get(&market),
                    launch_bands: (*bounds.launch_bands).get(&market),
                    proposed_listing: (*bounds.proposed_listings).get(&market),
                };
                (leaf.notice.is_some() || leaf.launch_bands.is_some() || leaf.proposed_listing.is_some())
                    .then(|| json_hash(&leaf))
            }
            Relaid::Pending(proposal) => {
                let pending = &self.governance.pending;
                let position = pending.iter().position(|change| change.proposal == proposal)?;
                Some(json_hash(&PendingLeaf { position: position as u64, change: &pending[position] }))
            }
            Relaid::Reversed(account, at) => {
                self.reversed_deposits.get(&account)?.deposits.get(usize::try_from(at).ok()?).map(json_hash)
            }
        }
    }
}

#[cfg(test)]
#[path = "relaid_tests.rs"]
mod tests;
