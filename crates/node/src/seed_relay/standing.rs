//! The state of an alert as one process knows it.

/// Whether an alert is open, as this process knows it. A process starts not knowing: the outbox resumes the episodes
/// an earlier one left open, so the first time the alert is found clear its resolve is logged, whatever this process
/// raised.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Standing {
    #[default]
    Unknown,
    Open,
    Clear,
}

impl Standing {
    /// Whether a resolve is due now that the alert is found clear: it was open, or not known to be clear.
    pub(super) fn clear(&mut self) -> bool {
        std::mem::replace(self, Self::Clear) != Self::Clear
    }

    /// Whether the alert is to be raised now that it holds: not already raised by this process.
    pub(super) fn open(&mut self) -> bool {
        std::mem::replace(self, Self::Open) != Self::Open
    }
}
