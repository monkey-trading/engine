//! The commitment a strike's `BinarySettled` logs over its holders' payouts: a binary keccak Merkle tree whose leaves
//! are the holders in ascending order, one each. A leaf is `keccak("engine.binary_payout.v1" ‖ account ‖ market ‖ qty
//! ‖ payout)`, the market as 4 big-endian bytes and each amount as `Fixed`'s 16 big-endian bytes; a node is
//! `keccak("engine.binary_payout.node.v1" ‖ left ‖ right)`; a level's odd last node carries up unchanged. A holder's
//! proof is its leaf's index, the leaf count, and the siblings from the leaf up, so anyone holding the logged root
//! checks that holder's payout without the others. The proof's type is `BinaryPayoutProof`.
//!
//! A settlement under way builds the tree a row at a time and stores only its frontier, `PayoutsFrontier`. The
//! frontier holds the roots of the tree's perfect subtrees, one for each bit set in the count of its leaves. The
//! frontier gives the same root as the whole tree.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::event::Event;
use crate::merkle::keccak;
use crate::types::{AccountId, MarketId};

const LEAF_TAG: &[u8] = b"engine.binary_payout.v1";
const NODE_TAG: &[u8] = b"engine.binary_payout.node.v1";

/// What one holder was paid when a strike settled, as the settlement derives it (`Engine::take_derived`). The history
/// lists it as `Event::BinaryPayout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct BinaryPayoutRow {
    pub account: AccountId,
    pub market: MarketId,
    /// The contracts held: positive yes, negative no.
    pub qty: Fixed,
    pub payout: Fixed,
}

/// One holder's payout at one strike's settlement, with the path from its leaf to the root the strike's
/// `BinarySettled` logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BinaryPayoutProof {
    pub account: AccountId,
    pub market: MarketId,
    pub qty: Fixed,
    pub payout: Fixed,
    /// The leaf's place among the holders, in ascending order, and how many there are.
    pub index: u64,
    pub count: u64,
    /// The siblings from the leaf up; a level where the path's node is the odd last one has none.
    pub siblings: Vec<B256>,
}

/// One strike's tree over its rows as the settlement derives them, a row at a time: the roots of its perfect subtrees,
/// largest first, one for each bit set in the count of its leaves. A level's odd last node carries up, so the tree is
/// those subtrees, each joined to the right of the one before by the node over it and the rest: the same root as
/// `root_of` over every leaf.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PayoutsFrontier {
    #[serde(default)]
    count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    peaks: Vec<B256>,
}

/// One strike's tree over its rows, which the settlement derives in ascending account order: the holders in order,
/// and every level from the leaves up, so many holders' proofs come from one pass over the rows.
#[derive(Clone, Debug)]
pub struct PayoutsTree {
    accounts: Vec<AccountId>,
    levels: Vec<Vec<B256>>,
}

impl BinaryPayoutRow {
    /// The event the history lists the row as.
    pub fn event(&self) -> Event {
        Event::BinaryPayout(*self)
    }

    /// The row's leaf.
    pub fn leaf(&self) -> B256 {
        let market = self.market.to_be_bytes();
        let (qty, payout) = (self.qty.to_be_bytes(), self.payout.to_be_bytes());
        keccak(&[LEAF_TAG, &self.account.0, &market, &qty, &payout])
    }
}

impl BinaryPayoutProof {
    /// The row the proof is of.
    pub fn row(&self) -> BinaryPayoutRow {
        BinaryPayoutRow { account: self.account, market: self.market, qty: self.qty, payout: self.payout }
    }

    /// Whether the row leads to `root` along the path.
    pub fn verify(&self, root: B256) -> bool {
        if self.index >= self.count {
            return false;
        }
        let (mut hash, mut index, mut size) = (self.row().leaf(), self.index, self.count);
        let mut siblings = self.siblings.iter();
        while size > 1 {
            if index % 2 == 1 {
                let Some(left) = siblings.next() else { return false };
                hash = node_hash(*left, hash);
            } else if index + 1 < size {
                let Some(right) = siblings.next() else { return false };
                hash = node_hash(hash, *right);
            }
            (index, size) = (index / 2, size.div_ceil(2));
        }
        siblings.next().is_none() && hash == root
    }
}

impl PayoutsTree {
    /// The tree over `rows`, one strike's rows.
    pub fn new(rows: &[BinaryPayoutRow]) -> Self {
        let accounts = rows.iter().map(|row| row.account).collect();
        let mut levels = vec![rows.iter().map(BinaryPayoutRow::leaf).collect::<Vec<_>>()];
        while levels.last().is_some_and(|level| level.len() > 1) {
            let above = level_above(levels.last().expect("a level"));
            levels.push(above);
        }
        Self { accounts, levels }
    }

    /// The root the settlement logs; zero over no rows.
    pub fn root(&self) -> B256 {
        self.levels.last().and_then(|top| top.first()).copied().unwrap_or(B256::ZERO)
    }

    /// `account`'s proof among `rows`, the rows the tree was built over, or `None` when it held nothing.
    pub fn proof(&self, rows: &[BinaryPayoutRow], account: AccountId) -> Option<BinaryPayoutProof> {
        let index = self.accounts.binary_search(&account).ok()?;
        let siblings = self
            .levels
            .iter()
            .take(self.levels.len() - 1)
            .enumerate()
            .filter_map(|(height, level)| {
                let at = index >> height;
                if at % 2 == 1 { Some(level[at - 1]) } else { level.get(at + 1).copied() }
            })
            .collect();
        let BinaryPayoutRow { qty, payout, market, .. } = rows[index];
        let count = self.accounts.len() as u64;
        Some(BinaryPayoutProof { account, market, qty, payout, index: index as u64, count, siblings })
    }
}

impl PayoutsFrontier {
    /// Adds the next leaf, joining each subtree it completes.
    pub(crate) fn push(&mut self, leaf: B256) {
        let (mut node, mut below) = (leaf, self.count);
        while below & 1 == 1 {
            let left = self.peaks.pop().expect("a subtree for each bit set in the count");
            (node, below) = (node_hash(left, node), below >> 1);
        }
        self.peaks.push(node);
        self.count += 1;
    }

    /// The leaves pushed.
    pub(crate) fn count(&self) -> u64 {
        self.count
    }

    /// The root over the leaves pushed; zero for none.
    pub(crate) fn root(&self) -> B256 {
        let mut peaks = self.peaks.iter().rev();
        let Some(last) = peaks.next() else { return B256::ZERO };
        peaks.fold(*last, |right, peak| node_hash(*peak, right))
    }

    /// Whether it holds a subtree for each bit set in its count, as pushing leaves leaves it, with room for another.
    pub(crate) fn well_formed(&self) -> bool {
        self.peaks.len() == self.count.count_ones() as usize && self.count < u64::MAX
    }
}

/// The node over two children.
pub fn node_hash(left: B256, right: B256) -> B256 {
    keccak(&[NODE_TAG, left.as_slice(), right.as_slice()])
}

/// The root over `leaves`, in order; zero for none.
#[cfg(test)]
fn root_of(mut leaves: Vec<B256>) -> B256 {
    while leaves.len() > 1 {
        leaves = level_above(&leaves);
    }
    leaves.first().copied().unwrap_or(B256::ZERO)
}

/// The level above `nodes`: each pair's node, and an odd last node carried up.
fn level_above(nodes: &[B256]) -> Vec<B256> {
    nodes.chunks(2).map(|pair| if let [left, right] = pair { node_hash(*left, *right) } else { pair[0] }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: u8) -> Vec<BinaryPayoutRow> {
        (1..=count)
            .map(|seed| BinaryPayoutRow {
                account: AccountId([seed; 20]),
                market: 7,
                qty: Fixed::from_int(i64::from(seed) - 3),
                payout: Fixed::from_int(i64::from(seed)),
            })
            .collect()
    }

    #[test]
    fn every_holders_proof_verifies_against_the_root_of_its_rows_and_no_other() {
        for count in 1..=9 {
            let rows = rows(count);
            let tree = PayoutsTree::new(&rows);
            assert_eq!(tree.root(), root_of(rows.iter().map(BinaryPayoutRow::leaf).collect()));
            for row in &rows {
                let proof = tree.proof(&rows, row.account).expect("a holder");
                assert_eq!(proof.row(), *row);
                assert!(proof.verify(tree.root()), "{count} rows, {:?}", row.account);
                let altered = BinaryPayoutProof { payout: proof.payout + Fixed::ONE, ..proof.clone() };
                assert!(!altered.verify(tree.root()), "an altered payout does not verify");
                let moved = BinaryPayoutProof { index: proof.index ^ 1, ..proof };
                assert!(count == 1 || !moved.verify(tree.root()), "nor does another place");
            }
            assert!(tree.proof(&rows, AccountId([0xee; 20])).is_none(), "an account that held nothing has no proof");
        }
    }

    #[test]
    fn the_frontier_reaches_the_root_over_every_leaf_at_every_count() {
        let mut frontier = PayoutsFrontier::default();
        let mut leaves = Vec::new();
        assert_eq!(frontier.root(), B256::ZERO);
        for seed in 0..300u32 {
            let leaf = keccak(&[&seed.to_be_bytes()[..]]);
            frontier.push(leaf);
            leaves.push(leaf);
            assert!(frontier.well_formed(), "{} leaves", leaves.len());
            assert_eq!(frontier.count(), leaves.len() as u64);
            assert_eq!(frontier.root(), root_of(leaves.clone()), "{} leaves", leaves.len());
        }
    }

    #[test]
    fn no_rows_have_the_zero_root_and_a_leaf_binds_every_field() {
        assert_eq!(PayoutsTree::new(&[]).root(), B256::ZERO);
        assert_eq!(root_of(Vec::new()), B256::ZERO);
        let row = rows(1)[0];
        let leaves = [
            BinaryPayoutRow { account: AccountId([9; 20]), ..row },
            BinaryPayoutRow { market: 8, ..row },
            BinaryPayoutRow { qty: -row.qty, ..row },
            BinaryPayoutRow { payout: Fixed::ZERO, ..row },
        ]
        .map(|other| other.leaf());
        assert!(leaves.iter().all(|leaf| *leaf != row.leaf()));
    }
}
