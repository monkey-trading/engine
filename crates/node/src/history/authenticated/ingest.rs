//! This module indexes commands in the authenticated index.
//!
//! An update indexes a batch of consecutive commands. For each command, it first expires the events older than the
//! horizon, then appends the command's account events. All of this work runs in stages, which `staging` limits in
//! size. The update publishes one new head only when every command in the batch has been indexed.
//!
//! This module does not commit the stages itself. `staging` splits the update into stages and commits each one.

use anyhow::{Context, Result, ensure};

use crate::authenticated::Root;
use crate::history::account_of;
use crate::history::authenticated::Index;
use crate::history::authenticated::blobs::{delete_event, write_event};
use crate::history::authenticated::lists::{append, metadata, pop, row};
use crate::history::authenticated::model::{Payload, Queued, Row, event_kind, queue_key};
use crate::history::authenticated::overlay::Overlay;
use crate::history::authenticated::staging::{StageInfo, Staged};
use crate::history::authenticated::state::{CommandId, State, checked_state};
use crate::history::derived::{Taken, indexed};
use crate::log::{Offset, extend_command_prefix};

impl Index {
    /// Indexes `command`. The caller has already authenticated the prefix of the log that the command extends. No
    /// pending root is exposed to readers or can be sealed into a snapshot.
    /// Error cases:
    /// - as for `ingest_taken`
    #[cfg(test)]
    pub fn ingest(&mut self, command: crate::log::CommandEntry) -> Result<()> {
        self.ingest_batch(std::slice::from_ref(&command))
    }

    /// Indexes `commands` in the same way as `ingest_taken`, for commands that derive no rows.
    /// Error cases:
    /// - as for `ingest_taken`
    #[cfg(test)]
    pub fn ingest_batch(&mut self, commands: &[crate::log::CommandEntry]) -> Result<()> {
        self.ingest_batch_observed(commands, |_, _, _| Ok(()))
    }

    /// Indexes consecutive `commands` as one published update.
    ///
    /// A batch with at least one command to index costs one synced commit, made by its complete stage, and one unsynced
    /// commit for each full private stage. A batch with none commits nothing. Without batching, each command would cost
    /// a synced commit. Each command's derived rows are stored after its logged events.
    ///
    /// Each command is compared with the last command accepted before it, which is the head's last command or an
    /// earlier command in `commands`. A command whose seq is below that command's seq is skipped. A command at the
    /// same seq must match that command exactly, and is then skipped. On any error, the published head is unchanged.
    /// Error cases:
    /// - the writer requires a fresh generation
    /// - the storage, the proof or the check of the head's state fails
    /// - a command's seq is more than one above the last accepted command's seq
    /// - a command's timestamp is below the last accepted command's timestamp
    /// - the first command of an empty index is not at seq 0
    /// - a command at the seq of the last accepted command differs from it
    /// - a command's timestamp is negative
    /// - a command's identity cannot be computed (`CommandId::of`)
    /// - staging the update fails, as for `stage_commands`
    /// - the lease on the new root is not admitted
    /// - the new state is invalid or unproved
    pub(crate) fn ingest_taken(&mut self, commands: &[Taken]) -> Result<()> {
        self.ingest_with(commands, &mut |_, _, _| Ok(()))
    }

    /// Runs the staged update for `commands`. After each private commit, it calls `observe`, which lets a test
    /// inspect the commit or inject a failure.
    /// Error cases:
    /// - as for `ingest_taken`
    /// - `observe` returns a failure
    fn ingest_with(
        &mut self,
        commands: &[Taken],
        observe: &mut impl FnMut(&Index, &Root, StageInfo) -> Result<()>,
    ) -> Result<()> {
        ensure!(!self.requires_rebuild, "history writer requires a fresh verified generation");
        let state = match checked_state(&self.store, &self.head) {
            Ok(state) => state,
            Err(error) => {
                self.requires_rebuild = true;
                return Err(error);
            }
        };
        let mut last = state.last_command;
        let mut fresh = Vec::with_capacity(commands.len());
        for taken in commands {
            let command = &taken.command;
            if last.is_some_and(|last| command.sequenced.seq < last.seq) {
                // The caller has already authenticated the same prefix, so the older command is skipped. The index's
                // payloads, which may have expired, are not an authority for checking a replayed command.
                continue;
            }
            let identity = CommandId::of(command)?;
            if let Some(last) = last {
                if identity.seq == last.seq {
                    ensure!(identity == last, "conflicting retry at history tip");
                    continue;
                }
                ensure!(last.seq.checked_add(1) == Some(identity.seq), "gap in authenticated history commands");
                ensure!(identity.ts >= last.ts, "reversed history command time");
            } else {
                ensure!(identity.seq == 0, "fresh history must start at command zero");
            }
            ensure!(identity.ts >= 0, "negative history command time");
            last = Some(identity);
            fresh.push((taken, identity));
        }
        if fresh.is_empty() {
            return Ok(());
        }

        let result = stage_commands(self, &fresh, state, observe).and_then(|(root, state)| {
            let pin = self.store.lease(&root)?;
            let head = state.head(root)?;
            checked_state(&self.store, &head)?;
            Ok((head, pin))
        });
        match result {
            Ok((head, pin)) => {
                self.head = head;
                self._visible_pin = pin;
                Ok(())
            }
            Err(error) => {
                // A private stage that was acknowledged still cannot be retried from the older public root. The
                // writer therefore requires a fresh generation.
                self.requires_rebuild = true;
                Err(error)
            }
        }
    }

    /// Indexes `command` and calls `observe` after each private commit. Readers can still query the
    /// index at its old head while the commits run.
    /// Error cases:
    /// - the update fails
    /// - `observe` fails
    #[cfg(test)]
    pub(super) fn ingest_observed(
        &mut self,
        command: crate::log::CommandEntry,
        observe: impl FnMut(&Index, &Root, StageInfo) -> Result<()>,
    ) -> Result<()> {
        self.ingest_batch_observed(std::slice::from_ref(&command), observe)
    }

    /// Indexes `commands` in one update, in the same way as `ingest_observed`.
    /// Error cases:
    /// - the update fails
    /// - `observe` fails
    #[cfg(test)]
    pub(super) fn ingest_batch_observed(
        &mut self,
        commands: &[crate::log::CommandEntry],
        mut observe: impl FnMut(&Index, &Root, StageInfo) -> Result<()>,
    ) -> Result<()> {
        let taken: Vec<Taken> =
            commands.iter().map(|command| Taken { command: command.clone(), derived: None }).collect();
        self.ingest_with(&taken, &mut observe)
    }
}

/// Indexes `commands` in stages of limited size, then writes the one complete state, and returns its root and
/// state. Each command expires and appends against the state that the commands before it left.
/// Error cases:
/// - the lease on the starting root is not admitted
/// - expiring the events older than the horizon fails, as for `expire`
/// - an event's kind has no storage tag (`event_kind`)
/// - an identity or counter does not fit its type
/// - writing an event's payload fails, as for `write_event`
/// - appending an event's header fails, as for `append`
/// - the new queue ordinal is already occupied
/// - the storage, a proof, a private stage or the final sync fails
fn stage_commands(
    index: &Index,
    commands: &[(&Taken, CommandId)],
    old: State,
    observe: &mut impl FnMut(&Index, &Root, StageInfo) -> Result<()>,
) -> Result<(Root, State)> {
    let mut stage = Staged::new(&index.store, &index.head.root, old)?;
    let mut notify = |root: &Root, info: StageInfo| observe(index, root, info);
    for (taken, identity) in commands {
        let before = stage.state.clone();
        stage.state.last_command = Some(*identity);
        stage.state.command_prefix = extend_command_prefix(before.command_prefix, identity.digest);
        expire(&mut stage, &before, &mut notify)?;
        for (ordinal, event) in indexed(&taken.command, taken.derived.as_ref()).enumerate() {
            let Some(account) = account_of(&event) else {
                continue;
            };
            let mut value = Row {
                account,
                kind: event_kind(&event)?,
                cursor: Offset {
                    seq: identity.seq,
                    index: u32::try_from(ordinal).context("history event cursor overflow")?,
                },
                ts: identity.ts,
                payload: Payload { length: 0, chunks: 0 },
            };
            value.payload = write_event(&mut stage, &value, &event, &mut notify)?;
            let all = append(&mut stage.overlay, value.all_list(), &value, &mut stage.state)?;
            let kind = append(&mut stage.overlay, value.kind_list(), &value, &mut stage.state)?;
            let key = queue_key(stage.state.queue_hi);
            ensure!(stage.overlay.read::<Queued>(&key)?.is_none(), "new history queue ordinal is occupied");
            stage.overlay.put(key, &Queued { account, kind: value.kind, all, by_kind: kind })?;
            stage.state.queue_hi = stage.state.queue_hi.checked_add(1).context("history queue overflow")?;
            stage.flush_if_full(&mut notify)?;
        }
    }
    stage.finish()
}

/// Returns the queue item at `ordinal` and its event's header. Both lists hold that header at the item's ranks.
/// The item and both list references are read through the overlay and checked before expiry uses them.
/// Error cases:
/// - `ordinal` is outside the old state's queue range
/// - the storage or a proof fails
/// - the queue item is missing or invalid
/// - the queue item's two lists share a generation
/// - a list's metadata is missing or invalid
/// - a list's generation does not match the queue item's
/// - a list's rank is outside the list, missing or invalid, as `row` checks
/// - the two lists hold different headers
fn queued(overlay: &mut Overlay, old: &State, ordinal: u64) -> Result<(Queued, Row)> {
    ensure!(old.queue_lo <= ordinal && ordinal < old.queue_hi, "queue ordinal outside old interval");
    let item: Queued = overlay.read(&queue_key(ordinal))?.context("missing chronological history queue item")?;
    ensure!(item.all.generation != item.by_kind.generation, "history lists share a generation");
    let mut rows = Vec::with_capacity(2);
    for (list, position) in [(item.all_list(), item.all), (item.kind_list(), item.by_kind)] {
        let meta = metadata(overlay, list, old)?.context("queue references absent history metadata")?;
        ensure!(meta.generation == position.generation, "history queue/list generation mismatch");
        rows.push(row(overlay, list, &meta, position.rank, old)?);
    }
    ensure!(rows[0] == rows[1], "history queue/list header mismatch");
    Ok((item, rows.swap_remove(0)))
}

/// Deletes every event timestamped before the horizon, with every chunk of its payload. An event timestamped exactly at
/// the horizon stays in the index.
/// Error cases:
/// - the queue, its order, a list or a payload is inconsistent
/// - a counter overflows
/// - the storage, a proof or a private commit fails
fn expire(stage: &mut Staged, old: &State, observe: &mut impl FnMut(&Root, StageInfo) -> Result<()>) -> Result<()> {
    let horizon = stage.state.horizon();
    let mut previous: Option<Row> = None;
    while stage.state.queue_lo < stage.state.queue_hi {
        let (item, row) = queued(&mut stage.overlay, old, stage.state.queue_lo)?;
        if let Some(previous) = &previous {
            ensure!(previous.cursor < row.cursor && previous.ts <= row.ts, "unordered history queue");
        }
        if row.ts >= horizon {
            break;
        }
        delete_event(stage, &row, observe)?;
        ensure!(
            stage.overlay.read::<Queued>(&queue_key(stage.state.queue_lo))?.as_ref() == Some(&item),
            "expiring history queue header changed"
        );
        pop(&mut stage.overlay, item.all_list(), item.all, &row, old)?;
        pop(&mut stage.overlay, item.kind_list(), item.by_kind, &row, old)?;
        stage.overlay.delete(queue_key(stage.state.queue_lo))?;
        stage.state.queue_lo = stage.state.queue_lo.checked_add(1).context("history queue overflow")?;
        previous = Some(row);
        stage.flush_if_full(observe)?;
    }
    Ok(())
}
