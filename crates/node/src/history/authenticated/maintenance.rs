//! This module runs the store's maintenance on the authenticated index. Maintenance collects retired versions,
//! which changes the head's root but never its command prefix or any other progress.
//!
//! This module does not decide when maintenance runs. The history owner in `history::runtime` decides that.

use anyhow::{Result, ensure};

use crate::authenticated::GcReport;
use crate::history::authenticated::Index;
use crate::history::authenticated::state::checked_state;

impl Index {
    /// Runs one round of the store's garbage collection, limited by `budget`, and adopts the durable root it
    /// returns. The new head must record the same command, list and queue progress as the old one. Any failure
    /// marks the writer as requiring a rebuild.
    /// Error cases:
    /// - the writer already requires a rebuild
    /// - the storage, a proof, the garbage collection or its sync fails
    /// - the lease on the new root is not admitted
    /// - the state leaf at the new root differs from the old head's
    pub fn maintenance(&mut self, budget: usize) -> Result<GcReport> {
        ensure!(!self.requires_rebuild, "history writer requires a fresh verified generation");
        let result = (|| {
            checked_state(&self.store, &self.head)?;
            let (root, report) = self.store.gc(&self.head.root, budget)?;
            let pin = self.store.lease(&root)?;
            let mut next = self.head.clone();
            next.root = root;
            checked_state(&self.store, &next)?;
            self.head = next;
            self._visible_pin = pin;
            Ok(report)
        })();
        if result.is_err() {
            self.requires_rebuild = true;
        }
        result
    }
}
