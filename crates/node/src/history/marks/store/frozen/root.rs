//! This module computes the root that a daily snapshot carries over the rows of its frozen marks copy, as
//! `Frozen::root`.
//!
//! The root is the root of an Ethereum Merkle-Patricia trie over the rows. Alloy-trie's `HashBuilder` builds it from
//! keys in order, and holds only the path to the last key it accepted. A copy of any size is therefore hashed, and
//! checked, in one pass that holds one row at a time.
//!
//! A row's key is big-endian and has three parts:
//!
//! - the market, 4 bytes;
//! - the resolution's storage tag, 1 byte;
//! - the bucket, 8 bytes, with the sign bit flipped so that the bytes sort in the same order as the numbers.
//!
//! Keys therefore sort in the order the copy is read, by market, resolution and bucket. A row's value is the
//! keccak-256 of `ROW_TAG` and every other column the row stores, each length-prefixed or flagged. Those columns are
//! the OHLC prices, the provenance, the bucket the row links to below it, the row's tag and the tag it binds.
//!
//! A row that is changed, added, removed or moved to another key gives another root.
//!
//! This module does not read the copy. `walk` reads it and adds each row to the root.

use alloy_trie::{HashBuilder, Nibbles};
use anyhow::ensure;
use engine_core::eip712::B256;
use engine_core::types::{MarketId, Millis};
use sha3::{Digest, Keccak256};

use crate::history::marks::Resolution;
use crate::history::marks::store::SnapRow;

/// The bytes that a row's value hashes first. No other hash that the node makes starts with them.
const ROW_TAG: &[u8] = b"engine.marks.frozen.row.v1";

/// A row's key in the trie, made of its market, resolution tag and bucket, and ordered as the copy is read.
type Key = [u8; 13];

/// The root over a frozen copy's rows, built as they are read in key order.
#[derive(Default)]
pub(super) struct Root {
    builder: HashBuilder,
    last: Option<Key>,
}

impl Root {
    /// Adds `row`, of `market` at `resolution`, to the trie. The row must come after the last row added.
    /// Error cases:
    /// - the row does not come after the last one in key order
    pub(super) fn add(&mut self, market: MarketId, resolution: Resolution, row: &SnapRow) -> anyhow::Result<()> {
        let key = key(market, resolution, row.bucket);
        ensure!(
            self.last.is_none_or(|last| last < key),
            "the frozen {market} {resolution:?} bucket at {} is out of order",
            row.bucket
        );
        // The key is in order, as checked above. `add_leaf` asserts that order.
        self.builder.add_leaf(Nibbles::unpack(key), value(row).as_slice());
        self.last = Some(key);
        Ok(())
    }

    /// Returns the root over the rows added. With no rows, it returns alloy-trie's empty root.
    pub(super) fn finish(mut self) -> B256 {
        self.builder.root()
    }
}

/// Returns the key of the row of `market` at `resolution` and `bucket`.
fn key(market: MarketId, resolution: Resolution, bucket: Millis) -> Key {
    let mut key = [0; 13];
    key[..4].copy_from_slice(&market.to_be_bytes());
    key[4] = resolution as u8;
    key[5..].copy_from_slice(&(bucket.cast_unsigned() ^ (1 << 63)).to_be_bytes());
    key
}

/// Returns the value of `row`, the keccak-256 of `ROW_TAG` and every column the row stores besides its key.
fn value(row: &SnapRow) -> B256 {
    let mut hash = Keccak256::new();
    hash.update(ROW_TAG);
    for text in [&row.open, &row.high, &row.low, &row.close, &row.provenance] {
        hash.update((text.len() as u64).to_be_bytes());
        hash.update(text.as_bytes());
    }
    match row.prev {
        Some(prev) => {
            hash.update([1]);
            hash.update(prev.to_be_bytes());
        }
        None => hash.update([0]),
    }
    hash.update(row.tag);
    match row.prev_tag {
        Some(prev_tag) => {
            hash.update([1]);
            hash.update(prev_tag);
        }
        None => hash.update([0]),
    }
    B256::from(<[u8; 32]>::from(hash.finalize()))
}

#[cfg(test)]
mod tests;
