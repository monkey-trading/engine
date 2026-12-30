//! This module defines how the marks cache authenticates its rows.
//!
//! Each row carries a tag, the first 16 bytes of an HMAC-SHA256 over the row's stored fields. The HMAC's key is the
//! run key, which is derived from the enclave's marks key and the file's run nonce. A row that the host rewrote, or
//! copied from another file or an earlier run, therefore fails verification.
//!
//! The rows of one market and resolution form a chain, as `chain` describes. The store holds each chain's committed
//! anchor in memory. A committed anchor is the bucket and tag of the chain's floor and of its head. Every write
//! advances the anchors atomically with its commit, and every read checks them.
//!
//! The module holds:
//!
//! - the coverage that a backfill recorded;
//! - the HMAC that binds every stored row to the enclave key that wrote it;
//! - the chained-index head that anchors each market and resolution chain at recovery re-derivation.
//!
//! This module does not read or write rows. `merge`, `chain` and `reader` check and write the tags that this module
//! defines.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use engine_core::types::{MarketId, Millis};

use crate::history::marks::Resolution;
use crate::history::marks::store::chain::ChainUpdates;

/// The coverage that one backfill recorded. It holds the depths the config asked for and the retentions that pruned
/// the seed. A later config that asks for more runs the backfill again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Coverage {
    pub depths: (Millis, Millis, Millis),
    pub retentions: (Millis, Millis, Millis, Option<Millis>),
}

/// One committed end of a chain, its floor or its head. It holds the bucket's window start and the bucket's tag, as
/// anchored in memory and advanced by every write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChainHead {
    pub bucket: Millis,
    pub tag: [u8; 16],
}

/// One pair's committed chain anchor, which holds the pair's floor and head as this node's writes left them. A file
/// whose floor or head differs from the anchor shows a rollback or a deletion, and the reader rejects it. The links of
/// each row bind any change between the floor and the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChainAnchor {
    pub floor: ChainHead,
    pub head: ChainHead,
}

/// One cache file's run nonce, 16 random bytes stored inside the file. The nonce is drawn when the file is created,
/// and again by the recovery reset. The next run reads it to verify the rows it imports. The nonce is public, because
/// the run key is derived from it and from the enclave's marks key, as `run_mac` describes.
pub(crate) type Epoch = [u8; 16];

/// Returns the authenticator of one cache file, an HMAC under the run key. The run key is derived from the enclave's
/// marks key and the file's `epoch`. A row captured from another file, or from an earlier run's file, does not verify
/// under it. The host therefore cannot put such a row back into a running cache.
pub(crate) fn run_mac(mac_key: &[u8; 32], epoch: &Epoch) -> hmac::Hmac<sha2::Sha256> {
    use hmac::Mac;
    let mut derive = <hmac::Hmac<sha2::Sha256> as hmac::digest::KeyInit>::new_from_slice(mac_key)
        .expect("HMAC takes a key of any length");
    derive.update(b"engine.marks.cache.run.v1");
    derive.update(epoch);
    let key: [u8; 32] = derive.finalize().into_bytes().into();
    <hmac::Hmac<sha2::Sha256> as hmac::digest::KeyInit>::new_from_slice(&key).expect("HMAC takes a key of any length")
}

/// The pinned rows of one pair, as bucket and committed tag. A row is pinned in two cases:
///
/// - a write rewrote it after a row was written above it;
/// - a write re-linked it, at any time.
///
/// A successor binds the tag that its predecessor carried when the successor was written. A window's closing row
/// vouches, through its link, for the span it closes. For a pinned row, the committed tag is therefore the only
/// version that a read or a write accepts.
pub(crate) type Pins = BTreeMap<Millis, [u8; 16]>;

/// The buckets that a write rewrote in place, by pair. `anchor_updates` reads their tags at commit.
pub(crate) type Rewrites = BTreeMap<(MarketId, Resolution), BTreeSet<Millis>>;

/// What one write commits for a pair. It holds the pair's anchor, the tags of the rows the write rewrote, and whether
/// the write re-bound the whole pair. A write that re-bound the whole pair clears the pair's pins.
#[derive(Debug, Clone)]
pub(crate) struct PairCommit {
    pub anchor: ChainAnchor,
    pub rewritten: Pins,
    pub rebound: bool,
}

/// The committed state of every market and resolution pair. Recovery re-derivation establishes it, and every write
/// advances it atomically with the write's commit.
///
/// The store and its readers share one value. The writer merges in the pairs that a transaction touched. Before a
/// reader serves a page, it checks one pair's floor and head, and the rows pinned between them or at them.
#[derive(Debug, Clone, Default)]
pub(crate) struct ChainAnchors {
    anchors: BTreeMap<(MarketId, Resolution), ChainAnchor>,
    pins: BTreeMap<(MarketId, Resolution), Arc<Pins>>,
}

impl ChainAnchors {
    /// Returns the committed floor and head of `pair`. Returns `None` when the pair holds no rows.
    pub(crate) fn get(&self, pair: &(MarketId, Resolution)) -> Option<&ChainAnchor> {
        self.anchors.get(pair)
    }

    /// Returns the pairs that hold rows.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &(MarketId, Resolution)> {
        self.anchors.keys()
    }

    /// Returns every committed anchor, by pair.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&(MarketId, Resolution), &ChainAnchor)> {
        self.anchors.iter()
    }

    /// Commits `anchor` for `pair`.
    pub(crate) fn insert(&mut self, pair: (MarketId, Resolution), anchor: ChainAnchor) {
        self.anchors.insert(pair, anchor);
    }

    /// Returns the rows pinned for `pair`. The set is shared, so a reader holds the set it checked a page against
    /// while the writer advances.
    pub(crate) fn pins(&self, pair: (MarketId, Resolution)) -> Arc<Pins> {
        self.pins.get(&pair).cloned().unwrap_or_default()
    }

    /// Merges a transaction's commits. `Some` replaces the pair's anchor and pins the rows the transaction rewrote.
    /// `None` removes a pair whose every bucket the transaction deleted. Pins below the floor are removed. The pin set
    /// is copied only when it changes.
    pub(crate) fn apply(&mut self, updates: ChainUpdates) {
        for (pair, commit) in updates {
            let Some(commit) = commit else {
                self.anchors.remove(&pair);
                self.pins.remove(&pair);
                continue;
            };
            let floor = commit.anchor.floor.bucket;
            self.anchors.insert(pair, commit.anchor);
            let pinned = self.pins.entry(pair).or_default();
            let expired = pinned.first_key_value().is_some_and(|(bucket, _)| *bucket < floor);
            if commit.rebound || expired || !commit.rewritten.is_empty() {
                let pinned = Arc::make_mut(pinned);
                if commit.rebound {
                    pinned.clear();
                }
                while pinned.first_key_value().is_some_and(|(bucket, _)| *bucket < floor) {
                    pinned.pop_first();
                }
                pinned.extend(commit.rewritten);
            }
        }
    }
}

/// The fields of a row that its tag covers, as stored. They are the OHLC prices, the provenance, the predecessor
/// bucket in the chained index, and the tag that the predecessor carried when this row was written. `prev` and
/// `prev_tag` are `None` for the chain's floor row.
pub(crate) struct Row<'a> {
    pub open: &'a str,
    pub high: &'a str,
    pub low: &'a str,
    pub close: &'a str,
    pub provenance: &'a str,
    pub prev: Option<Millis>,
    pub prev_tag: Option<[u8; 16]>,
}

/// Returns the tag of one row, the first half of an HMAC of every stored field under the cache file's run key. The
/// run key comes from `run_mac`. A row that the host rewrote, or captured from another file or an earlier run,
/// therefore fails verification.
pub(crate) fn tag(
    mac: &hmac::Hmac<sha2::Sha256>,
    market: MarketId,
    resolution: Resolution,
    bucket: Millis,
    row: &Row,
) -> [u8; 16] {
    use hmac::Mac;
    let mut mac = mac.clone();
    for number in [i64::from(market), resolution as i64, bucket] {
        mac.update(&number.to_be_bytes());
        mac.update(&[0]);
    }
    for text in [row.open, row.high, row.low, row.close, row.provenance] {
        mac.update(text.as_bytes());
        mac.update(&[0]);
    }
    match row.prev {
        Some(prev) => {
            mac.update(&[1]);
            mac.update(&prev.to_be_bytes());
        }
        None => mac.update(&[0]),
    }
    match row.prev_tag {
        Some(prev_tag) => {
            mac.update(&[1]);
            mac.update(&prev_tag);
        }
        None => mac.update(&[0]),
    }
    mac.finalize().into_bytes()[..16].try_into().expect("16 bytes from a 32-byte digest")
}
