//! This module holds a stage's pending changes in memory before the stage commits them. A page also reads through an
//! overlay, and writes nothing to it.
//!
//! An overlay answers a read from the stage's own writes, or else from a value proved against the old root. It
//! holds nothing else, so every value a stage builds on is either proved or written by the stage itself. The
//! stage limits how much its overlay holds (`staging`).
//!
//! This module does not commit the changes. `staging` commits them. Each stage but an update's last commits to a
//! pending root, and the last stage commits the update's complete root.

use std::collections::BTreeMap;

use anyhow::{Context, Result};

use crate::authenticated::{Lease, Root, Session, Store};
use crate::history::authenticated::model::Stored;

pub(super) struct Overlay {
    store: Store,
    root: Root,
    /// The read connection and transaction through which a private stage proves every old value. It is `None` when the
    /// overlay reads from the store directly.
    session: Option<Session>,
    reads: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// The bytes of every value held so far. The count includes proved old values and staged values, and counts
    /// each rewrite of a key again.
    held: usize,
}

impl Overlay {
    /// Returns an empty overlay at `root`, the old root. A read of a key that the overlay has not written is proved
    /// against `root`.
    pub fn new(store: &Store, root: &Root) -> Self {
        Self {
            store: store.clone(),
            root: root.clone(),
            session: None,
            reads: BTreeMap::new(),
            writes: BTreeMap::new(),
            held: 0,
        }
    }

    /// Returns an empty overlay in the same way as `new`, at `pin`'s root. The overlay proves every old value over
    /// one read session of that root, and `finish` ends the session before the stage is written.
    pub fn session(store: &Store, pin: &Lease) -> Self {
        Self { session: Some(pin.session()), ..Self::new(store, pin.root()) }
    }

    /// Returns the decoded value at `key`, from the overlay's own write or from the old root. `None` means the
    /// key is deleted or proved absent.
    /// Error cases:
    /// - the storage, the proof or the decoding fails
    pub fn read<T: Stored>(&mut self, key: &[u8]) -> Result<Option<T>> {
        self.read_bytes(key)?.map(|bytes| T::decode(&bytes).context("decoding history value")).transpose()
    }

    /// Returns the bytes at `key`, from the overlay's own write or else proved against the pinned old root. Returns
    /// `None` when the key holds no value.
    /// Error cases:
    /// - the storage fails
    /// - the proof of the value or of its absence fails
    pub fn read_bytes(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(value) = self.writes.get(key) {
            return Ok(value.clone());
        }
        self.prove_old(key)?;
        Ok(self.reads.get(key).expect("proved result is recorded").clone())
    }

    /// Stages `value`, a header or state of limited size, at `key`. The old value, or its absence, is proved
    /// first.
    /// Error cases:
    /// - the storage, or the proof of the old value, fails
    pub fn put<T: Stored>(&mut self, key: Vec<u8>, value: &T) -> Result<()> {
        self.put_bytes(key, value.encode())
    }

    /// Stages `value`, raw payload bytes, at `key`. The old value, or its absence, is proved first.
    /// Error cases:
    /// - the storage, or the proof of the old value, fails
    pub fn put_bytes(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        self.prove_old(&key)?;
        self.held = self.held.saturating_add(value.len());
        self.writes.insert(key, Some(value));
        Ok(())
    }

    /// Stages the deletion of `key`. The old value, or its absence, is proved first.
    /// Error cases:
    /// - the storage fails
    /// - the proof of the value or of its absence fails
    pub fn delete(&mut self, key: Vec<u8>) -> Result<()> {
        self.prove_old(&key)?;
        self.writes.insert(key, None);
        Ok(())
    }

    /// Returns the number of distinct keys written. Staging uses this count to decide when to commit. The count
    /// never limits retention or the number of events.
    pub fn len(&self) -> usize {
        self.writes.len()
    }

    /// Returns the bytes of the values held, including proved old values, staged values and each rewrite. Staging
    /// uses this count to limit its memory.
    pub fn held_bytes(&self) -> usize {
        self.held
    }

    /// Returns the bytes of every key and value buffered, for the test that holds staging to its memory limit.
    #[cfg(test)]
    pub fn buffered_bytes(&self) -> usize {
        self.reads
            .iter()
            .chain(&self.writes)
            .map(|(key, value)| key.len().saturating_add(value.as_ref().map_or(0, Vec::len)))
            .fold(0usize, usize::saturating_add)
    }

    /// Returns the update set, one change for each key, sorted by key. A write that leaves a key's old value
    /// unchanged is left out. Consuming the overlay ends its read session.
    pub fn finish(self) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        self.writes.into_iter().filter(|(key, value)| self.reads.get(key) != Some(value)).collect()
    }

    /// Proves the old value at `key`, or its absence, and records it. A key already recorded is not read again.
    /// Error cases:
    /// - the storage or the proof fails
    fn prove_old(&mut self, key: &[u8]) -> Result<()> {
        if !self.reads.contains_key(key) {
            let value = match &mut self.session {
                Some(session) => session.read(key),
                None => self.store.read(&self.root, key),
            };
            let value = value.context("proving old history value")?;
            self.held = self.held.saturating_add(value.as_ref().map_or(0, Vec::len));
            self.reads.insert(key.to_vec(), value);
        }
        Ok(())
    }
}
