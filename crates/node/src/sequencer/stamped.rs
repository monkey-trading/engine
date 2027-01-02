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
use crate::sequencer::{Refused, Sequencer, StreamBody, StreamMsg};

/// A command the sequencer stamped: the stream message carrying its entry, which owns the events it
/// produced, or none when it logged nothing. It logs nothing when sequencing had stopped, and for a compact refusal
/// past the refusal allowance. It reads as those events.
#[derive(Clone, Default)]
pub struct Stamped {
    message: Option<Arc<StreamMsg>>,
    /// The sequencer's reason for logging nothing for a compact refusal past the refusal allowance.
    past: Option<PastAllowance>,
}

/// A compact refusal past the refusal allowance at its timestamp, which the sequencer logged nothing for.
#[derive(Clone, Copy, Debug)]
struct PastAllowance {
    /// The milliseconds until a record for the account fits the allowance.
    wait_ms: u64,
    /// Whether the part of the allowance that accounts share turned the record away.
    shared: bool,
}

impl Deref for Stamped {
    type Target = [Event];

    /// The command's events; none when it logged nothing.
    fn deref(&self) -> &[Event] {
        match self.message.as_deref().map(|message| &message.body) {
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
    /// Returns the answer to a compact refusal past the refusal allowance, which logs nothing. `wait_ms` is the wait
    /// until a record fits, and `shared` says whether the allowance that accounts share turned the record away.
    pub(super) fn past(wait_ms: u64, shared: bool) -> Self {
        Stamped { message: None, past: Some(PastAllowance { wait_ms, shared }) }
    }

    /// Returns the sequencer's answer to the compact refusal that produced this `Stamped`.
    pub(super) fn refused(&self) -> Refused {
        match self.past {
            Some(PastAllowance { wait_ms, shared }) => Refused::Past { wait_ms, shared },
            None => Refused::Logged(self.to_vec()),
        }
    }

    /// The command's events.
    pub fn as_slice(&self) -> &[Event] {
        self
    }

    /// The command's log entry, when it logged one.
    pub(super) fn entry(&self) -> Option<&CommandEntry> {
        match self.message.as_deref().map(|message| &message.body) {
            Some(StreamBody::Command(entry)) => Some(entry),
            _ => None,
        }
    }
}

impl Sequencer {
    /// Logs `sequenced`, just applied, with `events`, those it produced: encodes the events once,
    /// seals the entry in the v2 seal format at the command seal chain after it, under the signer epoch this
    /// node holds, extends the cumulative command prefix and the prefix points with it and retains that,
    /// appends its line, and queues it for the stream, which takes the events. `derived`, the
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
        let domain = CheckpointDomain { chain_id: self.chain_id, vault: self.vault };
        let seal = self.key.seal_command_v2(domain, sequenced.seq, self.signer_epoch, link);
        encoded.seal = Some(&seal);
        let line = encoded.line()?;
        let identity = encoded.identity()?;
        self.command_prefix = extend_command_prefix(self.command_prefix, identity.digest);
        self.prefixes.record(sequenced.seq, B256::from(self.command_prefix));
        self.points.command(sequenced.seq, B256::from(self.command_prefix), identity.len);
        self.tip_seal_epoch = Some(self.signer_epoch);
        // While a clean seal is signed the line is held, to follow it (`journal::hold`).
        let (seq, held) = (sequenced.seq, self.journal.holding());
        let offset = match held {
            true => Offset::start_of(seq),
            false => {
                // A command that starts the next segment follows the open one's last MAC.
                self.journal_before_command(line.len() as u64)?;
                self.log.append_command_line(seq, &line)?
            }
        };
        self.command_link = link;
        self.journal_command(seq, link, B256::from(self.command_prefix), sequenced.ts);
        let entry = CommandEntry { sequenced, events: Some(events), seal: Some(seal) };
        let message = Arc::new(StreamMsg::new(offset, LogEntry::Command(entry)).stamped_at(self.time.stamped_at()));
        match held {
            true => self.hold_command(line, link, message.clone()),
            false => self.outbox.push(message.clone()),
        }
        let stamped = Stamped { message: Some(message), past: None };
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
        if !self.journal.holding() {
            return self.record_direct(entry);
        }
        // While a clean seal is signed the entry is held, after a held command (`journal::hold`); one before any
        // would stand at the seal's seq, which the seal precedes, so the seal is waited for.
        if !self.journal.holds_command() {
            self.settle_hold()?;
            return self.record_direct(entry);
        }
        self.follow(&entry);
        let offset = self.held_offset(&entry)?;
        self.hold_entry(Arc::new(StreamMsg::new(offset, entry)));
        self.journal_entry();
        Ok(offset)
    }

    /// `record`, appending to the log now.
    /// Error cases:
    /// - the log cannot be written
    pub(super) fn record_direct(&mut self, entry: LogEntry) -> anyhow::Result<Offset> {
        self.follow(&entry);
        let offset = self.log.append(&entry)?;
        self.outbox.push(Arc::new(StreamMsg::new(offset, entry)));
        self.journal_entry();
        Ok(offset)
    }

    /// Notes `entry` for the stats worker or the fold before it, and a withdrawal for shutdown's capture.
    fn follow(&mut self, entry: &LogEntry) {
        if matches!(entry, LogEntry::Withdrawal(_)) {
            self.captures.uncaptured = None;
        }
        match self.marks.stats() {
            Some(stats) => stats.follow_entry(entry),
            None => self.captures.fold_before_worker(entry),
        }
    }

    /// A receiver of the newest commands' derived rows, which the sequencer publishes as it applies
    /// each command.
    pub(crate) fn derived_rows(&self) -> watch::Receiver<DerivedRows> {
        self.derived.subscribe()
    }

    /// A receiver of the history at the newest durable released head, which v2 answers and frames name. A start
    /// publishes the history at the recovered head before the sequencer timestamps any command. The start publishes
    /// `None` when the recovered log has no released head. The sequencer then publishes the history again whenever a
    /// durable batch that it releases changes it.
    pub(crate) fn history(&self) -> watch::Receiver<Option<engine_wire::Head>> {
        self.history.subscribe()
    }
}
