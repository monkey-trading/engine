//! A micro-step's multi-leg order writes its legs to the continuation's copy-on-write overlay, not to the state:
//! between units the state stands as it did before the first leg, and the overlay holds what the legs have changed
//! since, the parts `undo` keeps and each markout they matched or queued. Each unit of the legs puts the overlay over
//! the state, runs, takes what it changed into the overlay and puts the state back as it stood, through the methods
//! `undo` puts it back with; a markout the legs matched goes over the state only in the unit that takes it, so a
//! unit reads no more the more the legs have matched. A refusal discards the overlay; an acceptance applies it to the
//! state a part a unit. The state either leaves is the one `undo`'s capture and restore leave in the live path.

mod admit;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::account::Account;
use crate::engine::{Engine, Markout};
use crate::execution::undo::Parts;
use crate::types::{AccountId, MarketId};

/// What a micro-stepped multi-leg order's legs have changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Overlay {
    /// The parts `undo` keeps, as the legs have left them; `None` before the first leg's unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parts: Option<Parts>,
    /// Each markout already queued that a leg matched, by its queue index, as the legs have left it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) matched: BTreeMap<u64, Markout>,
    /// The markouts the legs queued, in order, behind every earlier one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) queued: Vec<Markout>,
}

/// The state an overlay's unit put back once it ran: the parts and matched markouts as they stood, and the queue's
/// length.
pub(crate) struct Beneath {
    parts: Parts,
    matched: Vec<(u64, Markout)>,
    len: usize,
}

impl Beneath {
    /// The account as the state holds it beneath the overlay: as it stood before the first leg.
    pub(crate) fn account(&self) -> &Account {
        self.parts.account()
    }
}

impl Overlay {
    /// Whether nothing is left of it to apply: no part, matched markout or queued markout.
    pub(crate) fn is_applied(&self) -> bool {
        self.parts.is_none() && self.matched.is_empty() && self.queued.is_empty()
    }
}

impl Engine {
    /// Puts `overlay` over the state for a unit of `account`'s legs in `markets`, keeping what it covers as it stands:
    /// the parts `undo` keeps and the markouts the legs queued. A markout already queued that the legs matched goes
    /// over the state only for the unit that takes it next (`overlay_row`); the index of the markouts a fill may
    /// match reads the overlay's rows in place of the queue's.
    pub(crate) fn overlay_in(&mut self, account: AccountId, overlay: &Overlay, markets: &[MarketId]) -> Beneath {
        let parts = self.capture_parts(account, markets.iter().copied());
        let len = self.markouts.len();
        if let Some(over) = &overlay.parts {
            self.restore_parts(over);
        }
        overlay.queued.iter().for_each(|markout| self.queue_markout(markout.clone()));
        self.untracked(|engine| engine.rebuild_markout_legs_over(&overlay.matched));
        // The legs moved the volume books the level inputs read; read them again from the books the overlay holds.
        self.refresh_level_inputs(account);
        Beneath { parts, matched: Vec::new(), len }
    }

    /// Puts the overlay's row for the markout at queue index `at`, which a leg's matching takes next, over the state,
    /// keeping the state's beneath; a markout the legs queued is in the queue already.
    pub(crate) fn overlay_row(&mut self, beneath: &mut Beneath, overlay: &Overlay, at: u64) {
        if at >= self.markout_base + beneath.len as u64 {
            return;
        }
        let position = self.markout_position(at);
        beneath.matched.push((at, self.markouts[position].clone()));
        if let Some(row) = overlay.matched.get(&at) {
            self.markouts[position] = row.clone();
            self.record_markout_change(position);
        }
    }

    /// Takes what a unit of the legs changed into `overlay` and puts the state back as `beneath` holds it.
    pub(crate) fn overlay_out(&mut self, overlay: &mut Overlay, markets: &[MarketId], beneath: Beneath) {
        let Beneath { parts, matched, len } = beneath;
        overlay.parts = Some(self.capture_parts(parts.account, markets.iter().copied()));
        for (at, _) in &matched {
            overlay.matched.insert(*at, self.markouts[self.markout_position(*at)].clone());
        }
        // The markouts the legs queued, the overlay's and the unit's, each read by its place.
        overlay.queued = (len..self.markouts.len()).map(|position| self.markouts[position].clone()).collect();
        self.restore_parts(&parts);
        while self.markouts.len() > len {
            self.pop_back_markout();
        }
        for (at, markout) in matched {
            let position = self.markout_position(at);
            self.markouts[position] = markout;
            self.record_markout_change(position);
        }
        self.untracked(Self::rebuild_markout_legs);
        self.refresh_level_inputs(parts.account);
    }

    /// Applies one part of an accepted order's `overlay` to the state, taking it out of the overlay: the matched
    /// markouts first, one a call, then the queued ones, then the parts `undo` keeps. Whether a part was left.
    pub(crate) fn apply_overlay_part(&mut self, overlay: &mut Overlay) -> bool {
        if let Some((at, markout)) = overlay.matched.pop_first() {
            let position = self.markout_position(at);
            self.markouts[position] = markout;
            self.record_markout_change(position);
            return true;
        }
        if !overlay.queued.is_empty() {
            let markout = overlay.queued.remove(0);
            self.queue_markout(markout);
            return true;
        }
        let Some(parts) = overlay.parts.take() else { return false };
        self.restore_parts(&parts);
        self.untracked(Self::rebuild_markout_legs);
        self.refresh_level_inputs(parts.account);
        true
    }

    /// The position in the queue of the markout at queue index `at`.
    fn markout_position(&self, at: u64) -> usize {
        usize::try_from(at - self.markout_base).expect("a markout a leg matched is queued")
    }
}
