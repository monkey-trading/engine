//! The contracts the vault's input proof resolves each source to (`InputProof.sourceOf`), as the deposit watcher last
//! read them at a finalised block, which the input hold reads (`sequencer::checkpoints::inputs`): a contract there
//! that answers `inputCount()` is one whose events a proof can hold a checkpoint's counters to, so the log must count
//! it, from the contract the configuration names. Each read carries the time it was taken, and a list `STALE_AFTER`
//! old holds checkpoints as an unread one does, so sources that stop being read cannot stand for long.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alloy::primitives::Address;
use engine_core::inputs::InputSource;

/// What the input proof resolves a source to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Provable {
    /// No contract that counts its events: none resolved, or one with no code or no count.
    #[default]
    None,
    /// A counting contract, the one the configuration names for the source.
    Configured(Address),
    /// A counting contract the configuration does not name for the source: it names none, or another.
    Unconfigured(Address),
}

/// How old the last read of the sources may grow before the input hold treats them as unread: three of the
/// watcher's reads, well inside an input proof's lag.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(30 * 60);

/// Each source's contract as the input proof resolves it, in the digest's order.
type Sources = [Provable; InputSource::ALL.len()];

/// The input proof's sources as last read, shared between the watcher and the sequencer, with the time of that read;
/// `None` before the first.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProvableSources(Arc<Mutex<Option<(Sources, Instant)>>>);

impl ProvableSources {
    /// Publishes `sources`, as the watcher read them at `read`.
    pub(crate) fn publish(&self, sources: Sources, read: Instant) {
        *self.0.lock().expect("provable sources lock") = Some((sources, read));
    }

    /// The sources last published, each with its source, and how long ago they were read; `None` before any.
    pub(crate) fn read(&self) -> Option<([(InputSource, Provable); InputSource::ALL.len()], Duration)> {
        let (sources, read) = (*self.0.lock().expect("provable sources lock"))?;
        Some((std::array::from_fn(|i| (InputSource::ALL[i], sources[i])), read.elapsed()))
    }
}
