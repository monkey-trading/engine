//! This module gives the largest parts of the remaining state leaves of their own in the state tree.
//!
//! Every micro-step's witness gives the remaining-state leaf. With every size cap reached, a few parts of that state
//! make up almost all of its bytes, and most steps never read them. In protocol version `V123` and later, each such
//! part has a leaf of its own. In protocol version `ProtocolVersion::NOTICE_LEAVES` and later, each market's pending
//! listing notice has a leaf of its own too. A witness then gives each part only to a step that reads it (`lodged`).
//!
//! # Keys
//!
//! Each part's key is the hash of kind 71, then a tag, then the part's own key where it has one. The tags are:
//!
//! - tag 0, the parameters' binary option terms;
//! - tag 1, the parameters' offset grid;
//! - tag 2, the pending parameter notice;
//! - tag 3, the offset grid that the parameters launched with;
//! - tag 4, the listing that a waiting close-spread ceiling adoption binds;
//! - tag 5, the restrictions that apply;
//! - tag 6, the markets' baselines that the restrictions hold;
//! - tag 7, an underlying's option volatility surfaces, keyed by its `uint32` market id;
//! - tag 8, an underlying's binary settlement windows, keyed by its `uint32` market id;
//! - tag 9, an underlying's binary volatility level, keyed by its `uint32` market id;
//! - tag 10, a benchmark's dated rates, keyed by its name's UTF-8 bytes;
//! - tag 11, a market's pending listing notice, keyed by its `uint32` market id.
//!
//! # Values
//!
//! Each value hashes its JSON encoding. Some parts sit inside state that may be absent, such as the parameters before
//! they are set, or the listing while no adoption waits. Such a part hashes JSON `null` while its holder is absent.
//! The parts of the first seven tags are in the tree once the activation has moved them. A part of an underlying or a
//! benchmark is in the tree while the state holds its key, and the remaining-state leaf lists each such key.
//!
//! Every state root writes each part that the engine holds, except the listing notices. A micro-step's root writes
//! each such part that its witness gives. No record of changes is stored, so none can miss a change.
//!
//! A root writes a listing notice's leaf together with its market's bounds leaf (`merkle::relaid`). Every change to a
//! notice records the market's bounds leaf as changed. A root therefore writes a notice's leaf whenever the notice may
//! have changed.
//!
//! A part that the witness leaves out keeps its leaf, because reading or changing it ends the step. A step may still
//! replace such a part, or remove it from its map, without reading it. The root then writes the new value, or removes
//! the leaf.
//!
//! The activation of `V123` moves the parts into their leaves, one part in each unit. The activation of
//! `ProtocolVersion::NOTICE_LEAVES` moves the notices, one market in each unit (`merkle::lodging`).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::lodged::Lodged;
use crate::machine::{Read, ReadMode};
use crate::merkle::tree::LeafUpdate;
use crate::merkle::{json_hash, keccak};
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

const LODGED: u8 = 71;

/// A part of the state that has a leaf of its own in protocol version `V123` and later. A listing notice has one in
/// protocol version `ProtocolVersion::NOTICE_LEAVES` and later. The activations move the parts in the order that the
/// variants and their keys sort in (`merkle::lodging`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Lodging {
    ParamsBinaries,
    ParamsGrid,
    ParamsNotice,
    LaunchGrid,
    CeilingListing,
    Restrictions,
    MarketBaselines,
    /// An underlying's option volatility surfaces.
    Surfaces(MarketId),
    /// An underlying's binary settlement windows.
    Windows(MarketId),
    /// An underlying's binary volatility level.
    Level(MarketId),
    /// A benchmark's dated rates, by the benchmark's name.
    History(String),
    /// A market's pending listing notice, by the market's id. It has a leaf of its own in protocol version
    /// `ProtocolVersion::NOTICE_LEAVES` and later.
    ListingNotice(MarketId),
}

/// The value of a part in a leaf of its own, whatever the value's type.
pub(crate) trait LodgedValue {
    /// Returns the hash of the value's JSON, or `None` when a micro-step's witness left the part out.
    fn hash(&self) -> Option<B256>;
    /// Makes each later read of the part set `flag`.
    fn probe(&mut self, flag: Arc<AtomicBool>);
    /// Drops the value. `Engine::leave_out_lodged` calls this for each part without a key that a micro-step's witness
    /// leaves out.
    fn leave_out(&mut self);
}

impl<T: Serialize> LodgedValue for Lodged<T> {
    fn hash(&self) -> Option<B256> {
        self.given().map(json_hash)
    }

    fn probe(&mut self, flag: Arc<AtomicBool>) {
        Lodged::probe(self, flag);
    }

    fn leave_out(&mut self) {
        Lodged::leave_out(self);
    }
}

impl Lodging {
    /// Returns the key of the part's leaf.
    pub fn key(&self) -> B256 {
        let (tag, id): (u8, Vec<u8>) = match self {
            Lodging::ParamsBinaries => (0, Vec::new()),
            Lodging::ParamsGrid => (1, Vec::new()),
            Lodging::ParamsNotice => (2, Vec::new()),
            Lodging::LaunchGrid => (3, Vec::new()),
            Lodging::CeilingListing => (4, Vec::new()),
            Lodging::Restrictions => (5, Vec::new()),
            Lodging::MarketBaselines => (6, Vec::new()),
            Lodging::Surfaces(market) => (7, market.to_be_bytes().to_vec()),
            Lodging::Windows(market) => (8, market.to_be_bytes().to_vec()),
            Lodging::Level(market) => (9, market.to_be_bytes().to_vec()),
            Lodging::History(name) => (10, name.as_bytes().to_vec()),
            Lodging::ListingNotice(market) => (11, market.to_be_bytes().to_vec()),
        };
        keccak(&[&[LODGED, tag], &id])
    }

    /// Returns whether the part belongs to one underlying, one benchmark or one market. Such a part is in the state
    /// only while its key is.
    pub(crate) fn is_keyed(&self) -> bool {
        matches!(
            self,
            Lodging::Surfaces(_)
                | Lodging::Windows(_)
                | Lodging::Level(_)
                | Lodging::History(_)
                | Lodging::ListingNotice(_)
        )
    }

    /// Returns whether a root writes the part's leaf together with the other parts' leaves. A root writes a listing
    /// notice's leaf together with its market's bounds leaf instead (`Engine::relaid_updates`).
    fn written_alone(&self) -> bool {
        !matches!(self, Lodging::ListingNotice(_))
    }
}

/// The parts in leaves of their own, in order, each with its value. The value is `None` when the part's holder is
/// absent.
pub(crate) type Parts<'a> = Vec<(Lodging, Option<&'a dyn LodgedValue>)>;

/// Returns `lodged` as a part's value.
fn value<T: Serialize>(lodged: &Lodged<T>) -> Option<&dyn LodgedValue> {
    Some(lodged)
}

impl Engine {
    /// Returns every part that has a leaf of its own, in order, each with its value. The value is `None` when the
    /// part's holder is absent.
    pub(crate) fn lodged_parts(&self) -> Parts<'_> {
        let mut parts: Parts<'_> = vec![
            (Lodging::ParamsBinaries, self.params.as_ref().map(|params| &params.binaries as &dyn LodgedValue)),
            (Lodging::ParamsGrid, self.params.as_ref().map(|params| &params.portfolio_grid as &dyn LodgedValue)),
            (Lodging::ParamsNotice, value(&self.operator_bounds.notice)),
            (Lodging::LaunchGrid, value(&self.operator_bounds.launch_grid)),
            (Lodging::CeilingListing, self.pending_ceiling.as_ref().map(|p| &p.listing as &dyn LodgedValue)),
            (Lodging::Restrictions, value(&self.governance.restrictions)),
            (Lodging::MarketBaselines, value(&self.governance.market_baselines)),
        ];
        let surfaces = self.options.lodged().iter();
        parts.extend(surfaces.map(|(market, part)| (Lodging::Surfaces(*market), value(part))));
        let windows = self.binaries.windows.iter();
        parts.extend(windows.map(|(market, part)| (Lodging::Windows(*market), value(part))));
        let levels = self.binaries.levels.iter();
        parts.extend(levels.map(|(market, part)| (Lodging::Level(*market), value(part))));
        let history = self.benchmark_history.iter();
        parts.extend(history.map(|(name, part)| (Lodging::History(name.clone()), value(part))));
        // Listing the parts is not a read of any of them. The notices are therefore listed with no read recorded.
        let notices = (*self.operator_bounds.markups).iter();
        parts.extend(notices.map(|(market, part)| (Lodging::ListingNotice(*market), value(part))));
        parts
    }

    /// Returns every part whose holder is present, in order, each with its value for change.
    fn lodged_parts_mut(&mut self) -> Vec<(Lodging, &mut dyn LodgedValue)> {
        let Engine {
            params, operator_bounds, pending_ceiling, governance, options, binaries, benchmark_history, ..
        } = self;
        let mut parts: Vec<(Lodging, &mut dyn LodgedValue)> = Vec::new();
        if let Some(params) = params.as_mut() {
            parts.push((Lodging::ParamsBinaries, &mut params.binaries));
            parts.push((Lodging::ParamsGrid, &mut params.portfolio_grid));
        }
        parts.push((Lodging::ParamsNotice, &mut operator_bounds.notice));
        parts.push((Lodging::LaunchGrid, &mut operator_bounds.launch_grid));
        if let Some(pending) = pending_ceiling.as_mut() {
            parts.push((Lodging::CeilingListing, &mut pending.listing));
        }
        parts.push((Lodging::Restrictions, &mut governance.restrictions));
        parts.push((Lodging::MarketBaselines, &mut governance.market_baselines));
        let surfaces = options.lodged_mut().iter_mut();
        parts.extend(surfaces.map(|(market, part)| (Lodging::Surfaces(*market), part as &mut dyn LodgedValue)));
        let windows = binaries.windows.iter_mut();
        parts.extend(windows.map(|(market, part)| (Lodging::Windows(*market), part as &mut dyn LodgedValue)));
        let levels = binaries.levels.iter_mut();
        parts.extend(levels.map(|(market, part)| (Lodging::Level(*market), part as &mut dyn LodgedValue)));
        let history = benchmark_history.iter_mut();
        parts.extend(history.map(|(name, part)| (Lodging::History(name.clone()), part as &mut dyn LodgedValue)));
        // The notices are taken from the entries given. Taking them records no read of the map. A market whose bounds a
        // witness left out does not end the step here.
        let notices = operator_bounds.markups.given_mut();
        parts.extend(notices.map(|(market, part)| (Lodging::ListingNotice(*market), part as &mut dyn LodgedValue)));
        parts
    }

    /// Returns the leaf writes of the parts in leaves of their own, with the set of parts in the tree after them.
    ///
    /// Each part that the engine holds is written at its value's hash. A part whose holder is absent is written at the
    /// hash of JSON `null`. `held` is the set of parts in the tree before. Each part of it that the state no longer
    /// holds is removed. A part that a micro-step's witness left out is not written, and stays as the tree holds it.
    /// This function neither writes nor removes a listing notice's leaf. A root writes that leaf together with the
    /// market's bounds leaf.
    pub(crate) fn lodged_updates(&self, held: &BTreeSet<Lodging>) -> (Vec<LeafUpdate>, BTreeSet<Lodging>) {
        let mut updates = Vec::new();
        let mut present = BTreeSet::new();
        let parts = self.lodged_parts().into_iter().filter(|(part, _)| part.written_alone() && self.is_lodged(part));
        for (part, value) in parts {
            let hash = match value {
                Some(value) => value.hash(),
                None => Some(json_hash(&serde_json::Value::Null)),
            };
            if let Some(hash) = hash {
                updates.push(LeafUpdate::hashed(part.key(), Some(hash)));
            }
            present.insert(part);
        }
        let gone = held.difference(&present).filter(|part| part.written_alone());
        updates.extend(gone.map(|part| LeafUpdate::hashed(part.key(), None)));
        (updates, present)
    }

    /// Returns each part that has a leaf of its own at this state, with whether its holder is present. The tests use it
    /// to check which parts a witness gives and how far the activation has moved them.
    #[doc(hidden)]
    pub fn lodged_now(&self) -> Vec<(Lodging, bool)> {
        let parts = self.lodged_parts().into_iter().filter(|(part, _)| self.is_lodged(part));
        parts.map(|(part, value)| (part, value.is_some())).collect()
    }

    /// Attaches a fresh flag to every part that the state holds, so that a read of the part sets its flag. A unit's
    /// reads are recorded this way. In protocol versions up to `V122` no part has a leaf of its own, so none is
    /// flagged.
    pub(crate) fn probe_lodged(&mut self) {
        let mut probes = Vec::new();
        if self.protocol_version < ProtocolVersion::V123 {
            self.lodged_probes = probes;
            return;
        }
        for (part, value) in self.lodged_parts_mut() {
            let flag = Arc::new(AtomicBool::new(false));
            value.probe(flag.clone());
            probes.push((part, flag));
        }
        self.lodged_probes = probes;
    }

    /// Returns a read by key of each part whose flag was set since `probe_lodged`. `witness::reads` checks each such
    /// read.
    pub(crate) fn take_lodged_reads(&mut self) -> Vec<Read> {
        let probes = std::mem::take(&mut self.lodged_probes);
        probes
            .into_iter()
            .filter(|(_, flag)| flag.load(Ordering::Relaxed))
            .map(|(part, _)| Read {
                collection: "lodged",
                mode: ReadMode::Key,
                // A part's JSON is a string or a small object, which serde_json encodes.
                key: Some(serde_json::to_string(&part).expect("a part's name encodes")),
                entries: 1,
            })
            .collect()
    }

    /// Runs `f`, then sets each part's read flag back to what it was before. What `f` reads of the parts is then no
    /// read of the unit's. Only a whole engine calls it. On a witness's engine, a read of a part left out still ends
    /// the step.
    pub(crate) fn unnoted<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let noted: Vec<bool> = self.lodged_probes.iter().map(|(_, flag)| flag.load(Ordering::Relaxed)).collect();
        let result = f(self);
        for ((_, flag), was) in self.lodged_probes.iter().zip(noted) {
            flag.store(was, Ordering::Relaxed);
        }
        result
    }

    /// Drops the value of each part in `parts`, the parts that a micro-step's witness leaves out. A part of an
    /// underlying, a benchmark or a market that the witness leaves out gets an empty place in its map, so the map still
    /// holds every key. Returns the parts in the tree, both those given and those left out.
    /// Error cases:
    /// - a part not in a leaf of its own at this state, or one whose holder is absent
    /// - a part of an underlying, a benchmark or a market the witness both gives and leaves out
    /// - a market's listing notice named as left out while the witness also leaves out the market's bounds
    pub(crate) fn leave_out_lodged(&mut self, parts: &BTreeSet<Lodging>) -> Result<BTreeSet<Lodging>, String> {
        if let Some(part) = parts.iter().find(|part| !self.is_lodged(part)) {
            return Err(format!("{part:?}, which is not in a leaf of its own, is left out"));
        }
        for part in parts.iter().filter(|part| part.is_keyed()) {
            let placed = match part {
                Lodging::Surfaces(market) => self.options.lodged_mut().insert(*market, Lodged::left_out()).is_none(),
                Lodging::Windows(market) => self.binaries.windows.insert(*market, Lodged::left_out()).is_none(),
                Lodging::Level(market) => self.binaries.levels.insert(*market, Lodged::left_out()).is_none(),
                Lodging::History(name) => self.benchmark_history.insert(name.clone(), Lodged::left_out()).is_none(),
                // The engine holds no notice of a market whose bounds the witness leaves out. Such a notice cannot
                // also be named as left out on its own.
                Lodging::ListingNotice(market) if self.operator_bounds.left_out().contains(market) => {
                    return Err(format!("{part:?} is left out with its market's bounds"));
                }
                Lodging::ListingNotice(market) => {
                    self.operator_bounds.markups.insert(*market, Lodged::left_out()).is_none()
                }
                _ => unreachable!("filtered to the keyed parts"),
            };
            if !placed {
                return Err(format!("{part:?} is both given and left out"));
            }
        }
        let mut fixed: BTreeSet<&Lodging> = parts.iter().filter(|part| !part.is_keyed()).collect();
        for (part, value) in self.lodged_parts_mut() {
            if fixed.remove(&part) {
                value.leave_out();
            }
        }
        if let Some(part) = fixed.first() {
            return Err(format!("{part:?} is left out with no state to hold it"));
        }
        Ok(self.lodged_parts().into_iter().map(|(part, _)| part).filter(|part| self.is_lodged(part)).collect())
    }
}
