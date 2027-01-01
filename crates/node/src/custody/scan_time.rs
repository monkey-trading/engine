//! The block time the deposit scan has read through, which the deposit watcher publishes and the input hold reads
//! (`sequencer::checkpoints::inputs`): every vault deposit emitted by then is a receipt the engine holds, or one the
//! finalised custody frontier has passed. The watcher clears it whenever it cuts the scan back or drops it, and
//! publishes again only once a window it reads and its receipts are applied.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The block time, in seconds, the deposit scan has read through, shared between the watcher and the sequencer.
#[derive(Clone, Debug, Default)]
pub(crate) struct ScanTime(Arc<AtomicU64>);

impl ScanTime {
    /// Publishes `seconds`, the time of the block the scan has read through and the engine holds every receipt of.
    pub(crate) fn publish(&self, seconds: u64) {
        self.0.store(seconds, Ordering::Relaxed);
    }

    /// Unsets the time, as when the scan it was read from is cut back or dropped: the input hold reads none until
    /// the scan publishes again.
    pub(crate) fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    /// A time fixed at `seconds`, shared with no watcher: what a rebuilt link's input hold reads, its vault's deposits
    /// bounded by the live state's receipts instead (`checkpoints::rebuild`).
    pub(crate) fn fixed(seconds: u64) -> Self {
        Self(Arc::new(AtomicU64::new(seconds)))
    }

    /// The time last published; `None` before any, or since it was cleared.
    pub(crate) fn read(&self) -> Option<u64> {
        Some(self.0.load(Ordering::Relaxed)).filter(|seconds| *seconds != 0)
    }
}
