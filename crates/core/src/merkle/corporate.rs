//! The captured holdings, from `V118`: kind 70 holds a holder's quantity at a pending corporate action's capture,
//! keyed by `keccak256(abi.encodePacked(uint8 70, address account, bytes id))`, the account and the action's UTF-8
//! id (`corporate::holdings`). The value hashes `abi.encode(int128 quantity)`, in `Fixed`'s raw units. The action's
//! own leaf (kind 21) keeps its instruction and how many holders it took.

use std::collections::BTreeSet;

use alloy_primitives::B256;
use alloy_sol_types::SolValue;

use crate::Fixed;
use crate::engine::Engine;
use crate::merkle::keccak;
use crate::types::AccountId;

const CORPORATE_HOLDING: u8 = 70;

/// The key of `account`'s holding in corporate action `id`.
pub fn corporate_holding_key(id: &str, account: AccountId) -> B256 {
    keccak(&[&[CORPORATE_HOLDING], &account.0, id.as_bytes()])
}

/// The value hash of a captured holding's leaf.
pub fn corporate_holding_hash(quantity: Fixed) -> B256 {
    keccak(&[&quantity.raw().abi_encode()])
}

impl Engine {
    /// The siblings proving `account`'s holding in corporate action `id` against the last state root computed, from the
    /// root down: `None` before the first root under `V9`, or when that root holds no such leaf.
    pub fn corporate_holding_siblings(&self, id: &str, account: AccountId) -> Option<Vec<B256>> {
        let (tree, version) = self.committed()?;
        tree.siblings(version, &corporate_holding_key(id, account))
    }

    /// The leaves of the captured holdings `keys`, those changed since the last root, by key, `None` for one removed.
    pub(super) fn corporate_holding_leaves(&self, keys: &BTreeSet<(String, AccountId)>) -> Vec<(B256, Option<B256>)> {
        keys.iter()
            .map(|key| {
                let (id, account) = key;
                (
                    corporate_holding_key(id, *account),
                    self.corporate_holdings.get(key).copied().map(corporate_holding_hash),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_packs_the_account_before_the_id_and_the_value_is_the_quantity_s_abi_word() {
        let account = AccountId([0xab; 20]);
        let mut packed = vec![CORPORATE_HOLDING];
        packed.extend_from_slice(&account.0);
        packed.extend_from_slice(b"div-1");
        assert_eq!(corporate_holding_key("div-1", account), keccak(&[&packed]));
        // A short's quantity is negative, sign-extended to the word.
        let quantity: Fixed = "-2.5".parse().unwrap();
        let mut word = [0xff_u8; 32];
        word[16..].copy_from_slice(&quantity.raw().to_be_bytes());
        assert_eq!(corporate_holding_hash(quantity), keccak(&[&word]));
    }
}
