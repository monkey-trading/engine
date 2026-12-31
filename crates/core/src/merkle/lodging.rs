//! This module moves the largest parts of the remaining state into leaves of their own (`merkle::lodged`) when a log
//! activates protocol version `V123`.
//!
//! The activation moves one part a unit, in the order that the `Lodging` variants are declared, then by each part's
//! key. The seven parts that the state always holds move first. Each underlying's surfaces, windows and level, and each
//! benchmark's dated rates, follow in the order of their keys. Until the last part has moved, the remaining-state leaf
//! holds the parts still to move.
//!
//! The engine stores the last part moved, and the remaining-state leaf commits it. A unit finds the next part with a
//! lookup in that part's map, so a unit reads only the part it moves and the one after it.

use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::merkle::Lodging;
use crate::protocol::ProtocolVersion;

/// The progress of the activation of `V123` while it moves parts into leaves of their own. It is `None` once every part
/// has moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LodgingCursor {
    /// The last part moved, or `None` before the first.
    pub last: Option<Lodging>,
}

/// The parts that the state always holds, in the order that they move.
const FIXED: [Lodging; 7] = [
    Lodging::ParamsBinaries,
    Lodging::ParamsGrid,
    Lodging::ParamsNotice,
    Lodging::LaunchGrid,
    Lodging::CeilingListing,
    Lodging::Restrictions,
    Lodging::MarketBaselines,
];

/// Returns the least key of `map` after `after`, or the first key when `after` is `None`.
fn next_key<K: Ord + Clone, V>(map: &BTreeMap<K, V>, after: Option<&K>) -> Option<K> {
    map.range((after.map_or(Unbounded, Excluded), Unbounded)).next().map(|(key, _)| key.clone())
}

impl Engine {
    /// Returns whether `part` has a leaf of its own. No part does in protocol versions up to `V122`. Every part does in
    /// `V123` and later, except while the activation moves them. Then only the parts up to the last one moved do.
    pub(crate) fn is_lodged(&self, part: &Lodging) -> bool {
        if self.protocol_version < ProtocolVersion::V123 {
            return false;
        }
        match &self.lodging {
            None => true,
            Some(cursor) => cursor.last.as_ref().is_some_and(|last| part <= last),
        }
    }

    /// Starts moving the parts into leaves of their own, at the activation of `V123` from `from`. The parts move one a
    /// unit of the command's early phase. An activation from protocol version `V22` or earlier runs in its command's
    /// dispatch. That dispatch has no such units, so the activation moves every part at once.
    pub(crate) fn activate_lodging(&mut self, from: ProtocolVersion) {
        self.lodging = Some(LodgingCursor { last: None });
        while from < ProtocolVersion::V23 && self.lodging_next().is_some() {}
    }

    /// Moves the next part into its leaf. Returns whether another part is left to move, or `None` when no move is under
    /// way.
    pub(crate) fn lodging_next(&mut self) -> Option<bool> {
        let cursor = self.lodging.as_ref()?;
        let Some(part) = self.next_lodged(cursor.last.as_ref()) else {
            self.lodging = None;
            return Some(false);
        };
        let more = self.next_lodged(Some(&part)).is_some();
        self.lodging = more.then_some(LodgingCursor { last: Some(part) });
        Some(more)
    }

    /// Returns the part after `after` in the order that the activation moves them, or `None` after the last.
    fn next_lodged(&self, after: Option<&Lodging>) -> Option<Lodging> {
        let fixed = match after {
            None => Some(0),
            Some(after) => FIXED.iter().position(|part| part == after).map(|at| at + 1),
        };
        if let Some(part) = fixed.and_then(|at| FIXED.get(at)) {
            return Some(part.clone());
        }
        // After the parts that the state always holds, the next part is in the map of `after`'s kind. Failing that, it
        // is the first part of a later kind.
        let market = |part: &Lodging| match part {
            Lodging::Surfaces(market) | Lodging::Windows(market) | Lodging::Level(market) => Some(*market),
            _ => None,
        };
        let (surfaces, windows, levels) = match after {
            Some(after @ Lodging::Surfaces(_)) => (market(after), None, None),
            Some(after @ Lodging::Windows(_)) => (None, market(after), None),
            Some(after @ Lodging::Level(_)) => (None, None, market(after)),
            _ => (None, None, None),
        };
        let kind = |part: Option<&Lodging>| match part {
            Some(Lodging::Surfaces(_)) => 1,
            Some(Lodging::Windows(_)) => 2,
            Some(Lodging::Level(_)) => 3,
            Some(Lodging::History(_)) => 4,
            _ => 0,
        };
        let from = kind(after);
        let next_surfaces = (from <= 1).then(|| next_key(self.options.lodged(), surfaces.as_ref())).flatten();
        let next_windows = (from <= 2).then(|| next_key(&self.binaries.windows, windows.as_ref())).flatten();
        let next_levels = (from <= 3).then(|| next_key(&self.binaries.levels, levels.as_ref())).flatten();
        let history = match after {
            Some(Lodging::History(name)) => Some(name),
            _ => None,
        };
        next_surfaces
            .map(Lodging::Surfaces)
            .or_else(|| next_windows.map(Lodging::Windows))
            .or_else(|| next_levels.map(Lodging::Level))
            .or_else(|| next_key(&self.benchmark_history, history).map(Lodging::History))
    }
}
