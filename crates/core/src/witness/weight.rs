//! The weight a MONKEY period close's allocation unit takes. The continuation commits the weights the close weighed by
//! their accumulator (`EmissionClose::weights`), which stays one hash a level however many accounts the period weighed,
//! and the witness gives the one weight the unit reads, with the hashes beside its path to the accumulator's root.
//!
//! The step rejects a weight that the close's accumulator does not hold at the given place (`WitnessError::Weight`).
//! It also rejects a weight given while no MONKEY period close is under way. An allocation unit that has a weight left
//! to allocate, but whose witness gives no weight, is rejected too (`StepError::Unweighed`). A close that weighed no
//! account has no weight to allocate, and its allocation unit needs none.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::emissions::{Weighed, weight_leaf};
use crate::engine::Engine;
use crate::machine::{Continuation, next_weight_at};
use crate::merkle::accumulator::Accumulator;
use crate::types::AccountId;
use crate::witness::WitnessError;

/// A weight the close weighed, at its place in the close's accumulator, with the hashes beside its path from the leaf
/// up (`Accumulator::verify`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GivenWeight {
    pub(crate) at: u64,
    pub(crate) account: AccountId,
    pub(crate) weight: Fixed,
    pub(crate) siblings: Vec<B256>,
}

impl GivenWeight {
    /// The weight the unit `continuation` runs next takes, from a whole engine that holds every weight the close
    /// weighed: none but for an allocation unit with a weight left to take, or for an engine standing at a restore
    /// point, whose return takes none.
    pub(crate) fn next(engine: &Engine, continuation: &Continuation) -> Option<Self> {
        let at = next_weight_at(continuation)?;
        let close = continuation.program.locals.emission.as_ref()?;
        let held = &engine.emission_weights;
        let (weights, end) = held.all();
        let whole = held.accumulator == close.weights && end == close.weights.len() && weights.len() as u64 == end;
        if at >= close.weights.len() || !whole {
            return None;
        }
        let leaves: Vec<B256> = weights.iter().map(|(account, weight)| weight_leaf(*account, *weight)).collect();
        let &(account, weight) = held.get(at)?;
        let siblings = Accumulator::siblings(&leaves, usize::try_from(at).ok()?);
        Some(GivenWeight { at, account, weight, siblings })
    }

    /// The weights a step's engine holds: none, or the given one, with the accumulator it extends, once it is the
    /// close's at its place.
    /// Error cases:
    /// - a weight given where the continuation closes no period, or that its close's accumulator does not hold there
    pub(crate) fn proven(given: Option<&Self>, continuation: &Continuation) -> Result<Weighed, WitnessError> {
        let Some(given) = given else { return Ok(Weighed::default()) };
        let close = continuation.program.locals.emission.as_ref().ok_or(WitnessError::Weight)?;
        if !close.weights.verify(given.at, weight_leaf(given.account, given.weight), &given.siblings) {
            return Err(WitnessError::Weight);
        }
        Ok(Weighed::one(close.weights.clone(), given.at, (given.account, given.weight)))
    }
}
