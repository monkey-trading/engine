//! From `V116`, kind 50: a market's trailing-stop peaks (`levels::peaks`), the record prices each side's stops follow,
//! in a leaf of their own keyed by the market's `uint32` id, absent while both sides are empty. Before `V116` the
//! market's leaf held them; from it the market's leaf keeps only the count of stops they cover, so a step that carries
//! every market's leaf does not carry up to `MAX_PEAKS_PER_SIDE` entries a side for each, and reads a market's peaks
//! only when that market prices or a trail is set. The value hashes the JSON encoding of the two sides.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::B256;
use serde::Serialize;

use crate::engine::Engine;
use crate::levels::{Peak, TrailPeaks};
use crate::merkle::{json_hash, keccak};
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

const TRAIL_PEAKS: u8 = 50;

/// What a peaks leaf's value hashes.
#[derive(Serialize)]
struct PeaksLeaf<'a> {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    highs: &'a BTreeMap<u64, Peak>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    lows: &'a BTreeMap<u64, Peak>,
}

/// The key of `market`'s peaks leaf.
pub fn trail_peaks_key(market: MarketId) -> B256 {
    keccak(&[&[TRAIL_PEAKS], &market.to_be_bytes()])
}

/// The value hash of a market's peaks leaf, `None` while both sides are empty.
pub(crate) fn trail_peaks_hash(peaks: &TrailPeaks) -> Option<B256> {
    let (highs, lows) = peaks.sides();
    (!highs.is_empty() || !lows.is_empty()).then(|| json_hash(&PeaksLeaf { highs, lows }))
}

impl Engine {
    /// Records that `market`'s peaks changed, for the state root.
    pub(crate) fn record_peaks(&mut self, market: MarketId) {
        if self.protocol_version >= ProtocolVersion::V116 {
            self.changed.peaks.insert(market);
        }
    }

    /// The peaks leaves of `markets`, by key: none before `V116`.
    pub(super) fn peaks_leaves(&self, markets: &BTreeSet<MarketId>) -> Vec<(B256, Option<B256>)> {
        if self.protocol_version < ProtocolVersion::V116 {
            return Vec::new();
        }
        // Peaks a witness left out were not changed, or the unit that changed them ended the step.
        let held = |market: &MarketId| (*self.markets).get(market).is_none_or(|m| !m.trail_peaks.is_elided());
        markets
            .iter()
            .filter(|market| held(market))
            .map(|&market| {
                let hash = (*self.markets).get(&market).and_then(|m| trail_peaks_hash(&m.trail_peaks));
                (trail_peaks_key(market), hash)
            })
            .collect()
    }

    /// Every market with a peaks leaf, for a tree built afresh.
    pub(super) fn peaked_markets(&self) -> BTreeSet<MarketId> {
        if self.protocol_version < ProtocolVersion::V116 {
            return BTreeSet::new();
        }
        (*self.markets)
            .iter()
            .filter(|(_, market)| trail_peaks_hash(&market.trail_peaks).is_some())
            .map(|(id, _)| *id)
            .collect()
    }
}
