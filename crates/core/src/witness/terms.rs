//! A step writes the exit terms after its unit, in protocol version `V119` and later.
//!
//! The exit terms hold the total principal of the pending deposits and of the held deposits. A witness gives only some
//! of those deposits, so the step cannot add the totals up again. The witness gives the exit terms that the claim's
//! root holds, and the step checks them against their leaf. It then moves each total by what its unit changed.
//!
//! The other figures come from state that every witness gives whole. The deposit cursor, the gaps and the principals of
//! the unnamed and held receipts come from the custody state. The finalised frontier's deposit count comes from the
//! remaining state. This module does not check how a unit reads the deposits, which `witness::reads` checks.

use std::collections::{BTreeMap, BTreeSet};

use crate::Fixed;
use crate::engine::Engine;
use crate::merkle::{ExitTerms, exit_terms_hash, exit_terms_key};
use crate::witness::WitnessError;
use crate::witness::part::Part;

/// The exit terms that the claim's root holds, with the principal of each pending and held deposit that the step's
/// engine held before its unit.
pub(crate) struct TermsBefore {
    terms: ExitTerms,
    pending: BTreeMap<String, Fixed>,
    held: BTreeMap<String, Fixed>,
}

impl TermsBefore {
    /// Returns the exit terms that the witness gives, once the part's leaf proves them. Returns `None` for an engine
    /// with no custody indexes, as in protocol versions up to `V118`. In those versions the exit terms read every
    /// receipt.
    /// Error cases:
    /// - an engine with custody indexes, and a witness that gives no exit terms
    /// - exit terms whose hash is not the leaf that the part holds for them
    pub(crate) fn proven(
        given: Option<&ExitTerms>,
        part: &Part,
        engine: &Engine,
    ) -> Result<Option<Self>, WitnessError> {
        if engine.custody_indexes.is_none() {
            return Ok(None);
        }
        let terms = given
            .ok_or_else(|| WitnessError::Malformed("no exit terms, which a step writes in V119 and later".into()))?;
        let key = exit_terms_key();
        let held = part.get(&key).map_err(|_| WitnessError::Undecided(key))?;
        if held != Some(exit_terms_hash(terms)) {
            return Err(WitnessError::LeafMismatch(key));
        }
        let pending = (*engine.pending_deposits).iter().map(|(reference, d)| (reference.clone(), d.amount)).collect();
        let held = (*engine.held_deposits).iter().map(|(reference, h)| (reference.clone(), h.deposit.amount)).collect();
        Ok(Some(Self { terms: terms.clone(), pending, held }))
    }

    /// Returns the exit terms after a unit that changed the pending deposits at `pending` and the held deposits at
    /// `holds`. The unit wrote each of them by key, which records a read that the witness proves present or absent.
    /// The engine therefore held each one before the unit whenever the root did.
    pub(crate) fn after(&self, engine: &Engine, pending: &BTreeSet<String>, holds: &BTreeSet<String>) -> ExitTerms {
        let shift = |keys: &BTreeSet<String>, before: &BTreeMap<String, Fixed>, now: &dyn Fn(&str) -> Option<Fixed>| {
            keys.iter().fold(Fixed::ZERO, |sum, reference| {
                sum + now(reference).unwrap_or(Fixed::ZERO) - before.get(reference).copied().unwrap_or(Fixed::ZERO)
            })
        };
        let pending_now = |reference: &str| (*engine.pending_deposits).get(reference).map(|deposit| deposit.amount);
        let held_now = |reference: &str| (*engine.held_deposits).get(reference).map(|hold| hold.deposit.amount);
        let custody = engine.custody_indexes.as_ref().expect("terms before a unit in V119 or later");
        let (deposit_cursor, gaps, unheld, held_receipts) = custody.terms.clone().into_parts();
        ExitTerms {
            deposit_cursor,
            deposit_base: engine.custody_checkpoint.map_or(0, |checkpoint| checkpoint.deposit_count),
            pending: self.terms.pending + shift(pending, &self.pending, &pending_now),
            held: self.terms.held + shift(holds, &self.held, &held_now),
            unheld,
            held_receipts,
            gaps,
        }
    }

    /// Returns the exit terms that the claim's root holds.
    pub(crate) fn terms(&self) -> &ExitTerms {
        &self.terms
    }
}
