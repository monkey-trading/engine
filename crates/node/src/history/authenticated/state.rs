//! This module defines the heads of the authenticated index and the state leaf that every version of the tree
//! stores. Together, they record how far the index has progressed.
//!
//! A command is identified by its seq, its timestamp and a digest of the whole command, so each identity has a
//! fixed size. The state leaf stores the last command indexed and the command prefix through it, so every version
//! of the tree commits to the prefix of the log that it holds. The leaf also stores the range of the expiry queue,
//! the next list generation and the retention.
//!
//! A state is either complete or pending. A complete state is written only when an update has finished all its
//! work. A pending state is written by the stages before that, and it never becomes a head.
//!
//! This module does not write the state leaf. `staging` writes it with every stage.

use anyhow::{Context, Result, ensure};
use engine_core::types::Millis;
use serde::{Deserialize, Deserializer, Serialize};

use crate::authenticated::{Root, Store};
use crate::history::authenticated::model::Stored;
use crate::log::{CommandEntry, Offset, command_digest};

pub(super) const STATE_KEY: &[u8] = b"history/v2/state";
/// The layout of the index's stored values, which the state leaf records. Format 3 stores list and queue headers in
/// their fixed-width form (`model::Stored`). It stores a queue item without its event's header, because expiry
/// reads that header from the lists.
const FORMAT: u32 = 3;

/// A fixed-size identity of one command. The digest covers the whole canonical command, its seal and its logged
/// events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandId {
    pub seq: u64,
    pub ts: Millis,
    pub digest: [u8; 32],
}

/// One complete version of the authenticated index, as a signed certificate carries it.
///
/// A head is accepted only from the caller's own authenticated execution, or from a signature the caller has
/// verified.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    pub root: Root,
    #[serde(deserialize_with = "required_command")]
    pub last_command: Option<CommandId>,
    pub command_prefix: [u8; 32],
    pub queue_lo: u64,
    pub queue_hi: u64,
    pub next_generation: u64,
    pub retention_ms: Millis,
}

/// The state leaf that every version of the tree stores at `STATE_KEY`.
///
/// A pending state's root may hold partial expiry, payload or list work, so it cannot become a head that readers
/// see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    format: u32,
    pub complete: bool,
    #[serde(deserialize_with = "required_command")]
    pub last_command: Option<CommandId>,
    pub command_prefix: [u8; 32],
    pub queue_lo: u64,
    pub queue_hi: u64,
    pub next_generation: u64,
    pub retention_ms: Millis,
}

impl Stored for State {
    /// Returns the state's JSON.
    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a state of plain fields encodes")
    }

    /// Error cases:
    /// - the bytes are not one state's JSON
    fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(bytes)?)
    }
}

impl CommandId {
    /// Returns the identity of `command`. The digest is the log's own digest of the whole typed command, never a
    /// digest of a truncated list of events.
    /// Error cases:
    /// - the canonical encoding of the command fails
    /// - the seal's signature is malformed, as for `command_digest`
    pub fn of(command: &CommandEntry) -> Result<Self> {
        Ok(Self { seq: command.sequenced.seq, ts: command.sequenced.ts, digest: command_digest(command)? })
    }
}

impl Head {
    /// Returns where the feed resumes after the last indexed command. The offset is that command's seq at index 1,
    /// so the checkpoint and release entries at the same seq are still delivered as fences. For the empty head, the
    /// offset is the start of seq 0.
    pub fn resume_at(&self) -> Offset {
        self.last_seq().map_or(Offset::start_of(0), |seq| Offset { seq, index: 1 })
    }

    /// Returns the empty head, the only canonical head whose tree has no state leaf. No version of the tree
    /// stores the empty head.
    /// Error cases:
    /// - the retention is not positive
    pub fn empty(namespace: [u8; 32], retention_ms: Millis) -> Result<Self> {
        ensure!(retention_ms > 0, "history retention must be positive");
        Ok(Self {
            root: Root::empty(namespace),
            last_command: None,
            command_prefix: [0; 32],
            queue_lo: 0,
            queue_hi: 0,
            next_generation: 0,
            retention_ms,
        })
    }

    /// Returns the seq of the last command that a complete update indexed. Returns `None` for the empty head.
    pub fn last_seq(&self) -> Option<u64> {
        self.last_command.map(|command| command.seq)
    }

    /// Returns the timestamp of the last command that a complete update indexed. The timestamp is recorded even for a
    /// command with no logged events.
    /// Returns `None` for the empty head.
    pub fn last_ts(&self) -> Option<Millis> {
        self.last_command.map(|command| command.ts)
    }

    /// Returns the state that the tree's state leaf must equal at this head. The tree of the empty head stores no
    /// state leaf. The state is always complete, and it does not depend on the root.
    pub(super) fn state(&self) -> State {
        State {
            format: FORMAT,
            complete: true,
            last_command: self.last_command,
            command_prefix: self.command_prefix,
            queue_lo: self.queue_lo,
            queue_hi: self.queue_hi,
            next_generation: self.next_generation,
            retention_ms: self.retention_ms,
        }
    }
}

impl State {
    /// Returns the head of this complete state at `root`, the final durable root of its update. A pending state
    /// cannot become a head.
    /// Error cases:
    /// - the state is invalid
    /// - the state is pending
    pub fn head(self, root: Root) -> Result<Head> {
        self.validate()?;
        ensure!(self.complete, "pending history state cannot be published");
        Ok(Head {
            root,
            last_command: self.last_command,
            command_prefix: self.command_prefix,
            queue_lo: self.queue_lo,
            queue_hi: self.queue_hi,
            next_generation: self.next_generation,
            retention_ms: self.retention_ms,
        })
    }

    /// Checks the state's own fields. The check reads no list, queue, file or SQL row.
    /// Error cases:
    /// - the format is not `FORMAT`
    /// - the retention is not positive
    /// - the last command's timestamp is negative
    /// - `queue_lo` is above `queue_hi`
    /// - a state with no command is not the canonical empty state
    pub fn validate(&self) -> Result<()> {
        ensure!(self.format == FORMAT, "unknown authenticated history format");
        ensure!(self.retention_ms > 0, "history retention must be positive");
        ensure!(self.queue_lo <= self.queue_hi, "history queue interval is reversed");
        match self.last_command {
            Some(last) => ensure!(last.ts >= 0, "negative history command time"),
            None => ensure!(
                self.complete
                    && self.command_prefix == [0; 32]
                    && self.queue_lo == 0
                    && self.queue_hi == 0
                    && self.next_generation == 0,
                "noncanonical empty history progress"
            ),
        }
        Ok(())
    }

    /// Returns the horizon, the oldest timestamp of an event that the index can keep. The horizon is the last
    /// command's timestamp less the retention. An event timestamped exactly at the horizon stays in the index. With no
    /// command, the horizon is `i64::MIN`.
    pub fn horizon(&self) -> Millis {
        self.last_command.map_or(i64::MIN, |last| last.ts.saturating_sub(self.retention_ms))
    }
}

/// Proves the state leaf at `head`, a complete head that the caller has authenticated, and returns the state.
/// An absent leaf is accepted only for the empty head.
/// Error cases:
/// - the head's own fields are invalid, as `State::validate` checks
/// - the storage fails
/// - the state is missing, unproved or malformed
/// - the state is pending
/// - a field differs from the head
pub(super) fn checked_state(store: &Store, head: &Head) -> Result<State> {
    let expected = head.state();
    expected.validate()?;
    match store.read(&head.root, STATE_KEY).context("proving history state")? {
        Some(bytes) => {
            let actual: State = serde_json::from_slice(&bytes).context("decoding history state")?;
            actual.validate()?;
            ensure!(actual.complete, "pending history state cannot be resumed");
            ensure!(actual == expected, "history state differs from certified head");
        }
        None => ensure!(*head == Head::empty(head.root.namespace, head.retention_ms)?, "missing history state"),
    }
    Ok(expected)
}

/// Decodes the last command, which may be null but must be present on disk and in certificates.
/// Error cases:
/// - the field is missing
/// - the command's identity is malformed
fn required_command<'de, D: Deserializer<'de>>(decoder: D) -> std::result::Result<Option<CommandId>, D::Error> {
    Option::<CommandId>::deserialize(decoder)
}
