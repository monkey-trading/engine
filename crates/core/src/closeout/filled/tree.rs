//! The tree over a set of touched accounts: a sparse Merkle tree hashed as the state tree is (`merkle`), keyed by each
//! account's address in the first 20 bytes of its key, so the order of its keys is the order of the accounts, and a
//! `witness::Part` of it proves which accounts it holds. An engine that runs a command unit by unit keeps it beside the
//! set (`AccountTree`); a micro-step reads a part of it, in which the next account after another is the least key past
//! it the part decides (`least_after`).

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::B256;

use crate::merkle::tree::{LeafUpdate, StateTree};
use crate::merkle::{EMPTY, bit};
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;
use crate::witness::{OffPath, Part};

/// Each member's value hash: the tree records only which accounts it holds.
pub(crate) const MEMBER: B256 = B256::with_last_byte(1);

/// A set's tree as an engine that holds every member keeps it: its last committed version, and the writes since.
#[derive(Debug, Default)]
pub(crate) struct AccountTree {
    tree: StateTree,
    /// Each account written since the last root, and whether it is a member now.
    pending: BTreeMap<B256, bool>,
}

impl AccountTree {
    /// The tree over `accounts`.
    pub(crate) fn over(accounts: &BTreeSet<AccountId>) -> Self {
        let pending = accounts.iter().map(|account| (account_key(*account), true)).collect();
        let mut tree = Self { tree: StateTree::default(), pending };
        tree.root();
        tree
    }

    /// Records that `account` is a member, or is not, from the next root on.
    pub(crate) fn write(&mut self, account: AccountId, member: bool) {
        self.pending.insert(account_key(account), member);
    }

    /// The root, committing the writes since the last one and letting the versions before it go.
    pub(crate) fn root(&mut self) -> B256 {
        if !self.pending.is_empty() || self.tree.newest().is_none() {
            let updates = std::mem::take(&mut self.pending)
                .into_iter()
                .map(|(key, member)| LeafUpdate::hashed(key, member.then_some(MEMBER)))
                .collect();
            self.tree.advance(updates);
            let (root, _) = self.tree.commit(0, ProtocolVersion::LATEST, None);
            self.tree.release(0, root);
            self.tree.collect(self.tree.garbage());
        }
        self.tree.newest().map_or(EMPTY, |version| version.root())
    }

    /// The part of the tree at its last root on the paths to `accounts`, or none while writes wait for a root.
    pub(crate) fn part(&self, accounts: impl IntoIterator<Item = AccountId>) -> Option<Part> {
        if !self.pending.is_empty() {
            return None;
        }
        let keys: Vec<B256> = accounts.into_iter().map(account_key).collect();
        Some(self.tree.newest().map_or(Part::Empty, |version| self.tree.part(version, &keys)))
    }
}

/// The key of `account` in a tree of touched accounts: its address, then twelve zero bytes.
pub(crate) fn account_key(account: AccountId) -> B256 {
    let mut key = [0u8; 32];
    key[..20].copy_from_slice(&account.0);
    B256::from(key)
}

/// The account a key names: none for a key whose last twelve bytes are not zero, which no tree of accounts holds.
pub(crate) fn key_account(key: &B256) -> Option<AccountId> {
    let (address, rest) = key.split_at(20);
    rest.iter().all(|byte| *byte == 0).then(|| AccountId(address.try_into().expect("20 bytes")))
}

/// The least key of `part`'s tree past `after`, or its least with none: a leaf, or none where the part shows none past
/// it.
/// Error cases:
/// - a subtree off the part's paths holds keys past `after` that may come before any leaf it shows
pub(crate) fn least_after(part: &Part, after: Option<&B256>) -> Result<Option<B256>, OffPath> {
    least_in(part, after, 0)
}

/// `least_after` within the subtree `node` at `depth`, where `after`, when given, shares the subtree's path: every key
/// of a subtree that does not share it lies past it.
fn least_in(node: &Part, after: Option<&B256>, depth: usize) -> Result<Option<B256>, OffPath> {
    match node {
        Part::Empty => Ok(None),
        Part::Leaf { key, .. } => Ok(after.is_none_or(|after| key > after).then_some(*key)),
        // Two or more leaves, some of which may lie past `after` and before any later one the part shows.
        Part::Opaque { .. } => Err(OffPath(after.copied().unwrap_or(EMPTY))),
        Part::Branch(left, right) => match after {
            Some(key) if bit(key, depth) => least_in(right, after, depth + 1),
            Some(_) => match least_in(left, after, depth + 1)? {
                Some(found) => Ok(Some(found)),
                None => least_in(right, None, depth + 1),
            },
            None => match least_in(left, None, depth + 1)? {
                Some(found) => Ok(Some(found)),
                None => least_in(right, None, depth + 1),
            },
        },
    }
}
