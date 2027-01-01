//! This module signs history heads, maintains the pins that retained references need, and collects retired versions.
//!
//! A signed head records a complete version of the index on disk. A later start can resume the index at a signed
//! head, and index from the log the commands after that head.
//!
//! Signed heads and recovery caches refer to versions of the index. A pin is a lease in the store, and collection
//! cannot retire a pinned version. A refresh of the pins reads every reference again. Collection runs only after a
//! refresh that succeeds.
//!
//! The owner signs a head and collects at the interval that `CERTIFY_COMMANDS` sets. The documentation of
//! `CERTIFY_COMMANDS` also lists the other times at which the owner signs a head. Each run of `maintain` makes at most
//! `MAX_COLLECTION_TURNS` collection calls. A collection that is still progressing continues in a later run.
//!
//! This module does not index commands. `history::authenticated` indexes them.

use anyhow::Result;
use tracing::warn;

use crate::history::runtime::{Actor, CERTIFY_COMMANDS, MAX_COLLECTION_TURNS};
use crate::snapshot::head;

impl Actor {
    /// Returns whether `CERTIFY_COMMANDS` commands have been indexed since `certified_seq`, the seq of the last head
    /// that the owner certified in this process. `certified_seq` is unset after every start. Until it is set, any
    /// command in the index makes the function return true.
    pub(super) fn certification_due(&self) -> bool {
        self.current
            .index
            .head()
            .last_seq()
            .is_some_and(|seq| self.certified_seq.is_none_or(|signed| seq.saturating_sub(signed) >= CERTIFY_COMMANDS))
    }

    /// Returns whether `CERTIFY_COMMANDS` commands have been indexed since collection last became idle or stopped
    /// making progress. `collected_seq` is unset after every start. Until it is set, any command in the index makes the
    /// function return true. A captured checkpoint signs a head but does not collect.
    pub(super) fn collection_due(&self) -> bool {
        self.current
            .index
            .head()
            .last_seq()
            .is_some_and(|seq| self.collected_seq.is_none_or(|done| seq.saturating_sub(done) >= CERTIFY_COMMANDS))
    }

    /// Signs and publishes a head for the index's current complete version, unless `last_certified` already holds that
    /// version's root. `last_certified` is set when this process publishes a signed head or stores a capture. It is
    /// unset after a start and after a repair, so a version that an earlier run signed is signed again. An index that
    /// holds no command signs nothing. A failed refresh of the pins defers the signing, with Warning
    /// `snapshot_cleanup_failed`.
    ///
    /// The signed head is an optional pointer. A failure to write it therefore leaves the live verified history in
    /// place, with every root pin whose release is still uncertain.
    pub(super) fn certify_latest(&mut self) {
        let head = self.current.index.head();
        if head.last_seq().is_none() {
            return;
        }
        if self.last_certified.as_ref() == Some(&head.root) {
            return;
        }
        if let Err(error) = self.settle_pins() {
            warn!(alert = "snapshot_cleanup_failed", "deferring another publication allocation: {error:#}");
            return;
        }
        let root = head.root.clone();
        let certified = (|| {
            {
                let mut publication = self.lifecycle.publication()?;
                publication.settle()?;
                self.pins.refresh(&self.cfg, self.domain)?;
                self.pins.protect(&head.root)?;
                head::prepare(&self.cfg, &mut publication)?;
            }
            // The proof, the signature and the fsync run outside the lifecycle lock, which the sequencer also takes.
            let staged = head::stage(&self.cfg, self.domain, self.current.id, &self.current.store, head, &self.key)?;
            let mut publication = self.lifecycle.publication()?;
            publication.settle()?;
            staged.publish(&mut publication)
        })();
        match certified {
            Ok(statement) => {
                self.certified_seq = statement.head.last_seq();
                self.last_certified = Some(root);
                self.refresh_pins();
            }
            Err(error) => {
                warn!(alert = "history_head_write_failed", "latest complete pointer remains optional: {error:#}")
            }
        }
    }

    /// Collects retired versions in at most `MAX_COLLECTION_TURNS` calls, each of limited size. The collection runs
    /// only after a complete refresh of the retained references. A failed collection, or a failed publication of the
    /// new root, marks the generation damaged and starts a repair.
    /// Error cases:
    /// - the repair fails, which includes a failed publication of the rebuilt generation
    pub(super) fn maintain(&mut self) -> Result<()> {
        if let Err(error) = self.settle_pins() {
            warn!(alert = "snapshot_cleanup_failed", "deferring version and generation retirement: {error:#}");
            return Ok(());
        }
        if self.current.index.head().root.version.is_none() {
            return Ok(());
        }
        let indexed = self.current.index.head().last_seq();
        let before = self.current.index.head().root;
        for _ in 0..MAX_COLLECTION_TURNS {
            let start = self.current.index.head().root;
            match self.current.index.maintenance(crate::authenticated::COMPLETE_RECEIPT_BUDGET) {
                Ok(report) => {
                    if report.idle || self.current.index.head().root == start {
                        // Collection is done until another `CERTIFY_COMMANDS` commands are indexed. A collection that
                        // has not reached this point stays due.
                        self.collected_seq = indexed;
                        break;
                    }
                }
                Err(error) => {
                    self.damaged(&error);
                    return self.repair();
                }
            }
        }
        if self.current.index.head().root != before {
            if let Err(error) = self.publish() {
                self.damaged(&error);
                return self.repair();
            }
            self.certify_latest();
        }
        Ok(())
    }

    /// Refreshes the retained references. Retired versions are released only when the whole refresh succeeds.
    pub(super) fn refresh_pins(&mut self) {
        if let Err(error) = self.settle_pins() {
            warn!(alert = "snapshot_cleanup_failed", "retaining cache version pins: {error:#}");
        }
    }

    /// Refreshes the complete set of retained references. The refresh runs under the same publication gate that
    /// orders durable writes and metadata.
    /// Error cases:
    /// - the publication owner is poisoned (`Lifecycle::publication`)
    /// - settling the publication fails, as for `Publication::settle`, which includes a pending directory barrier
    /// - the retained references cannot be listed
    /// - a retained reference cannot be authenticated
    /// - a referenced version cannot be leased
    pub(super) fn settle_pins(&mut self) -> Result<()> {
        let mut publication = self.lifecycle.publication()?;
        publication.settle()?;
        let retained = crate::snapshot::pins::catalog_references(&self.cfg, self.domain, &self.lifecycle.payloads())?;
        self.pins.refresh(&self.cfg, self.domain)?;
        self.retained_catalog
            .retain(|offset, view| retained.iter().any(|(at, root)| at == offset && root == &view.certified().root));
        Ok(())
    }
}
