//! From `V113`, what the remaining-state leaf commits about the sets the other leaves hold: the listed markets, by id,
//! and the size of each set a command walks, counts or tests for emptiness. A micro-step's witness carries the members
//! a step reads and takes the rest of each set from here (`witness`): every market, since each step reads each
//! market's leaves, and for the other sets their sizes, which a step that holds only some members reads as the whole
//! set's.

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::types::MarketId;

/// The listed markets and the size of each set a command counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    pub staked: u64,
    pub staking_refs: u64,
}

impl Engine {
    /// The sets' sizes as they stand, which the remaining-state leaf commits from `V113`. Each is the collection's
    /// length, which for a step's sparse engine is the committed size its witness set (`witness`).
    pub(crate) fn set_counts(&self) -> SetCounts {
        let size = |len: usize| len as u64;
        SetCounts {
            market_ids: (*self.markets).keys().copied().collect(),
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
            staked: size(self.staked.len()),
            staking_refs: size(self.staking_refs.len()),
        }
    }
}
