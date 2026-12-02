//! The sub-account leaves, from `V94`: kind 40 holds a sub-account's owner and index (`sub_accounts`), keyed
//! by the sub-account's address. The value hashes its JSON encoding, and the account leaf the vault's exit
//! hashes is unchanged.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::engine::Engine;
use crate::merkle::{json_hash, keccak};
use crate::types::AccountId;

const SUB_ACCOUNT: u8 = 40;

/// The key of sub-account `account`'s leaf.
pub fn sub_account_key(account: AccountId) -> B256 {
    keccak(&[&[SUB_ACCOUNT], &account.0])
}

impl Engine {
    /// The leaves of the sub-accounts `accounts`, those changed since the last root, by key.
    pub(super) fn sub_account_leaves(&self, accounts: &BTreeSet<AccountId>) -> Vec<(B256, Option<B256>)> {
        accounts.iter().map(|&id| (sub_account_key(id), self.sub_accounts.get(&id).map(json_hash))).collect()
    }
}
