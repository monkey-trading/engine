//! A command's derived output: rows its apply gives beside its events, which the log does not carry, each kind under
//! a logged event with a root over its rows. From `V80` a rollover's row per position charged, under its
//! `Event::FinancingApplied` (`financing`); from `V107` a settled strike's row per holder, under its
//! `Event::BinarySettled` (`binary::payouts`).

use crate::binary::BinaryPayoutRow;
use crate::engine::Engine;
use crate::financing::FinancingRow;

/// One command's derived output, each kind's rows in the order of the events that cover them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DerivedOutput {
    /// Each rollover's rows, for each `Event::FinancingApplied` in turn: the `Event::Financing` the rollover logged
    /// before `V80`, in that order.
    pub financing: Vec<FinancingRow>,
    /// Each settled strike's rows, for each `Event::BinarySettled` in turn, in account order.
    pub binary_payouts: Vec<BinaryPayoutRow>,
}

impl DerivedOutput {
    /// Whether the command derived no row.
    pub fn is_empty(&self) -> bool {
        self.financing.is_empty() && self.binary_payouts.is_empty()
    }
}

impl From<Vec<FinancingRow>> for DerivedOutput {
    /// A command's output of financing rows alone.
    fn from(financing: Vec<FinancingRow>) -> Self {
        Self { financing, binary_payouts: Vec::new() }
    }
}

impl Engine {
    /// The derived output of the last command applied, which the log does not carry. Taking it leaves none; the next
    /// command's apply drops any left.
    pub fn take_derived(&mut self) -> DerivedOutput {
        std::mem::take(&mut self.derived)
    }
}
