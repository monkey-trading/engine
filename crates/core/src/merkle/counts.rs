//! From `V116`, kind 44: each account's resting orders, pending markouts and open bet holdings, counted in a leaf keyed
//! by its address and absent while all three are zero. Orders are keyed by a global order id, markouts by their place
//! in the queue and bet holdings beside the positions the account leaf counts, so these counts are what shows a micro-
//! step's witness holds every one of an account's entries (`witness`). The account leaf, which the vault's exit
//! verifier hashes, is unchanged. The value hashes `abi.encode(uint32 orders, uint32 markouts, uint32 bets)`.
//!
//! `V116`'s activation writes the leaf of each account with orders, markouts or bets, one account a unit, in account
//! order (`Engine::write_next_counts`); until its walk ends an account past the walk's cursor has no leaf yet. The
//! remaining-state leaf commits the walk's cursor (`CountsWalk`).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use alloy_primitives::B256;
use alloy_sol_types::SolValue;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::merkle::keccak;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

const COUNTS: u8 = 44;

/// What an account's count leaf holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountCounts {
    /// Its resting orders.
    pub orders: u32,
    /// Its fills' markouts still in the queue.
    pub markouts: u32,
    /// Its open holdings in binary markets.
    pub bets: u32,
}

/// Where `V116`'s activation has written the count leaves to: every account up to `through`, none while it is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CountsWalk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<AccountId>,
}

impl AccountCounts {
    /// Whether every count is zero, so the account has no leaf.
    pub fn is_zero(&self) -> bool {
        *self == AccountCounts::default()
    }
}

/// The key of `account`'s count leaf.
pub fn counts_key(account: AccountId) -> B256 {
    keccak(&[&[COUNTS], &account.0])
}

/// The value hash of a count leaf.
pub fn counts_hash(counts: &AccountCounts) -> B256 {
    keccak(&[&(counts.orders, counts.markouts, counts.bets).abi_encode()])
}

impl Engine {
    /// `account`'s counts: none for an account the engine does not hold.
    pub fn account_counts(&self, account: AccountId) -> AccountCounts {
        let Some(acct) = self.accounts.get(&account) else { return AccountCounts::default() };
        let count = |n: usize| u32::try_from(n).expect("an account's entries are counted in a u32");
        AccountCounts {
            orders: count(acct.orders.len()),
            markouts: count(self.markout_count(account)),
            bets: count(acct.binaries.len()),
        }
    }

    /// Whether `account`'s count leaf is in the root: from `V116`, once the activation's walk has passed it.
    pub(crate) fn counts_committed(&self, account: AccountId) -> bool {
        self.protocol_version >= ProtocolVersion::V116
            && self.counts_walk.is_none_or(|walk| walk.through.is_some_and(|through| account <= through))
    }

    /// Records that `account`'s counts may have changed, for the state root.
    pub(crate) fn record_counts(&mut self, account: AccountId) {
        if self.protocol_version >= ProtocolVersion::V116 {
            self.changed.counts.insert(account);
        }
    }

    /// The count leaves of `accounts`, by key: none before `V116` or for an account the activation has not reached.
    pub(super) fn counts_leaves(&self, accounts: &BTreeSet<AccountId>) -> Vec<(B256, Option<B256>)> {
        accounts
            .iter()
            .filter(|account| self.counts_committed(**account))
            .map(|&account| {
                let counts = self.account_counts(account);
                (counts_key(account), (!counts.is_zero()).then(|| counts_hash(&counts)))
            })
            .collect()
    }

    /// Every account with a count leaf, for a tree built afresh.
    pub(super) fn counted_accounts(&self) -> BTreeSet<AccountId> {
        if self.protocol_version < ProtocolVersion::V116 {
            return BTreeSet::new();
        }
        (*self.accounts)
            .keys()
            .copied()
            .filter(|account| self.counts_committed(*account) && !self.account_counts(*account).is_zero())
            .collect()
    }

    /// From `V116`'s activation, writes the count leaf of the next account after the walk's cursor with orders,
    /// markouts or bets, and returns whether the walk goes on: it ends, and every account's leaf is in the root, once
    /// no account after the cursor has any.
    pub(crate) fn write_next_counts(&mut self) -> bool {
        let Some(walk) = self.counts_walk else { return false };
        // Each account the walk passes is read by key for its counts, so its reads name every account it passes, and a
        // step's witness gives those alone.
        let after = walk.through.map_or(Bound::Unbounded, Bound::Excluded);
        let next = (*self.accounts)
            .range((after, Bound::Unbounded))
            .map(|(account, _)| *account)
            .find(|account| !self.account_counts(*account).is_zero());
        match next {
            Some(account) => {
                self.counts_walk = Some(CountsWalk { through: Some(account) });
                self.changed.counts.insert(account);
                true
            }
            None => {
                self.counts_walk = None;
                false
            }
        }
    }

    /// From `V116`'s activation: sets each market's holders from the accounts, which touches every market, so each leaf
    /// takes its new encoding; records the peaks of each market that has any, for their own leaf; gives sequence 0 to
    /// levels set before `V112`; and starts the walk over the accounts with orders, markouts or bets, if any has some.
    pub(crate) fn start_witness_leaves(&mut self) {
        self.set_holders();
        let peaked = self.peaked_markets();
        self.changed.peaks.extend(peaked);
        // Every levels carries its sequence from here, so one form of them hashes to its leaf (`levels_bound`): levels
        // set before `V112` take sequence 0, which a reopening reads as it read none.
        let unsequenced: Vec<(AccountId, MarketId)> = (*self.accounts)
            .iter()
            .flat_map(|(id, acct)| {
                acct.levels
                    .iter()
                    .filter(|(_, levels)| levels.sequence.is_none())
                    .map(move |(market, _)| (*id, *market))
            })
            .collect();
        for (account, market) in unsequenced {
            let acct = self.accounts.get_mut(&account).expect("listed above");
            acct.levels.get_mut(&market).expect("listed above").sequence = Some(0);
            self.changed.positions.insert((account, market));
        }
        let any = (*self.accounts).keys().any(|account| !self.account_counts(*account).is_zero());
        self.counts_walk = any.then_some(CountsWalk { through: None });
    }

    /// Test support, from `V116`: sets each market's holder count from the accounts, for a state a test built by
    /// editing an engine's encoding, whose counts nothing kept.
    #[doc(hidden)]
    pub fn recount_holders(&mut self) {
        if self.protocol_version >= ProtocolVersion::V116 {
            self.set_holders();
        }
    }

    /// Sets each market's holders to the accounts holding a position in it or, in a binary market, its contracts.
    fn set_holders(&mut self) {
        let mut holders: BTreeMap<MarketId, u32> = BTreeMap::new();
        for acct in (*self.accounts).values() {
            for market in acct.positions.keys().chain(acct.binaries.keys()) {
                *holders.entry(*market).or_default() += 1;
            }
        }
        for (id, market) in self.markets.iter_mut() {
            market.holders = holders.get(id).copied().unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_hash_is_the_abi_encoding_of_the_three_counts() {
        let counts = AccountCounts { orders: 3, markouts: 1, bets: 2 };
        let mut words = [0u8; 96];
        words[31] = 3;
        words[63] = 1;
        words[95] = 2;
        assert_eq!(counts_hash(&counts), keccak(&[&words]));
        assert!(AccountCounts::default().is_zero() && !counts.is_zero());
    }
}
