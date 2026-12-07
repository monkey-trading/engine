//! A clean seal under flow. A log head, a member's confirmation and a promotion's start stand only at a seal that
//! follows the command it names with no command between (`Cover::clean`), and a seal the `pq-seal` thread signs
//! while commands arrive lands after later ones. So at least every `CLEAN_INTERVAL` a batch's end asks for a seal over
//! its last command and holds what the log takes after it until the seal is signed: the commands go on being stamped
//! and applied, their entries and the batches they end are held in order, and once the seal is appended right after
//! the command it names, the held entries follow it and each held batch is staged in turn. The sequencer's thread
//! waits for no signature: only the held batches' sync, about a signing's time, every `CLEAN_INTERVAL`. A wait
//! on the thread comes only where the log is written other than by a command or its entries (a checkpoint, a drain,
//! a payout's sync), or past `MAX_HOLD`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;

use crate::log::{LogEntry, Offset, offset_of};
use crate::sequencer::pipeline::Staged;
use crate::sequencer::{Sequencer, StreamBody, StreamMsg};

/// The longest the log goes under flow without a clean seal: how far a log head, a member's confirmation and a
/// promotion's start can trail the log's last command, well inside the liveness rule's heartbeat interval.
pub(crate) const CLEAN_INTERVAL: Duration = Duration::from_secs(5);

/// The longest a hold may stand before a batch's end waits for its seal on the sequencer's thread: a signing takes a
/// millisecond or so, so only a stalled `pq-seal` thread reaches it.
const MAX_HOLD: Duration = Duration::from_millis(250);

/// What the log took after the command a clean seal names while the seal is signed, in order.
pub(in crate::sequencer) enum Held {
    /// A command's line, the seal link after it, and its stream message.
    Command { line: Vec<u8>, link: B256, message: Arc<StreamMsg> },
    /// Another entry, as its stream message carries it.
    Entry(Arc<StreamMsg>),
    /// A `mac` at `at` after the seal link `link`, made over the held lines once they are appended.
    Mac { at: Offset, link: B256 },
    /// The end of a batch, with what it releases but its sync.
    BatchEnd(Box<Staged>),
}

/// A clean seal being signed, and what the log took after the command it names.
pub(in crate::sequencer) struct Hold {
    /// The command the seal names.
    seq: u64,
    /// The seal link after it.
    link: B256,
    /// When the hold began, on the sequencer's clock.
    began: std::time::Instant,
    held: Vec<Held>,
    /// The offset of the last entry held.
    last: Option<Offset>,
}

impl Hold {
    /// Whether the hold holds a command: an entry before one would stand at the seal's seq, which the seal precedes.
    pub(super) fn holds_command(&self) -> bool {
        self.last.is_some()
    }

    /// The offset of the last entry held.
    pub(super) fn last(&self) -> Option<Offset> {
        self.last
    }

    /// The command the seal names.
    pub(super) fn seq(&self) -> u64 {
        self.seq
    }
}

impl Sequencer {
    /// Whether a clean seal is due at this batch's end: commands no seal covers wait, none is being signed, and the
    /// last clean seal is `CLEAN_INTERVAL` or more behind.
    pub(super) fn clean_due(&self) -> bool {
        let journal = &self.journal;
        let since = |at| self.clock.instant().saturating_duration_since(at);
        journal.hold.is_none()
            && journal.asked.is_empty()
            && journal.uncovered()
            && journal.last_clean_at.is_none_or(|at| since(at) >= journal.clean_interval)
            && self.may_seal()
    }

    /// Ends a batch as the loop does, a clean seal held into place when due, then makes everything durable as `flush`
    /// does, waiting for the held seal: for a generator that writes a node's flow without its loop.
    /// Error cases:
    /// - as `stage_or_hold` and `flush`
    #[cfg(test)]
    pub(crate) fn flush_holding(&mut self) -> anyhow::Result<()> {
        if let Some(release) = self.stage_or_hold(crate::sequencer::pipeline::Batch::default())? {
            self.submit(release)?;
        }
        self.flush()
    }

    /// Starts holding what the log takes after its last command, whose seal was just asked for.
    pub(super) fn start_hold(&mut self) {
        let Some(last) = self.journal.last.filter(|last| self.journal.asked.back().is_some_and(|a| a.seq == last.seq))
        else {
            return;
        };
        let began = self.clock.instant();
        self.journal.hold = Some(Hold { seq: last.seq, link: last.link, began, held: Vec::new(), last: None });
    }

    /// Holds a command's `line`, the seal link after it being `link`, and its stream `message`.
    pub(in crate::sequencer) fn hold_command(&mut self, line: Vec<u8>, link: B256, message: Arc<StreamMsg>) {
        if let Some(hold) = self.journal.hold.as_mut() {
            hold.last = Some(message.offset);
            hold.held.push(Held::Command { line, link, message });
        }
    }

    /// The offset `entry` takes after the held entries, which a command must lead.
    /// Error cases:
    /// - no hold, or one that holds no command yet
    pub(in crate::sequencer) fn held_offset(&mut self, entry: &LogEntry) -> anyhow::Result<Offset> {
        let hold = self.journal.hold.as_mut().context("no hold")?;
        ensure!(hold.last.is_some(), "an entry before any held command stands at the seal's seq");
        let offset = offset_of(hold.last, entry)?;
        hold.last = Some(offset);
        Ok(offset)
    }

    /// Holds a `mac` at `at` after the seal link `link`, for the release to make over the held lines.
    /// Error cases:
    /// - no hold, or one that holds no command yet, or `at` is not the offset after the held entries
    pub(in crate::sequencer) fn hold_mac(&mut self, at: Offset, link: B256) -> anyhow::Result<()> {
        let placeholder = LogEntry::Mac(crate::log::JournalMac { tag: String::new(), lines: None });
        let offset = self.held_offset(&placeholder)?;
        ensure!(offset == at, "the held journal MAC for {at} stands at {offset}");
        if let Some(hold) = self.journal.hold.as_mut() {
            hold.held.push(Held::Mac { at, link });
        }
        Ok(())
    }

    /// Holds an entry's stream `message`.
    pub(in crate::sequencer) fn hold_entry(&mut self, message: Arc<StreamMsg>) {
        if let Some(hold) = self.journal.hold.as_mut() {
            hold.held.push(Held::Entry(message));
        }
    }

    /// Holds a batch's end, `staged`, or, past `MAX_HOLD`, waits for the seal and stages it.
    /// Error cases:
    /// - as `settle_hold`
    pub(in crate::sequencer) fn hold_batch(&mut self, staged: Staged) -> anyhow::Result<Option<Staged>> {
        let since = |at| self.clock.instant().saturating_duration_since(at);
        let Some(hold) = self.journal.hold.as_mut() else { return Ok(Some(staged)) };
        hold.held.push(Held::BatchEnd(Box::new(staged)));
        if since(hold.began) >= MAX_HOLD {
            self.settle_hold()?;
        }
        Ok(None)
    }

    /// Waits for the held seal on this thread, then appends it and what was held: before the log is written other than
    /// by a command and its entries, and past `MAX_HOLD`.
    /// Error cases:
    /// - the seal failed to sign, the thread ended, or the log cannot be written
    pub(in crate::sequencer) fn settle_hold(&mut self) -> anyhow::Result<()> {
        if self.journal.hold.is_some() {
            self.drain_seals()?;
        }
        ensure!(self.journal.hold.is_none(), "the held seal was appended with its hold still standing");
        Ok(())
    }

    /// Appends what `hold` held, after its seal, which was just appended: each command after a MAC that ends the
    /// open segment when it starts the next, as `journal_before_command` writes it, each entry, and each batch's end
    /// staged and submitted in turn.
    /// Error cases:
    /// - an entry takes another offset than its stream message names, or the log cannot be written or synced
    pub(super) fn release_hold(&mut self, hold: Hold) -> anyhow::Result<()> {
        #[cfg(test)]
        self.journal.hold_waits.push(self.clock.instant().saturating_duration_since(hold.began));
        let (mut link, mut macced) = (hold.link, false);
        self.journal.after_sealed = None;
        for held in hold.held {
            match held {
                Held::Command { line, link: after, message } => {
                    if !macced
                        && self.log.starts_segment(line.len() as u64)
                        && let Some(at) = self.log.last_offset().map(Offset::next)
                        && self.journal.key.is_some()
                    {
                        let mac = self.mac_at(at, link)?;
                        self.record_direct(mac)?;
                    }
                    let offset = self.log.append_command_line(message.offset.seq, &line)?;
                    ensure!(offset == message.offset, "a held command took {offset}, not {}", message.offset);
                    if let StreamBody::Command(command) = &message.body {
                        self.journal.after_sealed = self.journal.after_sealed.or(Some(command.sequenced.ts));
                    }
                    self.outbox.push(message);
                    (link, macced) = (after, false);
                }
                Held::Entry(message) => {
                    let offset = self.log.append(&LogEntry::from(message.body.clone()))?;
                    ensure!(offset == message.offset, "a held entry took {offset}, not {}", message.offset);
                    macced = matches!(message.body, StreamBody::Mac(_));
                    self.outbox.push(message);
                }
                Held::Mac { at, link: after } => {
                    let mac = self.mac_at(at, after)?;
                    let offset = self.record_direct(mac)?;
                    ensure!(offset == at, "a held journal MAC took {offset}, not {at}");
                    macced = true;
                }
                Held::BatchEnd(staged) => {
                    let release = self.release_staged(*staged)?;
                    self.submit(release)?;
                }
            }
        }
        self.journal.unmacced = !macced;
        Ok(())
    }
}
