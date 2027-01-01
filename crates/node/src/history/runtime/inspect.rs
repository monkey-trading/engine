//! This module answers a test's request to inspect the history owner (`Input::Inspect`). The owner answers
//! between its turns.
//!
//! This module does not change the index or the history. Replying removes the waiting inspection requests, and the
//! rest of `runtime` makes every other change.

use crate::history::runtime::Actor;
use crate::log::Offset;

pub(crate) struct TestState {
    pub last_entry: Option<Offset>,
    pub catalog_pins: usize,
    pub history_pins: usize,
    pub pending_receipts: u64,
    /// The oldest version that anything pins in the namespace of the current head's root, and at most that root's own
    /// version. Collection may retire the versions below it. The value is 0 when the floor cannot be read, which
    /// includes a head whose root has no version yet.
    pub pinned_floor: u64,
}

impl Actor {
    /// Replies to every waiting inspection. The owner calls this after its maintenance, when it is about to wait
    /// for its next input. When the pending receipts cannot be read, `pending_receipts` reports `u64::MAX`.
    pub(super) fn reply_inspections(&mut self) {
        for done in self.inspections.drain(..) {
            let _ = done.send(TestState {
                last_entry: self.read_to,
                catalog_pins: self.retained_catalog.len(),
                history_pins: self.pins.len(),
                pending_receipts: self
                    .current
                    .store
                    .pending_receipts(&self.current.index.head().root)
                    .unwrap_or(u64::MAX),
                pinned_floor: self.current.store.pinned_floor(&self.current.index.head().root).unwrap_or(0),
            });
        }
    }
}
