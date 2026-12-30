//! The state tree. From protocol `V9`, the state root is the root of a binary sparse Merkle tree
//! over the engine's state, hashed with keccak-256 so that a contract can check a proof against a
//! posted root. A command changes a few entries, and the next root rehashes only those entries and
//! the nodes above them.
//!
//! Layout, in Solidity terms:
//! - **Keys.** Each entry has a 32-byte key, `keccak256(abi.encodePacked(uint8 kind, id))`, where
//!   kind 0 is the engine's remaining state (no id), 1 an account (`address`), 2 a market
//!   (`uint32`), 3 an account's request nonce (`address`), 4 a credited custody reference (its
//!   UTF-8 bytes), 5 a pending markout (its `uint64` index; see `Engine::markout_base`), 6 a
//!   resting order (its `uint64` id), 7 a position (`address` account, `uint32` market), from
//!   `V19` 8 an account's emission entitlement (`address`) and 9 its emission period result
//!   (`address`), from `V20` 10 an exact custody receipt (its UTF-8 reference), 11 a
//!   transaction-local deposit's current receipt index (its UTF-8 transaction reference), and 12
//!   legacy principal awaiting canonical evidence (its historical custody reference's UTF-8 bytes),
//!   and from `V22` 32 a withdrawal approval (`address` account, `uint64` nonce) and 33 a queued
//!   withdrawal (`uint64` request seq). Approval value hashes bind the exact payable fields
//!   ([`withdrawal_approval_hash`]). From `V23`, kind 21 holds a pending corporate instruction and,
//!   before `V118`, its entitlement snapshot, and kind 22 a retained corporate identity (UTF-8 id bytes); their values
//!   hash the canonical JSON. From `V25`, kind 13 is an account's cumulative USDC distribution
//!   (`address`), kind 14 its staked MONKEY balance, and from `V27` kind 15 a credited staking
//!   mirror reference (its UTF-8 bytes). From `V38`, kind 24 holds the exit terms (no id), and the
//!   queued withdrawal (33) and receipt-backed pending deposit (34) leaves are ABI-encoded for the
//!   vault's exit (`exit.rs`). From `V54`, kind 25 is an account's toxicity score (`address`) and
//!   kind 26 a market's markout spread history (`uint32`) (`toxicity.rs`). From `V55`, kind 27 is a
//!   position's open time (`address` account, `uint32` market) (`open_time.rs`). From `V59`, kind 28 is
//!   an account's volume book (`address`) (`volume.rs`). From `V77`, kind 35 is an unfinalised credit
//!   (its receipt's UTF-8 reference), ABI-encoded as a pending deposit's leaf is, as a receipt-backed
//!   held deposit's leaf (33) is too (`credits.rs`). From `V79`, kind 29 is a position's take profit
//!   and stop loss (`address` account, `uint32` market) (`levels.rs`). From `V89`, kind 37 is an award a vote
//!   approved (its `uint64` id) (`awards.rs`). From `V91`, kind 38 is a pending deposit's record and kind 39 a held
//!   deposit's (its UTF-8 reference), each beside the deposit's own leaf (`records.rs`). From `V94`, kind 40 is a
//!   sub-account's owner and index (`address` sub-account) (`sub_accounts.rs`). From `V95`, kind 41 is an account's
//!   senior notes (`address`) and kind 42 a queued redemption of them (its `uint64` ticket), and each holding is also a
//!   position leaf at the notes' market, whose market leaf every root writes (`notes.rs`). From `V116`, kind 44 counts
//!   an account's resting orders, pending markouts and open bet holdings (`address`) (`counts.rs`), kind 50 holds a
//!   market's trailing-stop peaks (`uint32`) (`peaks.rs`), and the remaining state names the listed markets and the
//!   size of each set a command counts or tests for emptiness (`sets.rs`).
//!   From `V118`, kind 70 is a holder's quantity at a pending corporate action's capture (`address` account, the
//!   action's UTF-8 id), and the action's leaf (21) keeps its instruction and how many holders it took
//!   (`corporate.rs`). From `V119`, kinds 58 to 66 hold the committed custody indexes a command reads, kind 58 with
//!   no id (`custody.rs`). In protocol version `V123` and later, kind 71 holds each of the largest parts of the
//!   remaining state. Its key is a tag, then the part's own key for a part of one underlying or benchmark
//!   (`lodged.rs`).
//! - **Paths.** The key's bits, most significant first, are the path from the root: bit `d`,
//!   `(uint256(key) >> (255 - d)) & 1`, picks the child at depth `d + 1`, 0 left and 1 right.
//! - **Leaves.** `keccak256(abi.encodePacked(bytes1(0x00), key, valueHash))`; each kind's
//!   `valueHash` is in `leaf.rs`.
//! - **Nodes.** `keccak256(abi.encodePacked(bytes1(0x01), left, right))`. The distinct first bytes
//!   keep a leaf from passing as a node, and a node as a leaf.
//! - **Empty subtree.** `bytes32(0)`.
//! - **Single leaf.** A subtree holding one leaf hashes to that leaf, so each leaf sits at the depth
//!   where its key parts from every other key, and its proof has that many siblings.
//! - **Proofs.** The sibling hashes from the root down to the leaf: `siblings[d]` is the subtree at
//!   depth `d + 1` on the side the key does not take. To check one, hash the leaf, then for `d`
//!   from `siblings.length - 1` down to 0 hash it with `siblings[d]`, the leaf's side given by bit
//!   `d`, and compare the result with the root ([`verify`]).
//! - **Accounts.** An account's proof holds only when it carries exactly the account leaf's
//!   `openPositions` position leaves, in strictly increasing, and so distinct, markets, each with
//!   its market's leaf for the mark ([`AccountProof::verify`]). Checking the count alone would let
//!   one position stand in twice for another, hiding it.
//!
//! The tree lives in memory beside the engine state and is not part of its encoding: an engine
//! rebuilt from its encoding, or by replaying the log, rebuilds the tree at its first root.

mod leaf;
pub use leaf::*;
// An append-only list a walk carries across units by its frontier, the emission close's weights among them.
pub(crate) mod accumulator;
mod proof;
pub use proof::*;
mod proofs;
mod withdrawal;
pub use withdrawal::*;
mod exit;
pub use exit::*;
// From `V89`, each award a vote approved.
mod awards;
pub use awards::award_key;
mod credits;
pub use credits::{ReceiptKind, ReceiptProof, UnfinalisedCreditProof, unfinalised_credit_key};
// From `V119`, the committed custody indexes.
mod custody;
pub use custody::{custody_index_key, custody_state_key};
mod binaries;
mod levels;
pub use binaries::binary_holding_key;
pub(crate) use levels::levels_bound;
pub use levels::{levels_hash, levels_key};
mod open_time;
pub use open_time::{open_time_hash, open_time_key};
mod toxicity;
pub use toxicity::{markout_spread_key, toxicity_score_key};
mod volume;
// From `V83`, each account's reversed deposits awaiting repayment.
mod reversed;
pub use reversed::reversed_deposits_key;
// From `V91`, each pending and held deposit's record.
mod records;
pub(crate) use records::held_record_key;
// From `V94`, each sub-account's owner.
mod sub_accounts;
pub use sub_accounts::sub_account_key;
// From `V118`, each holder's quantity at a corporate action's capture.
mod corporate;
pub use corporate::{corporate_holding_hash, corporate_holding_key};
// From `V95`, the senior notes.
mod notes;
// From `V114`, the collections that move out of the remaining-state leaf.
mod relaid;
mod relayout;
pub use notes::{note_holding_key, note_redemption_key};
pub use relaid::Relaid;
pub use relayout::RelayoutCursor;
// The largest parts of the remaining state, each in a leaf of its own in protocol version `V123` and later.
mod lodged;
mod lodging;
pub use lodged::Lodging;
pub use lodging::LodgingCursor;
// From `V116`, each account's counts, each market's trailing-stop peaks, and the sets the remaining-state leaf sizes.
mod counts;
pub use counts::{AccountCounts, CountsWalk, counts_hash, counts_key};
mod peaks;
pub use peaks::trail_peaks_key;
mod sets;
pub use sets::SetCounts;
pub use volume::volume_key;
pub(crate) mod state;
pub use state::{CommitInputs, RootDelta, RootWork, TreeEvent};
pub mod tree;

#[cfg(test)]
use std::collections::BTreeMap;

use alloy_primitives::B256;
use sha3::{Digest, Keccak256};

/// The hash of an empty subtree.
pub const EMPTY: B256 = B256::ZERO;
/// The first byte hashed into a leaf.
const LEAF_PREFIX: u8 = 0x00;
/// The first byte hashed into a node.
const NODE_PREFIX: u8 = 0x01;

/// What a subtree holds.
#[cfg(test)]
enum Subtree {
    Empty,
    /// One leaf, by its hash.
    Leaf(B256),
    /// Two or more leaves, under a node.
    Node,
}

/// A leaf of another key, as its key and value hash.
pub type Witness = (B256, B256);

/// A sparse Merkle tree over 256-bit keys, laid out as the module docs describe, kept as the oracle
/// the state tree's tests check it against.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct SparseMerkleTree {
    /// Each leaf's hash, by key.
    leaves: BTreeMap<B256, B256>,
    /// Each leaf's value hash, by key, for the leaf an absence proof names beside a key with none.
    values: BTreeMap<B256, B256>,
    /// The hash of each subtree holding two or more leaves, by its depth and the key prefix that
    /// leads to it, with the bits from that depth on cleared.
    nodes: BTreeMap<(usize, B256), B256>,
}

#[cfg(test)]
impl SparseMerkleTree {
    /// The root hash.
    pub(crate) fn root(&self) -> B256 {
        self.hash_of(0, B256::ZERO)
    }

    /// Sets the leaf of each key to its value hash, or removes it for `None`, then rehashes the
    /// nodes above the leaves that changed. Returns how many node hashes that took.
    pub(crate) fn update(&mut self, changes: BTreeMap<B256, Option<B256>>) -> usize {
        let changed: Vec<B256> = changes
            .into_iter()
            .filter_map(|(key, value_hash)| {
                let leaf = value_hash.map(|value_hash| leaf_hash(key, value_hash));
                match value_hash {
                    Some(value_hash) => self.values.insert(key, value_hash),
                    None => self.values.remove(&key),
                };
                let old = match leaf {
                    Some(leaf) => self.leaves.insert(key, leaf),
                    None => self.leaves.remove(&key),
                };
                (old != leaf).then_some(key)
            })
            .collect();
        let mut hashed = 0;
        if !changed.is_empty() {
            self.rehash(0, B256::ZERO, &changed, &mut hashed);
        }
        hashed
    }

    /// The siblings proving the leaf at `key`, from the root down, or `None` when there is no leaf
    /// at `key`.
    pub(crate) fn proof(&self, key: B256) -> Option<Vec<B256>> {
        self.leaves.get(&key)?;
        let mut siblings = Vec::new();
        while matches!(self.subtree(siblings.len(), prefix(&key, siblings.len())), Subtree::Node) {
            let depth = siblings.len();
            let base = prefix(&key, depth);
            let sibling = if bit(&key, depth) { base } else { with_bit(base, depth) };
            siblings.push(self.hash_of(depth + 1, sibling));
        }
        Some(siblings)
    }

    /// The siblings proving there is no leaf at `key`, from the root down, with the one leaf that
    /// holds the place where it would be, if any, or `None` when there is a leaf at `key`.
    pub(crate) fn absence(&self, key: B256) -> Option<(Vec<B256>, Option<Witness>)> {
        let mut siblings = Vec::new();
        loop {
            let depth = siblings.len();
            let base = prefix(&key, depth);
            match self.subtree(depth, base) {
                Subtree::Node => {
                    let sibling = if bit(&key, depth) { base } else { with_bit(base, depth) };
                    siblings.push(self.hash_of(depth + 1, sibling));
                }
                Subtree::Empty => return Some((siblings, None)),
                Subtree::Leaf(_) => {
                    let (other, _) = self.leaves.range(base..=last_under(base, depth)).next()?;
                    let value = *self.values.get(other).expect("every leaf has its value hash");
                    return (*other != key).then_some((siblings, Some((*other, value))));
                }
            }
        }
    }

    /// Rehashes the subtree at `depth` under `prefix`, given the sorted keys under it whose leaves
    /// changed, and returns its hash. Counts each node hash in `hashed`.
    fn rehash(&mut self, depth: usize, prefix: B256, changed: &[B256], hashed: &mut usize) -> B256 {
        let hash = match self.subtree(depth, prefix) {
            Subtree::Node => {
                let (left, right) = changed.split_at(changed.partition_point(|key| !bit(key, depth)));
                let left = self.rehash_child(depth + 1, prefix, left, hashed);
                let right = self.rehash_child(depth + 1, with_bit(prefix, depth), right, hashed);
                let hash = node_hash(left, right);
                *hashed += 1;
                self.nodes.insert((depth, prefix), hash);
                return hash;
            }
            Subtree::Empty => EMPTY,
            Subtree::Leaf(leaf) => leaf,
        };
        // Left with one leaf or none, the subtree has no node. If it had one, removals emptied it,
        // and may have left nodes below it on their paths too.
        if self.nodes.remove(&(depth, prefix)).is_some() {
            let (left, right) = changed.split_at(changed.partition_point(|key| !bit(key, depth)));
            self.rehash_child(depth + 1, prefix, left, hashed);
            self.rehash_child(depth + 1, with_bit(prefix, depth), right, hashed);
        }
        hash
    }

    /// The hash of a child subtree: rehashed when it holds changed leaves, read otherwise.
    fn rehash_child(&mut self, depth: usize, prefix: B256, changed: &[B256], hashed: &mut usize) -> B256 {
        if changed.is_empty() { self.hash_of(depth, prefix) } else { self.rehash(depth, prefix, changed, hashed) }
    }

    /// The hash of the subtree at `depth` under `prefix`.
    fn hash_of(&self, depth: usize, prefix: B256) -> B256 {
        match self.subtree(depth, prefix) {
            Subtree::Empty => EMPTY,
            Subtree::Leaf(leaf) => leaf,
            // `rehash` stores the node of every subtree that reaches two leaves.
            Subtree::Node => *self.nodes.get(&(depth, prefix)).expect("a subtree of two or more leaves has a node"),
        }
    }

    /// What the subtree at `depth` under `prefix` holds.
    fn subtree(&self, depth: usize, prefix: B256) -> Subtree {
        let mut leaves = self.leaves.range(prefix..=last_under(prefix, depth)).map(|(_, leaf)| *leaf);
        match (leaves.next(), leaves.next()) {
            (None, _) => Subtree::Empty,
            (Some(leaf), None) => Subtree::Leaf(leaf),
            (Some(_), Some(_)) => Subtree::Node,
        }
    }
}

/// The hash of the leaf at `key` with `value_hash`.
pub fn leaf_hash(key: B256, value_hash: B256) -> B256 {
    keccak(&[&[LEAF_PREFIX], key.as_slice(), value_hash.as_slice()])
}

/// The hash of a node over its two children.
pub fn node_hash(left: B256, right: B256) -> B256 {
    keccak(&[&[NODE_PREFIX], left.as_slice(), right.as_slice()])
}

/// Whether `siblings`, from the root down, lead from the leaf at `key` with `value_hash` to `root`.
pub fn verify(root: B256, key: B256, value_hash: B256, siblings: &[B256]) -> bool {
    if siblings.len() > 256 {
        return false;
    }
    let top = siblings.iter().enumerate().rev().fold(leaf_hash(key, value_hash), |hash, (depth, sibling)| {
        if bit(&key, depth) { node_hash(*sibling, hash) } else { node_hash(hash, *sibling) }
    });
    top == root
}

/// Whether `siblings`, from the root down, show `root` holding no leaf at `key`: the place `key`
/// would take is empty, or holds `other`, a leaf of another key that shares the path to it.
pub fn verify_absent(root: B256, key: B256, other: Option<Witness>, siblings: &[B256]) -> bool {
    if siblings.len() > 256 {
        return false;
    }
    let start = match other {
        None => EMPTY,
        Some((other_key, value_hash)) => {
            if other_key == key || (0..siblings.len()).any(|depth| bit(&other_key, depth) != bit(&key, depth)) {
                return false;
            }
            leaf_hash(other_key, value_hash)
        }
    };
    let top = siblings.iter().enumerate().rev().fold(start, |hash, (depth, sibling)| {
        if bit(&key, depth) { node_hash(*sibling, hash) } else { node_hash(hash, *sibling) }
    });
    top == root
}

/// keccak-256 over the concatenation of `parts`.
pub(crate) fn keccak(parts: &[&[u8]]) -> B256 {
    let mut hasher = Keccak256::new();
    parts.iter().for_each(|part| hasher.update(part));
    B256::from(<[u8; 32]>::from(hasher.finalize()))
}

/// Bit `depth` of `key`, counting from the most significant: whether its path turns right there.
pub(crate) fn bit(key: &B256, depth: usize) -> bool {
    key[depth / 8] & (0x80 >> (depth % 8)) != 0
}

#[cfg(test)]
/// `key` with every bit from `depth` on cleared: the prefix of its subtree at `depth`.
fn prefix(key: &B256, depth: usize) -> B256 {
    let mut out = *key;
    for (i, byte) in out.iter_mut().enumerate() {
        *byte &= !low_bits(depth, i);
    }
    out
}

#[cfg(test)]
/// `prefix` with every bit from `depth` on set: the last key under it at `depth`.
fn last_under(prefix: B256, depth: usize) -> B256 {
    let mut out = prefix;
    for (i, byte) in out.iter_mut().enumerate() {
        *byte |= low_bits(depth, i);
    }
    out
}

#[cfg(test)]
/// `prefix` with bit `depth` set: its right child's prefix.
fn with_bit(prefix: B256, depth: usize) -> B256 {
    let mut out = prefix;
    out[depth / 8] |= 0x80 >> (depth % 8);
    out
}

#[cfg(test)]
/// The bits of byte `i` at or past bit `depth` of a key.
fn low_bits(depth: usize, i: usize) -> u8 {
    let kept = depth.saturating_sub(i * 8).min(8);
    0xffu8.checked_shr(kept as u32).unwrap_or(0)
}

#[cfg(test)]
mod tests;
