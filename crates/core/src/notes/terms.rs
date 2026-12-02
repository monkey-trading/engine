//! The notes' terms: set at genesis, and after it only by a passed normal vote.
//!
//! - **Genesis.** `AdminCommand::InitNotes`, which only the node sequences, from `[genesis.notes]`, starts the notes
//!   before anything is credited. A log that never ran it starts them when a vote first sets terms.
//! - **Votes.** Only `Engine::apply_proposal` applies `AdminCommand::SetNoteTerms`: the operator's signed command
//!   and the node's unsigned one carrying it are refused in every state, and the fast path refuses it as every
//!   command it does not take. Terms outside the version's bounds are refused when the vote is mirrored and again
//!   when it applies.
//! - **Cuts.** While any note is outstanding, terms worse for holders than those in force (a lower coupon or tier
//!   boost, a higher k, a longer redemption notice or a shorter cut notice) wait out the cut notice in force, which
//!   is always longer than the redemption notice, and until the last queued redemption is due, so a holder who asks
//!   to redeem once the vote applies is due before they do. Other terms apply at once. A vote that applies replaces
//!   any change still waiting.

use crate::Fixed;
use crate::engine::Engine;
use crate::event::Event;
use crate::notes::{
    BOOST_BPS, COUPON_BPS, COVERAGE_BPS, MAX_BOOSTS, MAX_CUT_NOTICE_MS, NOTES_MARKET, NoteTerms, NoteTermsSet,
    REDEMPTION_NOTICE_MS, SeniorNotes, WaitingTerms,
};
use crate::protocol::ProtocolVersion;
use crate::tracked::TrackedMap;
use crate::types::{MAX_STAMP_MS, Millis};

/// Checks terms are within the version's bounds.
/// Error cases:
/// - a coupon outside `COUPON_BPS`, or a coverage outside `COVERAGE_BPS`
/// - more than `MAX_BOOSTS` boosts, one outside `BOOST_BPS`, or one below the tier's before it
/// - a redemption notice outside `REDEMPTION_NOTICE_MS`, or a cut notice not longer than it or past
///   `MAX_CUT_NOTICE_MS`
pub fn check_note_terms(terms: &NoteTerms) -> Result<(), String> {
    let NoteTerms { coupon_bps, tier_boosts_bps, coverage_bps, redemption_notice_ms, cut_notice_ms } = terms;
    if !COUPON_BPS.contains(coupon_bps) {
        return Err(format!("the notes' coupon {coupon_bps} bps is outside {COUPON_BPS:?}"));
    }
    if tier_boosts_bps.len() > MAX_BOOSTS
        || tier_boosts_bps.iter().any(|bps| !BOOST_BPS.contains(bps))
        || tier_boosts_bps.windows(2).any(|pair| pair[0] > pair[1])
    {
        return Err(format!(
            "the notes' tier boosts are at most {MAX_BOOSTS}, each in {BOOST_BPS:?} and never falling with the tier"
        ));
    }
    if !COVERAGE_BPS.contains(coverage_bps) {
        return Err(format!("the notes' coverage {coverage_bps} bps is outside {COVERAGE_BPS:?}"));
    }
    if !REDEMPTION_NOTICE_MS.contains(redemption_notice_ms) {
        return Err(format!(
            "the notes' redemption notice {redemption_notice_ms} ms is outside {REDEMPTION_NOTICE_MS:?}"
        ));
    }
    if cut_notice_ms <= redemption_notice_ms || *cut_notice_ms > MAX_CUT_NOTICE_MS {
        return Err(format!(
            "the notes' cut notice {cut_notice_ms} ms must be longer than the redemption notice and at most \
             {MAX_CUT_NOTICE_MS} ms"
        ));
    }
    Ok(())
}

/// Whether `new` is worse than `old` for a holder in any term.
pub(crate) fn worse_for_holders(old: &NoteTerms, new: &NoteTerms) -> bool {
    let tiers = old.tier_boosts_bps.len().max(new.tier_boosts_bps.len()).max(1);
    new.coupon_bps < old.coupon_bps
        || (0..tiers).any(|tier| new.boost_bps(tier) < old.boost_bps(tier))
        || new.coverage_bps > old.coverage_bps
        || new.redemption_notice_ms > old.redemption_notice_ms
        || new.cut_notice_ms < old.cut_notice_ms
}

impl Engine {
    /// Starts the notes under `terms` inside genesis, before anything is credited.
    /// Error cases:
    /// - before `V95`, or once the notes are initialised
    /// - once any account or reference is credited
    /// - terms `check_note_terms` refuses
    /// - a market listed at the notes' market id
    pub(crate) fn init_notes(&mut self, terms: &NoteTerms, events: &mut Vec<Event>) -> Result<(), String> {
        self.check_notes_version()?;
        self.check_notes_market()?;
        if self.notes.is_some() {
            return Err("the senior notes are already initialised".into());
        }
        if !self.credited_refs.is_empty() || !self.accounts.is_empty() {
            return Err("the senior notes start in genesis, before anything is credited".into());
        }
        check_note_terms(terms)?;
        self.start_notes(terms, events);
        Ok(())
    }

    /// Sets the terms a passed vote names: at once, or, while notes are outstanding and they are worse for holders,
    /// once the cut notice in force has run and the last queued redemption is due, so a holder who asks to redeem as
    /// the vote applies is due first. Starts the notes on a log that never initialised them.
    /// Error cases:
    /// - before `V95`
    /// - terms `check_note_terms` refuses
    /// - starting the notes with a market listed at their market id
    pub(crate) fn set_note_terms(&mut self, terms: &NoteTerms, events: &mut Vec<Event>) -> Result<(), String> {
        self.check_notes_version()?;
        check_note_terms(terms)?;
        if self.notes.is_none() {
            self.check_notes_market()?;
        }
        let now = self.now;
        let Some(notes) = &mut self.notes else {
            self.start_notes(terms, events);
            return Ok(());
        };
        if notes.claims.is_positive() && worse_for_holders(&notes.terms, terms) {
            // No earlier than the last queued redemption is due, which a request made now waits behind.
            let queued = notes.queue.last_key_value().map_or(0, |(_, last)| last.due);
            let applies_at = now.saturating_add(notes.terms.cut_notice_ms).min(MAX_STAMP_MS).max(queued);
            notes.waiting = Some(WaitingTerms { terms: terms.clone(), applies_at });
            events.push(Event::NoteTermsSet(NoteTermsSet { terms: terms.clone(), applies_at: Some(applies_at) }));
            return Ok(());
        }
        // Holdings accrue under the terms they held until now.
        self.accrue_every_holding(now);
        let notes = self.notes.as_mut().expect("read above");
        notes.waiting = None;
        notes.terms = terms.clone();
        events.push(Event::NoteTermsSet(NoteTermsSet { terms: terms.clone(), applies_at: None }));
        Ok(())
    }

    /// From `V95`, before every command acts (`by` the command's time) and at each epoch's end the notes accrue to
    /// (`by` that end): puts a waiting change of terms in force once its time has come by `by`, after accruing every
    /// holding to that time under the terms it replaces. Returns what that accrual added to the claims.
    pub(crate) fn apply_waiting_terms(&mut self, by: Millis, events: &mut Vec<Event>) -> Fixed {
        if self.protocol_version < ProtocolVersion::V95 {
            return Fixed::ZERO;
        }
        let Some(waiting) = self.notes.as_ref().and_then(|notes| notes.waiting.clone()) else { return Fixed::ZERO };
        if waiting.applies_at > by {
            return Fixed::ZERO;
        }
        let accrued = self.accrue_every_holding(waiting.applies_at);
        let notes = self.notes.as_mut().expect("read above");
        notes.waiting = None;
        notes.terms = waiting.terms.clone();
        events.push(Event::NoteTermsSet(NoteTermsSet { terms: waiting.terms, applies_at: None }));
        accrued
    }

    /// Starts the notes under `terms`, with nothing held, their first accrual at the end of the staking epoch now
    /// falls in.
    fn start_notes(&mut self, terms: &NoteTerms, events: &mut Vec<Event>) {
        let accrued_epochs = self.staking.as_ref().map_or(0, |staking| staking.config.epochs_elapsed(self.now));
        self.notes = Some(SeniorNotes {
            terms: terms.clone(),
            waiting: None,
            claims: Fixed::ZERO,
            donated: Fixed::ZERO,
            next_ticket: 0,
            accrued_epochs,
            holdings: TrackedMap::default(),
            queue: TrackedMap::default(),
        });
        events.push(Event::NoteTermsSet(NoteTermsSet { terms: terms.clone(), applies_at: None }));
    }

    /// Checks no market holds the notes' id.
    /// Error cases:
    /// - a market listed at `NOTES_MARKET`, which a log listed before `V95` could hold
    fn check_notes_market(&self) -> Result<(), String> {
        if self.markets.contains_key(&NOTES_MARKET) {
            return Err(format!("market {NOTES_MARKET} is listed, so the senior notes cannot take its id"));
        }
        Ok(())
    }

    /// Checks the version has the notes.
    /// Error cases:
    /// - before `V95`
    fn check_notes_version(&self) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V95 {
            return Err(format!("senior notes need protocol {:?}", ProtocolVersion::V95));
        }
        Ok(())
    }
}
