//! The coupon's accrual, as walks a micro-step takes one holder a unit (`machine`): every holding accrued to a time
//! (`HolderAccrual`), a waiting change of terms put in force once the holdings have accrued to its time under the terms
//! it replaces (`TermsChange`), the staking epochs' ends the notes have yet to accrue to (`NoteEpochs`), and what comes
//! before every command acts (`NotesSettle`). The live path runs each walk to its end in one call.

use std::ops::Bound;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::Progress;
use crate::notes::{MAX_NOTE_EPOCHS_PER_COMMAND, NoteTermsSet, NotesAccrued};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// Every holding accrued to `until`, in account order: the last holder accrued and what the claims have gained.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HolderAccrual {
    pub(crate) until: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<AccountId>,
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub(crate) gained: Fixed,
}

/// The waiting change of terms whose time has come by `by`, if any: once it is found due, every holding accrues to its
/// time under the terms it replaces, then it is in force.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TermsChange {
    pub(crate) by: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) accrual: Option<HolderAccrual>,
}

/// The ends of the staking epochs by `by` that the notes have yet to accrue to, at most `limit` of them: how many the
/// walk has taken, and the epoch under way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoteEpochs {
    pub(crate) by: Millis,
    pub(crate) limit: u64,
    #[serde(default)]
    pub(crate) walked: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) epoch: Option<EpochAccrual>,
}

/// The epoch whose end the notes accrue to, the first they have not: its waiting change of terms, then every holding,
/// and what both have added to the claims.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EpochAccrual {
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub(crate) accrued: Fixed,
    pub(crate) stage: EpochStage,
}

/// Where an epoch's accrual is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum EpochStage {
    Terms(TermsChange),
    Holders(HolderAccrual),
}

/// What comes before every command acts: the epochs' ends passed, then, unless some remain, the change of terms due.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum NotesSettle {
    Epochs(NoteEpochs),
    Terms(TermsChange),
}

impl HolderAccrual {
    /// The walk accruing every holding to `until`, before its first holder.
    pub(crate) fn to(until: Millis) -> Self {
        Self { until, after: None, gained: Fixed::ZERO }
    }
}

impl TermsChange {
    /// The change of terms due by `by`, not yet looked for.
    pub(crate) fn by(by: Millis) -> Self {
        Self { by, accrual: None }
    }
}

impl NoteEpochs {
    /// Every epoch's end by `by`, none yet taken.
    pub(crate) fn by(by: Millis) -> Self {
        Self { by, limit: u64::MAX, walked: 0, epoch: None }
    }
}

impl NotesSettle {
    /// What `engine` settles before a command acts at its time: from `V100` at most `MAX_NOTE_EPOCHS_PER_COMMAND`
    /// epochs' ends.
    pub(crate) fn before(engine: &Engine) -> Self {
        Self::Epochs(NoteEpochs { limit: engine.note_epochs_per_command(), ..NoteEpochs::by(engine.now) })
    }
}

impl Engine {
    /// Accrues the holdings `walk` has yet to reach to its time, in account order: the next alone when `stepping`,
    /// else every one. Done once none is left, with what the claims gained.
    pub(crate) fn accrue_holdings(&mut self, walk: &mut HolderAccrual, stepping: bool) -> Progress<Fixed> {
        let holders: Vec<AccountId> = match &self.notes {
            None => Vec::new(),
            Some(notes) if stepping => {
                notes.holdings.next_after(walk.after.as_ref()).map(|(account, _)| *account).into_iter().collect()
            }
            Some(notes) => {
                let from = walk.after.map_or(Bound::Unbounded, Bound::Excluded);
                notes.holdings.range((from, Bound::Unbounded)).map(|(account, _)| *account).collect()
            }
        };
        if holders.is_empty() {
            return Progress::Done(walk.gained);
        }
        for account in holders {
            walk.gained += self.accrue_holding(account, walk.until);
            walk.after = Some(account);
        }
        if stepping { Progress::More } else { Progress::Done(walk.gained) }
    }

    /// From `V95`, puts the waiting change of terms in force once its time has come by `change.by`, after accruing
    /// every holding to that time under the terms it replaces. Done with what that accrual added to the claims, nothing
    /// when no change is due.
    pub(crate) fn change_waiting_terms(
        &mut self,
        change: &mut TermsChange,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<Fixed> {
        if change.accrual.is_none() {
            let Some(applies_at) = self.waiting_terms_at().filter(|at| *at <= change.by) else {
                return Progress::Done(Fixed::ZERO);
            };
            change.accrual = Some(HolderAccrual::to(applies_at));
        }
        let accrual = change.accrual.as_mut().expect("set above");
        let Progress::Done(accrued) = self.accrue_holdings(accrual, stepping) else { return Progress::More };
        let notes = self.notes.as_mut().expect("a change of terms waits in the notes");
        let waiting = notes.waiting.take().expect("the change the holdings accrued to waits");
        notes.terms = waiting.terms.clone();
        events.push(Event::NoteTermsSet(NoteTermsSet { terms: waiting.terms, applies_at: None }));
        Progress::Done(accrued)
    }

    /// From `V95`, accrues every holding to the end of each staking epoch by `epochs.by` that the notes have not accrued
    /// to, in turn, at most `epochs.limit` of them, putting a waiting change of terms in force at its time on the way,
    /// and emits `NotesAccrued` for each that gained anything. So the coupon compounds at every epoch's end however
    /// late the staking mirror lets the epoch close, a close measures its excess after it, and each accrual reads its
    /// tier before a later command can settle the holder's volume past it. A micro-step takes one holding a unit, and
    /// ends its unit at each epoch's end. Done with whether epochs that ended by `by` remain unaccrued.
    pub(crate) fn accrue_epochs(
        &mut self,
        epochs: &mut NoteEpochs,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<bool> {
        loop {
            let Some((epoch, until)) = self.next_note_epoch() else { return Progress::Done(false) };
            if epochs.epoch.is_none() {
                if until > epochs.by {
                    return Progress::Done(false);
                }
                if epochs.walked == epochs.limit {
                    return Progress::Done(true);
                }
                epochs.walked += 1;
                epochs.epoch =
                    Some(EpochAccrual { accrued: Fixed::ZERO, stage: EpochStage::Terms(TermsChange::by(until)) });
            }
            let current = epochs.epoch.as_mut().expect("set above");
            let gained = match &mut current.stage {
                EpochStage::Terms(change) => {
                    let Progress::Done(accrued) = self.change_waiting_terms(change, events, stepping) else {
                        return Progress::More;
                    };
                    current.accrued += accrued;
                    current.stage = EpochStage::Holders(HolderAccrual::to(until));
                    continue;
                }
                EpochStage::Holders(walk) => {
                    let Progress::Done(gained) = self.accrue_holdings(walk, stepping) else { return Progress::More };
                    gained
                }
            };
            let accrued = current.accrued + gained;
            epochs.epoch = None;
            let notes = self.notes.as_mut().expect("read above");
            notes.accrued_epochs = epoch + 1;
            if accrued.is_positive() {
                events.push(Event::NotesAccrued(NotesAccrued { epoch, until, accrued, claims: notes.claims }));
            }
            // An epoch's end is a member of the walk too, so a unit takes at most one, holdings or none.
            if stepping {
                return Progress::More;
            }
        }
    }

    /// From `V95`, before every command acts: accrues every holding to each staking epoch's end the sequenced time has
    /// passed (`accrue_epochs`), then puts in force a change of terms whose time has come (`change_waiting_terms`).
    /// From `V100` it accrues at most `MAX_NOTE_EPOCHS_PER_COMMAND` epochs, and is done with whether more remain: the
    /// terms then wait, as each remaining epoch accrues under those in force at its end, and `Engine::apply` closes
    /// nothing and defers the command (`Event::CatchUpDeferred`), though a turn taken, an activation or a refused
    /// benchmark batch still applies, as they do ahead of a rollover catch-up.
    pub(crate) fn settle_notes(
        &mut self,
        settle: &mut NotesSettle,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<bool> {
        loop {
            let behind = match settle {
                NotesSettle::Epochs(epochs) => {
                    let Progress::Done(behind) = self.accrue_epochs(epochs, events, stepping) else {
                        return Progress::More;
                    };
                    behind
                }
                NotesSettle::Terms(change) => {
                    let Progress::Done(_) = self.change_waiting_terms(change, events, stepping) else {
                        return Progress::More;
                    };
                    return Progress::Done(false);
                }
            };
            if behind {
                return Progress::Done(true);
            }
            *settle = NotesSettle::Terms(TermsChange::by(self.now));
        }
    }

    /// The most epochs' ends one command accrues to before it acts: from `V100` `MAX_NOTE_EPOCHS_PER_COMMAND`.
    fn note_epochs_per_command(&self) -> u64 {
        if self.protocol_version >= ProtocolVersion::V100 { MAX_NOTE_EPOCHS_PER_COMMAND } else { u64::MAX }
    }

    /// The epoch whose end the notes accrue to next, and that end: from `V95`, with staking and the notes initialised.
    fn next_note_epoch(&self) -> Option<(u64, Millis)> {
        if self.protocol_version < ProtocolVersion::V95 {
            return None;
        }
        let config = self.staking.as_ref()?.config;
        let epoch = self.notes.as_ref()?.accrued_epochs;
        Some((epoch, config.epoch_end(epoch)))
    }

    /// From `V95`, when the waiting change of terms applies, if one waits.
    fn waiting_terms_at(&self) -> Option<Millis> {
        if self.protocol_version < ProtocolVersion::V95 {
            return None;
        }
        self.notes.as_ref()?.waiting.as_ref().map(|waiting| waiting.applies_at)
    }

    /// Whether a holder walk can go on here, accruing to `until`: the notes are held, and it has gained no more than the
    /// claims, which each gain adds to.
    pub(crate) fn admits_accrual(&self, walk: &HolderAccrual, until: Millis) -> bool {
        let claims = self.notes.as_ref().map(|notes| notes.claims);
        walk.until == until && claims.is_some_and(|claims| !walk.gained.is_negative() && walk.gained <= claims)
    }

    /// Whether a change of terms due by `by` can go on here: once found due, the change waits and the walk accrues to
    /// its time.
    pub(crate) fn admits_terms_change(&self, change: &TermsChange, by: Millis) -> bool {
        change.by == by
            && change
                .accrual
                .as_ref()
                .is_none_or(|walk| self.waiting_terms_at().is_some_and(|at| at <= by && self.admits_accrual(walk, at)))
    }

    /// Whether a walk over the epochs' ends by `by`, at most `limit`, can go on here: the epoch under way is the first
    /// the notes have not accrued to, ended by `by`, and what it has added, with what its stage's walk has gained, is no
    /// more than the claims.
    pub(crate) fn admits_note_epochs(&self, epochs: &NoteEpochs, by: Millis, limit: u64) -> bool {
        let current_fits = |current: &EpochAccrual| {
            let Some((_, until)) = self.next_note_epoch() else { return false };
            let claims = self.notes.as_ref().map_or(Fixed::ZERO, |notes| notes.claims);
            let (stage_fits, gained) = match &current.stage {
                EpochStage::Terms(change) => {
                    let gained = change.accrual.as_ref().map_or(Fixed::ZERO, |walk| walk.gained);
                    (self.admits_terms_change(change, until), gained)
                }
                EpochStage::Holders(walk) => (self.admits_accrual(walk, until), walk.gained),
            };
            // Both are gains already added to the claims, so together they are at most the claims.
            let sum = current.accrued.raw().checked_add(gained.raw());
            epochs.walked > 0
                && until <= by
                && !current.accrued.is_negative()
                && sum.is_some_and(|sum| sum <= claims.raw())
                && stage_fits
        };
        epochs.by == by
            && epochs.limit == limit
            && epochs.walked <= limit
            && epochs.epoch.as_ref().is_none_or(current_fits)
    }

    /// Whether what comes before a command acts at `now` can go on here.
    pub(crate) fn admits_notes_settle(&self, settle: &NotesSettle, now: Millis) -> bool {
        match settle {
            NotesSettle::Epochs(epochs) => self.admits_note_epochs(epochs, now, self.note_epochs_per_command()),
            NotesSettle::Terms(change) => self.admits_terms_change(change, now),
        }
    }
}
