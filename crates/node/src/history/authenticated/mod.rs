//! This module stores account history in an authenticated tree. The node uses this index when snapshots are
//! enabled.
//!
//! The index lives in one namespace of a `Store`. A `Store` is a Jellyfish Merkle tree stored on the host's disk.
//! Every value that the index reads from the store is proved against a root, so a value that the host changes fails
//! its proof.
//!
//! A head (`Head`) identifies one complete version of the index. It records the tree's root, the last command
//! indexed and the command prefix through that command. The command prefix is a running digest of every
//! command in the log up to a seq. A head therefore states that the index holds the history of exactly one
//! prefix of the log.
//!
//! An update commits its work in stages (`staging`). Each stage but the last commits to a private, pending root. A
//! private root can hold partial work, so it never becomes a head. Only the root that a complete update ends at
//! becomes the new head.
//!
//! This module does not decide when commands are indexed, when retired versions are collected or when a head is
//! signed. The history owner (`history::runtime`) and the node's start (`history::startup`) index commands. The
//! history owner collects retired versions and signs heads.

mod state;
pub use state::Head;
mod blobs;
mod ingest;
mod lists;
mod maintenance;
mod model;
mod overlay;
mod page;
mod staging;

use anyhow::Result;
use engine_core::types::Millis;

use crate::authenticated::{Lease, Store};
use crate::history::authenticated::state::checked_state;

/// The authenticated index at one complete head, with a lease that pins the head's version in the store. The pin is
/// safe against cancellation.
///
/// The history owner applies every change to its `Index` in turn. Readers see a head only once the owner publishes
/// it. Each reader resumes an `Index` of its own at a published head, and keeps that head while the owner's index
/// advances.
pub struct Index {
    store: Store,
    head: Head,
    _visible_pin: Lease,
    requires_rebuild: bool,
}

impl Index {
    /// Returns an empty index in `namespace`, a fresh namespace that the caller derives from the store's identity.
    /// The empty head is built in memory, so nothing read from disk is trusted to start the index.
    /// Error cases:
    /// - the retention is invalid
    /// - the storage fails
    /// - the lease is not admitted
    /// - the empty root's proof fails
    pub fn empty(store: Store, namespace: [u8; 32], retention_ms: Millis) -> Result<Self> {
        Self::resume(store, Head::empty(namespace, retention_ms)?)
    }

    /// Resumes the index at `certified_head`, a complete head that the caller has certified. Resuming proves the
    /// state leaf, whose fields the head must match. An absent state leaf is accepted only for the empty head.
    ///
    /// The index writes its tree nodes in the compact form. It writes each value of up to one chunk whole in its
    /// leaf.
    /// Error cases:
    /// - the storage fails
    /// - the state is unavailable
    /// - the state does not match the head
    /// - the head's root is a pending root
    /// - a proof or the lease fails
    pub fn resume(store: Store, certified_head: Head) -> Result<Self> {
        store.write_compactly(certified_head.root.namespace)?;
        let pin = store.lease(&certified_head.root)?;
        checked_state(&store, &certified_head)?;
        Ok(Self { store, head: certified_head, _visible_pin: pin, requires_rebuild: false })
    }

    /// Returns a copy of the index's last complete head, which is durable. Readers see this head once the history
    /// owner publishes it. A failed private stage leaves this head unchanged.
    pub fn head(&self) -> Head {
        self.head.clone()
    }

    /// Returns whether further writes require a fresh generation of the index, built again from the verified
    /// prefix of the log.
    pub fn requires_rebuild(&self) -> bool {
        self.requires_rebuild
    }
}

#[cfg(test)]
mod tests;
