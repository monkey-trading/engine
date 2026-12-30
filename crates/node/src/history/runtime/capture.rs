//! This module completes a checkpoint capture into a paired recovery cache, and raises an alert when completing the
//! capture fails.
//!
//! A capture is normally completed when the owner reaches its checkpoint. When the owner is behind its input, the
//! capture is completed before its checkpoint instead.
//!
//! This module does not collect what a capture holds. `sequencer::snapshots` collects it at the checkpoint.

use std::fmt::Display;

use anyhow::{Result, ensure};
use tracing::{warn, warn_span};

use crate::history::runtime::Actor;
use crate::snapshot::sealing::{Capture, HistorySeal};

impl Actor {
    /// Receives `capture` from the sequencer. A failed refresh of the retained references skips the capture, with
    /// Warning `snapshot_cleanup_failed`. Otherwise the result depends on where the owner stands:
    ///
    /// - When the owner already stands at the capture's checkpoint, the owner completes the capture at once.
    /// - When the owner has already passed the checkpoint, the capture fails, with `snapshot_write_failed`.
    /// - Otherwise the owner holds the capture.
    ///
    /// The owner holds a capture until one of these comes first:
    ///
    /// - the owner reaches the capture's checkpoint;
    /// - a full turn shows the input running ahead of the owner (`complete_behind`);
    /// - a repair drops the capture, with no alert;
    /// - the owner's loop ends, which drops the capture with no alert.
    ///
    /// Error cases:
    /// - another capture is in flight
    /// - indexing the turn's commands fails
    pub(super) fn seal(&mut self, capture: Box<Capture>) -> Result<()> {
        ensure!(self.pending.is_none(), "more than one in-flight history capture");
        if let Err(error) = self.settle_pins() {
            warn!(alert = "snapshot_cleanup_failed", "skipping another optional capture: {error:#}");
        } else if self.last_entry == Some(capture.snapshot.offset) {
            // This is shutdown's capture of the checkpoint that this owner has just received. Once the turn's commands
            // are indexed, the index stands at that checkpoint, unless a stop interrupts the indexing.
            self.index_commands()?;
            let checkpoint = self.at_checkpoint.clone();
            self.complete_capture(capture, checkpoint.as_ref());
        } else if self.last_entry.is_some_and(|last| last > capture.snapshot.offset) {
            self.capture_failed(capture.snapshot.offset.seq, "optional checkpoint fence was already crossed");
        } else {
            self.pending = Some(capture);
        }
        Ok(())
    }

    /// Publishes the paired cache for `capture`, with the history indexed by then. The capture's checkpoint must be
    /// the last entry read, which `taken` holds when that entry is a checkpoint. Any other last entry drops the
    /// capture.
    pub(super) fn complete_capture(&mut self, capture: Box<Capture>, taken: Option<&crate::log::Checkpoint>) {
        let offset = capture.snapshot.offset;
        if self.last_entry != Some(offset) || taken != Some(&capture.snapshot.checkpoint) {
            self.capture_failed(offset.seq, "history did not observe the exact captured checkpoint");
            return;
        }
        self.store_capture(capture);
    }

    /// Publishes the paired cache for the capture waiting for its checkpoint, if there is one, with the history
    /// indexed so far. That history ends before the checkpoint.
    ///
    /// The owner calls this when its input runs ahead of it, so the capture does not wait for the backlog. An owner
    /// that has indexed no command keeps the capture waiting.
    pub(super) fn complete_behind(&mut self) {
        if self.current.index.head().last_seq().is_none() {
            return;
        }
        if let Some(capture) = self.pending.take() {
            self.store_capture(capture);
        }
    }

    /// Publishes the paired cache for `capture` with the history indexed so far, at or before its checkpoint. The
    /// checkpoint is durable in the log, because the sequencer syncs the log before it hands a capture over. When
    /// completing the capture fails, the owner raises `snapshot_write_failed`.
    fn store_capture(&mut self, capture: Box<Capture>) {
        let offset = capture.snapshot.offset;
        // A rename followed by a failed directory sync must not release this version's data.
        self.retained_catalog.insert(offset, capture.catalog_pin.clone());
        // `stored` resolves only the failures raised before this call to `take`. A failure raised later, such as one
        // from the shutdown wait, stays open for the next stored capture.
        let taken = self.write_alert.take();
        let mut history = HistorySeal {
            id: self.current.id,
            store: &self.current.store,
            index: &self.current.index,
            pins: &mut self.pins,
        };
        match (*capture).complete(&self.cfg, &mut history, (&self.key, &self.lifecycle), &self.stopped) {
            Ok(()) => {
                // The pair's history certificate is a signed head at the history indexed when the pair was stored.
                let head = self.current.index.head();
                self.certified_seq = head.last_seq();
                self.last_certified = Some(head.root);
                self.write_alert.stored(taken);
            }
            Err(error) => self.capture_failed(offset.seq, format_args!("keeping earlier caches: {error:#}")),
        }
        self.refresh_pins();
    }

    /// Raises `snapshot_write_failed` for the capture of the checkpoint at `seq`. The next stored capture resolves
    /// the alert. The seq goes in the span's context, not in an event field, because an alert's fields identify its
    /// episode. Failures at successive checkpoints therefore stay one episode.
    pub(super) fn capture_failed(&self, seq: u64, reason: impl Display) {
        self.write_alert
            .failed(|| warn_span!("capture", seq).in_scope(|| warn!(alert = "snapshot_write_failed", "{reason}")));
    }
}
