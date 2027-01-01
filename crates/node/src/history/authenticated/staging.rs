//! This module splits one update of the authenticated index into stages of limited size.
//!
//! An update's work has no limit, because a command can expire or append any number of events of any size. A
//! stage collects verified changes in an overlay until the overlay reaches `STAGED_KEYS` keys or `STAGED_BYTES`
//! bytes. The stage then commits the changes to a private, pending root and starts a new overlay. The last stage
//! marks the state complete and commits the root that becomes the new head.
//!
//! This module does not decide what an update changes. `ingest` builds each update.

use anyhow::Result;

use crate::authenticated::{Lease, Root, Store};
use crate::history::authenticated::model::PAYLOAD_CHUNK_BYTES;
use crate::history::authenticated::overlay::Overlay;
use crate::history::authenticated::state::{STATE_KEY, State};

/// The number of keys at which a stage commits, 4,096. The value is a storage preference, not a limit on
/// commands, payloads, accounts or expiry.
///
/// The value exceeds the keys that one update of the history owner's `INDEX_BATCH` commands writes at 0.6 account
/// events a command, counting appends and expiry. The test
/// `an_owners_update_of_three_events_in_five_commands_is_one_stage` shows that such an update is one stage. The
/// recovery benchmark writes a log at ten times the load expected at launch, and that log has 0.57 account events a
/// command. Each stage is a SQLite transaction, whose commit runs SQLite's own sync of the database file.
pub(super) const STAGED_KEYS: usize = 4096;

/// The value bytes at which a stage commits, 32 payload chunks, whatever its number of keys. The count includes
/// proved old values and staged values. A large event's chunks, written or expired, reach this limit well before
/// `STAGED_KEYS`.
pub(super) const STAGED_BYTES: usize = 32 * PAYLOAD_CHUNK_BYTES;

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(super) struct StageInfo {
    pub keys: usize,
    pub buffered_bytes: usize,
}

#[cfg(not(test))]
pub(super) type StageInfo = ();

pub(super) struct Staged {
    store: Store,
    pub root: Root,
    pub state: State,
    pub overlay: Overlay,
    _pin: Lease,
}

impl Staged {
    /// Returns a stage that starts at `root` with `state` marked pending. The `Index` holds a lease on the complete
    /// old root. The stage holds its own lease on its current root, which is `root` until the stage's first commit.
    /// Error cases:
    /// - the lease on `root` is not admitted
    pub fn new(store: &Store, root: &Root, mut state: State) -> Result<Self> {
        state.complete = false;
        let pin = store.lease(root)?;
        Ok(Self { store: store.clone(), root: root.clone(), state, overlay: Overlay::session(store, &pin), _pin: pin })
    }

    /// Commits the stage when its overlay has reached `STAGED_KEYS` keys or `STAGED_BYTES` bytes. Callers call this
    /// after each payload chunk that they write or delete, and after each event's list and queue changes. A stage can
    /// therefore pass its limits by the work done between two calls.
    /// Error cases:
    /// - the commit fails, as for `flush`
    pub fn flush_if_full(&mut self, observe: &mut impl FnMut(&Root, StageInfo) -> Result<()>) -> Result<()> {
        if self.overlay.len() >= STAGED_KEYS || self.overlay.held_bytes() >= STAGED_BYTES {
            self.flush(observe)?;
        }
        Ok(())
    }

    /// Marks the state complete and commits the last stage, returning its root and state. The caller calls this
    /// only after every expiry, payload chunk, list rank and queue change has succeeded.
    /// Error cases:
    /// - the last commit fails, as for `flush`
    pub fn finish(mut self) -> Result<(Root, State)> {
        self.state.complete = true;
        self.flush(&mut |_, _| Ok(()))?;
        Ok((self.root, self.state))
    }

    /// Commits the overlay with the current state written into it, so every stage records its state. A pending
    /// stage's root is never returned as a head.
    /// Error cases:
    /// - the state is invalid
    /// - the storage, or the proof of the old state, fails
    /// - the `Store` update, its sync or the lease fails
    /// - the test observer fails
    fn flush(&mut self, observe: &mut impl FnMut(&Root, StageInfo) -> Result<()>) -> Result<()> {
        self.state.validate()?;
        self.overlay.put(STATE_KEY.to_vec(), &self.state)?;
        #[cfg(test)]
        let info = StageInfo { keys: self.overlay.len(), buffered_bytes: self.overlay.buffered_bytes() };
        #[cfg(not(test))]
        let info = ();
        let fresh = Overlay::new(&self.store, &self.root);
        let updates = std::mem::replace(&mut self.overlay, fresh).finish();
        // A pending stage is never a head, so its commit skips the store's sync of the file and its directory. The
        // complete stage's synced update makes every earlier stage durable with it. A crash before then resumes from
        // the head the stages started at.
        let root = if self.state.complete {
            self.store.update(&self.root, updates)?
        } else {
            self.store.update_unsynced(&self.root, updates)?
        };
        let pin = self.store.lease(&root)?;
        self.root = root;
        self.overlay = Overlay::session(&self.store, &pin);
        self._pin = pin;
        if !self.state.complete {
            observe(&self.root, info)?;
        }
        Ok(())
    }
}
