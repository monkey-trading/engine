//! The weights a MONKEY period close weighs: held in the engine while the close runs, and while it runs unit by unit
//! committed to the close's accumulator, a leaf a weight (`EmissionClose::weights`).

use alloy_primitives::B256;

use crate::Fixed;
use crate::engine::Engine;
use crate::machine::Continuation;
use crate::merkle::accumulator::Accumulator;
use crate::merkle::keccak;
use crate::types::AccountId;

/// The weights a period close has weighed, by their place in its accumulator: every one while the close runs in the
/// engine that weighed them, and in a micro-step's engine the one its witness gives. Run unit by unit, they come with
/// the accumulator they extend, which an allocation unit's continuation must hold (`Engine::admits`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Weighed {
    pub(crate) accumulator: Accumulator,
    /// The place of the first weight held.
    first: u64,
    /// The weights held, at their places from `first` on.
    weights: Vec<(AccountId, Fixed)>,
}

impl Weighed {
    /// The weight `one` alone, at `place`, with the accumulator it extends.
    pub(crate) fn one(accumulator: Accumulator, place: u64, one: (AccountId, Fixed)) -> Self {
        Weighed { accumulator, first: place, weights: vec![one] }
    }

    /// Whether they belong to the close whose weights `accumulator` commits: none are held, or they are held with it.
    pub(crate) fn held_with(&self, accumulator: &Accumulator) -> bool {
        self.weights.is_empty() || self.accumulator == *accumulator
    }

    /// The weight at `place`, where it is held.
    pub(crate) fn get(&self, place: u64) -> Option<&(AccountId, Fixed)> {
        self.weights.get(usize::try_from(place.checked_sub(self.first)?).ok()?)
    }

    /// Every weight held, by place, and the place past the last.
    pub(crate) fn all(&self) -> (&[(AccountId, Fixed)], u64) {
        (&self.weights, self.end())
    }

    /// The place past the last weight held.
    pub(crate) fn end(&self) -> u64 {
        self.first + self.weights.len() as u64
    }

    /// Holds `weight` at `place`: after those held where it is the place past the last, else in place of them.
    pub(super) fn push(&mut self, place: u64, weight: (AccountId, Fixed)) {
        if place != self.end() {
            (self.first, self.weights) = (place, Vec::new());
        }
        self.weights.push(weight);
    }
}

impl Engine {
    /// Holds `account`'s `weight` alone, at `place` among the weights the period close `continuation` runs weighed,
    /// with the accumulator that close holds, as a micro-step's witness gives the one its unit allocates: for a test
    /// that writes a continuation by hand.
    #[doc(hidden)]
    pub fn hold_emission_weight(&mut self, continuation: &Continuation, place: u64, account: AccountId, weight: Fixed) {
        let close = continuation.program.locals.emission.as_ref();
        let accumulator = close.map(|close| close.weights.clone()).unwrap_or_default();
        self.emission_weights = Weighed::one(accumulator, place, (account, weight));
    }
}

/// The leaf of `account`'s `weight` in a close's accumulator: keccak-256 of the address and the weight's raw `i128`,
/// big-endian, 36 bytes, which no node's 65 bytes can be.
#[doc(hidden)]
pub fn weight_leaf(account: AccountId, weight: Fixed) -> B256 {
    keccak(&[&account.0, &weight.raw().to_be_bytes()])
}
