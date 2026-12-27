//! A watcher's follower held to the ranges published on chain, and the copy it reads a range's place from.

use std::path::PathBuf;

use tokio::sync::watch;

use crate::availability::published::Ranges;
use crate::log::Manifest;
use crate::standby::Follower;

impl Follower {
    /// Holds the copy to `ranges`: a command the stream or the archive serves at a published seq that differs from the
    /// published one does not extend the copy, which reads as the operator's log no longer extending it.
    pub(crate) fn hold_to(&mut self, ranges: Ranges) {
        self.copied.hold_to(ranges);
    }

    /// The copy's directory and the manifest its writer publishes, which bounds a read to what it has flushed.
    pub(crate) fn log_source(&self) -> (PathBuf, watch::Receiver<Manifest>) {
        (self.dir.clone(), self.manifest.clone())
    }
}
