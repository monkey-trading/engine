//! A command's log entry, built around its events encoded once (`log::EncodedCommand`), and what the
//! sequencer hands back for the command: the stream message that carries its entry, so the events are
//! never copied for it.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use engine_core::event::Event;
use tokio::sync::watch;

use crate::history::derived::{Derived, DerivedRows};
use crate::log::{
    CheckpointDomain, CommandEntry, EncodedCommand, LogEntry, Offset, encode_events, extend_command_prefix,
};
use crate::sequencer::{Sequencer, StreamBody, StreamMsg};

/// A command the sequencer stamped: the stream message carrying its entry, which owns the events it
/// produced, or none when sequencing had stopped and it logged nothing. It reads as those events.
#[derive(Clone, Default)]
pub struct Stamped(Option<Arc<StreamMsg>>);

impl Deref for Stamped {
    type Target = [Event];

    /// The command's events; none when it logged nothing.
    fn deref(&self) -> &[Event] {
        match self.0.as_deref().map(|message| &message.body) {
            Some(StreamBody::Command(entry)) => entry.events.as_deref().unwrap_or_default(),
            _ => &[],
        }
    }
}

impl<T: AsRef<[Event]>> PartialEq<T> for Stamped {
    /// Whether the command's events are `other`'s.
    fn eq(&self, other: &T) -> bool {
        self.deref() == other.as_ref()
    }
}

impl fmt::Debug for Stamped {
    /// As the command's events.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.deref().fmt(f)
    }
}

impl Stamped {
    /// The command's events.
    pub fn as_slice(&self) -> &[Event] {
        self
    }

    /// The command's log entry, when it logged one.
    pub(super) fn entry(&self) -> Option<&CommandEntry> {
        match self.0.as_deref().map(|message| &message.body) {
            Some(StreamBody::Command(entry)) => Some(entry),
            _ => None,
        }
    }
}

impl Sequencer {
    /// Logs `sequenced`, just applied, with `events`, those it produced: encodes the events once,
    /// seals the entry at the command seal chain after it, extends the cumulative command prefix with
    /// it and retains that, appends its line, and queues it for the stream, which takes the events. `derived`, the
    /// rows it derived, reaches the dashboard record.
    /// Error cases:
    /// - the command cannot be encoded, or the log cannot be written
    pub(super) fn log_command(
        &mut self,
        sequenced: Sequenced,
        events: Vec<Event>,
        derived: Option<&Derived>,
    ) -> anyhow::Result<Stamped> {
        let raw = encode_events(&events)?;
        let mut encoded = EncodedCommand { sequenced: &sequenced, events: &raw, seal: None };
        let link = encoded.link(self.command_link)?;
        let seal = self.key.seal_command(CheckpointDomain { chain_id: self.chain_id, vault: self.vault }, link);
        encoded.seal = Some(&seal);
        let line = encoded.line()?;
        // A command that starts the next segment follows the open one's last MAC.
        self.journal_before_command(line.len() as u64)?;
        self.command_prefix = extend_command_prefix(self.command_prefix, encoded.digest()?);
        self.prefixes.record(sequenced.seq, B256::from(self.command_prefix));
        let offset = self.log.append_command_line(sequenced.seq, &line)?;
        self.command_link = link;
        self.journal_command(sequenced.seq, link, B256::from(self.command_prefix), sequenced.ts);
        let entry = CommandEntry { sequenced, events: Some(events), seal: Some(seal) };
        let message = Arc::new(StreamMsg::new(offset, LogEntry::Command(entry)).stamped_at(self.time.stamped_at()));
        self.outbox.push(message.clone());
        let stamped = Stamped(Some(message));
        self.report_stats(&stamped, derived);
        // Before the stats worker starts, no fold takes the command, so the one recovery folded no longer stands.
        if self.marks.stats().is_none()
            && self.captures.fold.is_some()
            && let Some(entry) = stamped.entry().cloned()
        {
            self.captures.fold_before_worker(&LogEntry::Command(entry));
        }
        Ok(stamped)
    }

    /// Appends an entry to the log and queues it for the stream at its offset. After a withdrawal entry,
    /// shutdown takes no capture of the checkpoint before it: a cache seals the log at its checkpoint.
    /// Error cases:
    /// - the log cannot be written
    pub(super) fn record(&mut self, entry: LogEntry) -> anyhow::Result<Offset> {
        if matches!(entry, LogEntry::Withdrawal(_)) {
            self.captures.uncaptured = None;
        }
        match self.marks.stats() {
            Some(stats) => stats.follow_entry(&entry),
            None => self.captures.fold_before_worker(&entry),
        }
        let offset = self.log.append(&entry)?;
        self.outbox.push(Arc::new(StreamMsg::new(offset, entry)));
        self.journal_entry();
        Ok(offset)
    }

    /// A receiver of the newest commands' derived rows, which the sequencer publishes as it applies
    /// each command.
    pub(crate) fn derived_rows(&self) -> watch::Receiver<DerivedRows> {
        self.derived.subscribe()
    }
}
