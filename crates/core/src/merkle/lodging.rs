//! This module moves parts of the state into leaves of their own (`merkle::lodged`) when a log activates a protocol
//! version.
//!
//! When a log activates protocol version `V123`, the module moves the largest parts of the remaining state. When a log
//! activates `ProtocolVersion::NOTICE_LEAVES`, it moves the markets' pending listing notices.
//!
//! Each unit of the activation moves one part, or visits one market as described below. The parts move in the order
//! that the `Lodging` variants are declared, then by each part's key. The seven parts that the state always holds move
//! first. Each underlying's surfaces, windows and level, and each benchmark's dated rates, follow in the order of their
//! keys. Until the last part has moved, the remaining-state leaf holds the parts still to move.
//!
//! The listing notices move last. Here, a market with bounds is a market with a pending listing notice, launch bands
//! or a proposed listing. The activation visits each market with bounds, one market in each unit, in the order of the
//! markets' ids. It moves the market's notice when the market has one. Until a notice has moved, its market's bounds
//! leaf holds it (`merkle::relaid`).
//!
//! A micro-step's witness may leave out a market's bounds. It then leaves out the market's notice too, so a step cannot
//! see whether that market has a notice. The activation therefore reads the bounds of each market it visits, and the
//! witness gives them.
//!
//! An activation of `ProtocolVersion::NOTICE_LEAVES` from `V123` or a later version finds every earlier part already
//! moved. It starts after the last of them, so only the notices move.
//!
//! The engine stores the last part moved, and the remaining-state leaf commits it. For the notices, the last part moved
//! identifies the last market visited, whether or not that market had a notice. A unit finds the next part with a
//! lookup in that part's map, so a unit reads only the part it moves and the one after it. A unit finds the next market
//! to visit among every market with bounds, including each market whose bounds a witness leaves out. Finding that
//! market reads no market's bounds.

use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::merkle::{Lodging, Relaid};
use crate::protocol::ProtocolVersion;

/// The progress of an activation while it moves parts into leaves of their own. The activation is that of `V123` or
/// that of `ProtocolVersion::NOTICE_LEAVES`. It is `None` once every part has moved.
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
    /// Returns whether `part` has a leaf of its own.
    ///
    /// No part has a leaf of its own in protocol versions up to `V122`. A part other than a listing notice has one in
    /// `V123` and later. A listing notice has one in `ProtocolVersion::NOTICE_LEAVES` and later. While an activation
    /// moves the parts, only the parts up to the last one moved have a leaf of their own.
    pub(crate) fn is_lodged(&self, part: &Lodging) -> bool {
        let from = match part {
            Lodging::ListingNotice(_) => ProtocolVersion::NOTICE_LEAVES,
            _ => ProtocolVersion::V123,
        };
        if self.protocol_version < from {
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

    /// Starts moving the markets' pending listing notices into leaves of their own, at the activation of
    /// `ProtocolVersion::NOTICE_LEAVES` from `from`.
    ///
    /// When `from` is `V123` or later, the move starts after the greatest part, other than a notice, that already has a
    /// leaf of its own. Only the notices therefore move. An activation from an earlier version also crosses `V123`.
    /// `V123`'s move then reaches the notices last, and this function starts nothing.
    pub(crate) fn activate_notice_lodging(&mut self, from: ProtocolVersion) {
        if from < ProtocolVersion::V123 {
            return;
        }
        let moved = self.lodged_parts().into_iter().map(|(part, _)| part);
        let last = moved.filter(|part| !matches!(part, Lodging::ListingNotice(_))).max();
        self.lodging = Some(LodgingCursor { last });
        if self.next_lodged(self.lodging.as_ref().and_then(|cursor| cursor.last.as_ref())).is_none() {
            self.lodging = None;
        }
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
        // The unit reads the visited market's bounds, so a micro-step's witness gives them. When the bounds hold a
        // notice, the notice moves into a leaf of its own. The root then writes the bounds leaf and the notice's leaf.
        if let Lodging::ListingNotice(market) = part
            && self.operator_bounds.markups.contains_key(&market)
        {
            self.record_relaid(Relaid::MarketBounds(market));
        }
        self.lodging = more.then_some(LodgingCursor { last: Some(part) });
        Some(more)
    }

    /// Returns the part after `after` in the order that the activation moves them, or `None` after the last.
    ///
    /// After the other parts, it returns `Lodging::ListingNotice` for each market with bounds, in the order of the
    /// markets' ids. It returns that part whether or not the market has a notice. It returns no such part while the
    /// engine's protocol version is below `ProtocolVersion::NOTICE_LEAVES`.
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
            Some(Lodging::ListingNotice(_)) => 5,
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
        let next_history = (from <= 4).then(|| next_key(&self.benchmark_history, history)).flatten();
        let notice = match after {
            Some(Lodging::ListingNotice(market)) => Some(*market),
            _ => None,
        };
        // After every other part, the activation visits the next market with bounds.
        let next_notice = || {
            let notices = self.protocol_version >= ProtocolVersion::NOTICE_LEAVES;
            notices.then(|| self.next_bounded_market(notice)).flatten()
        };
        next_surfaces
            .map(Lodging::Surfaces)
            .or_else(|| next_windows.map(Lodging::Windows))
            .or_else(|| next_levels.map(Lodging::Level))
            .or_else(|| next_history.map(Lodging::History))
            .or_else(|| next_notice().map(Lodging::ListingNotice))
    }
}
