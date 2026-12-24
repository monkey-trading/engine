//! What makes a market a binary: the bet's underlying, strike and expiry, and the terms it was listed under.

use serde::{Deserialize, Serialize};

use super::{BinaryExpiry, ExpiryKind};
use crate::Fixed;
use crate::types::{MarketId, Millis};

/// The first id the engine lists binaries at, counting up: an operator's listing may not take an id from here, so
/// no listing of the engine's own meets one.
pub const BINARY_ID_BASE: MarketId = 0x4000_0000;

/// A binary's identity and its terms, frozen at listing with the model it is quoted under: later changes of the
/// parameters list later series.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BinarySpec {
    /// The market whose index the bet settles on.
    pub underlying: MarketId,
    pub kind: ExpiryKind,
    /// The index at or above which the yes side pays.
    pub strike: Fixed,
    pub expiry_ms: Millis,
    pub terms: Box<BinaryExpiry>,
    /// The id of the model it is quoted under, frozen at listing (`BinaryBook::models`).
    pub model: u32,
}

impl BinarySpec {
    /// Checks the series by itself.
    /// Error cases:
    /// - a strike that is not positive or is above [`Fixed::MAX_INPUT`]
    /// - terms of another kind than the series, or terms `BinaryExpiry::validate` refuses
    pub fn validate(&self) -> Result<(), String> {
        if !self.strike.is_positive() || !self.strike.is_valid_input() {
            return Err("binary strike must be positive and within the valid input range".into());
        }
        if self.terms.kind != self.kind {
            return Err("a binary's terms are those of its own expiry kind".into());
        }
        self.terms.validate()
    }

    /// The time from which nothing trades.
    pub fn cutoff_ms(&self) -> Millis {
        self.expiry_ms - self.terms.cutoff_ms
    }

    /// The start of the window the settlement averages the index over.
    pub fn window_start_ms(&self) -> Millis {
        self.expiry_ms - self.terms.settlement_window_ms
    }
}
