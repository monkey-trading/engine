//! From `V116`, what the remaining-state leaf commits about the sets the other leaves hold: the listed markets, by id,
//! the size of each set a command counts or tests for emptiness, and how many entries the collections that left the
//! remaining state from `V114` hold (`merkle::relaid`). A micro-step's witness carries the members a step reads and
//! takes the rest of each set from here (`witness`):
//!
//! - the ids of the markets the witness leaves out. A unit that reads one of those markets ends the step.
//! - the size of each counted set. A step that holds only some of a set's members reads this as the whole set's size.
//! - the moved collections, whole. Their number here shows that the witness gave every entry.
//!
//! The moved collections that this leaf counts have one exception. A witness leaves out the bounds of each market
//! whose bounds its unit does not read. It lists each such market and proves that the root holds the market's bounds
//! (`Given::bounds_left`). The number of moved entries that this leaf commits counts those bounds with the entries
//! given, so the witness cannot leave out any other entry.

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::types::MarketId;

/// The listed markets and the size of each set a command counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetCounts {
    pub market_ids: Vec<MarketId>,
    pub accounts: u64,
    pub awards: u64,
    pub corporate_actions: u64,
    pub credited_refs: u64,
    pub deposits: u64,
    pub distributions: u64,
    pub entitlements: u64,
    pub held_deposits: u64,
    pub legacy_deposits: u64,
    /// The pending markouts, which run from `markout_base` without a gap.
    pub markouts: u64,
    /// The senior notes' queued redemptions, which run without a gap to the ticket before the next.
    pub note_queue: u64,
    pub pending_deposits: u64,
    pub period_results: u64,
    /// The entries of the collections in leaves of their own from `V114` but an account's reversed deposits, which its
    /// reversed-deposit leaf counts. A step's witness gives every one of these entries except the market bounds that
    /// it leaves out. The witness proves that the root holds each market bound it leaves out (`witness`).
    pub relaid: u64,
    pub staked: u64,
    pub staking_refs: u64,
}

impl Engine {
    /// The sets' sizes as they stand, which the remaining-state leaf commits from `V116`. Each is the collection's
    /// length, which for a step's sparse engine is the committed size its witness set (`witness`).
    pub(crate) fn set_counts(&self) -> SetCounts {
        let size = |len: usize| len as u64;
        SetCounts {
            // A step's sparse engine names the markets its witness left out beside those it gives.
            market_ids: self.markets.committed_keys().into_iter().copied().collect(),
            accounts: size(self.accounts.len()),
            awards: size(self.awards.len()),
            corporate_actions: size(self.corporate_actions.len()),
            credited_refs: size(self.credited_refs.len()),
            deposits: size(self.deposits.len()),
            distributions: size(self.distributions.len()),
            entitlements: size(self.entitlements.len()),
            held_deposits: size(self.held_deposits.len()),
            legacy_deposits: size(self.legacy_deposits.len()),
            markouts: size(self.markouts.len()),
            note_queue: size(self.notes.as_ref().map_or(0, |notes| notes.queue.len())),
            pending_deposits: size(self.pending_deposits.len()),
            period_results: size(self.period_results.len()),
            relaid: self.relaid_count(),
            staked: size(self.staked.len()),
            staking_refs: size(self.staking_refs.len()),
        }
    }

    /// The entries of the collections that have leaves of their own from `V114` but the accounts' reversed deposits.
    pub(crate) fn relaid_count(&self) -> u64 {
        let turns = &self.daily_turns;
        let office = self.office().map_or(0, |office| office.served.len() + office.later.len());
        let len = self.operator_election.waiting.len()
            + turns.sets.len()
            + turns.assigned.len()
            + turns.refused.len()
            + self.penalised().count()
            + office
            + self.binaries.models.len()
            + self.launch_terms().len()
            + self.bounded_markets().len()
            + self.governance.pending.len();
        len as u64
    }
}
