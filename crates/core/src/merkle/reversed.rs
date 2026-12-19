//! The reversed-deposit leaves, from `V83`: kind 36 holds an account's deposits whose principal a
//! reversal took and what the house has written off against it since (`deposits::write_offs`). The value
//! hashes its JSON encoding, and the account leaf the vault's exit hashes is unchanged. From `V114` each deposit has a
//! leaf of its own (`merkle::relaid`), and kind 36 holds how many there are, with those `V114`'s activation has still
//! to move.

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::Serialize;

use crate::deposits::{ReversedDeposit, ReversedDeposits};
use crate::engine::Engine;
use crate::merkle::{json_hash, keccak};
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

const REVERSED_DEPOSITS: u8 = 36;

/// From `V114`, an account's reversed-deposit leaf: how many deposits it keeps, and those not yet in leaves of their
/// own.
#[derive(Serialize)]
struct ReversedRest<'a> {
    count: u64,
    #[serde(skip_serializing_if = "<[ReversedDeposit]>::is_empty")]
    deposits: &'a [ReversedDeposit],
}

/// The key of `account`'s reversed-deposit leaf.
pub fn reversed_deposits_key(account: AccountId) -> B256 {
    keccak(&[&[REVERSED_DEPOSITS], &account.0])
}

impl Engine {
    /// The reversed-deposit leaves of `accounts`, those changed since the last root, by key, `None` for
    /// one removed.
    pub(super) fn reversed_deposit_leaves(&self, accounts: &BTreeSet<AccountId>) -> Vec<(B256, Option<B256>)> {
        accounts
            .iter()
            .map(|&id| {
                (reversed_deposits_key(id), self.reversed_deposits.get(&id).map(|kept| self.reversed_hash(id, kept)))
            })
            .collect()
    }

    /// The hash of `account`'s reversed-deposit leaf holding `kept`.
    fn reversed_hash(&self, account: AccountId, kept: &ReversedDeposits) -> B256 {
        if self.protocol_version < ProtocolVersion::V114 {
            return json_hash(kept);
        }
        let held = kept.deposits.len();
        let moved = self.reversed_moved(account, held);
        // While `V114`'s activation moves entries, an account none of whose deposits has moved keeps its encoding, so
        // a tree kept from before it and one built afresh agree at every unit; its first move touches the leaf.
        if moved == 0 && self.relayout.is_some() {
            return json_hash(kept);
        }
        json_hash(&ReversedRest { count: held as u64, deposits: &kept.deposits[moved..] })
    }
}
