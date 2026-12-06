//! The log's journal entries as the sequencer writes them (`log::journal`). Every batch that wrote an entry ends
//! with a `mac`, as does a segment before the command that starts the next, so no listed segment ends past one. A
//! `pq` seal over the last command follows a second or more after the last one was asked for, at the next second
//! once the log goes quiet, before every checkpoint entry, and before a drain or stop ends the log, each after a
//! `signer` entry carrying the key, the first time this sequencer seals in a segment. The seals are signed on a
//! thread of their own (`signer`) and appended to the next batch, so a periodic seal may follow commands after the
//! one it names; the sequencer's thread waits for one only at a checkpoint, whose seal is asked for beside its state
//! root, and at the log's end. Nothing is sealed while sequencing is frozen or fenced (`Sequencer::stopped`).

mod signer;

pub(crate) use signer::Shared as SealsShared;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::{AccountId, Millis};
use tokio::time::Instant as TokioInstant;

use crate::log::{CheckpointDomain, JournalKey, LogEntry, PqSeal, SignerKey};
use crate::sequencer::Sequencer;
use crate::tee::EnclaveKey;

/// The longest the log goes between seals while it takes commands, and after its last command once it goes quiet.
pub(crate) const SEAL_INTERVAL: Duration = Duration::from_secs(1);

/// A command a seal can name: its seq, the seal link and cumulative prefix after it, and its stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sealable {
    pub seq: u64,
    pub link: B256,
    pub prefix: B256,
    pub ts: Millis,
}

/// The journal the sequencer writes: the MAC key, the `pq-seal` thread, and where the seals stand.
pub(super) struct Journal {
    /// `None` for a sequencer that writes no journal entries, a release from before them, which only tests run.
    key: Option<JournalKey>,
    signer: Option<signer::Signer>,
    /// An entry has been appended since the last `mac`.
    unmacced: bool,
    /// The last command logged, which the next seal names.
    last: Option<Sealable>,
    /// The seq of the last seal asked for, which the next one names as its previous.
    previous: Option<u64>,
    /// When the last seal was asked for, on the sequencer's clock.
    asked_at: Option<std::time::Instant>,
    /// The seals asked for and not yet appended, oldest first, with their commands.
    asked: VecDeque<Sealable>,
    /// The segment this sequencer's `signer` entry has been written in.
    segment: Option<u64>,
    /// The command the last seal appended right after it names: a log head names only such a command.
    sealed: Option<Sealable>,
    /// How long checkpoints waited on their seals, for the wait benchmark.
    #[cfg(test)]
    pub(super) checkpoint_waits: Vec<Duration>,
}

impl Journal {
    /// The journal of a sequencer whose log's last seal by this key names `previous`, and whose last command, when
    /// the log ends on one, is `last`, starting the `pq-seal` thread. `sealed` is the last command a seal names.
    /// Error cases:
    /// - the thread cannot start
    pub(super) fn recovered(
        key: &EnclaveKey,
        previous: Option<u64>,
        last: Option<Sealable>,
        sealed: Option<Sealable>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            key: Some(key.journal_mac_key()),
            signer: Some(signer::Signer::start().context("starting the pq-seal thread")?),
            // The start's first flush ends the log with this enclave's MAC over what its recovery verified, which a
            // later recovery then starts from, the predecessor's tail of a handover included.
            unmacced: true,
            last,
            previous,
            asked_at: None,
            asked: VecDeque::new(),
            segment: None,
            sealed,
            #[cfg(test)]
            checkpoint_waits: Vec::new(),
        })
    }

    /// What the sequencer's loop waits on for a signed seal, while it seals.
    pub(super) fn woken(&self) -> Option<Arc<SealsShared>> {
        self.signer.as_ref().map(signer::Signer::shared)
    }

    /// The last command a seal this sequencer appended, or recovery found, names with no command between them: where
    /// a log head may stand.
    pub(super) fn sealed(&self) -> Option<Sealable> {
        self.sealed
    }

    /// Whether this sequencer writes the journal.
    pub(super) fn writes(&self) -> bool {
        self.key.is_some()
    }

    /// Whether a command no seal has been asked for is logged.
    fn uncovered(&self) -> bool {
        self.last.is_some_and(|last| self.previous.is_none_or(|previous| last.seq > previous))
    }
}

impl Sequencer {
    /// Stops writing journal entries, as a release from before them: a test's stand-in for one.
    #[cfg(test)]
    pub(crate) fn write_no_journal(&mut self) {
        (self.journal.key, self.journal.signer) = (None, None);
    }

    /// Notes the command just logged, at `seq` with seal link `link`, cumulative prefix `prefix` and stamp `ts`.
    pub(super) fn journal_command(&mut self, seq: u64, link: B256, prefix: B256, ts: Millis) {
        self.journal.last = Some(Sealable { seq, link, prefix, ts });
        self.journal.unmacced = true;
    }

    /// Notes an entry other than a command or a `mac` just appended.
    pub(super) fn journal_entry(&mut self) {
        self.journal.unmacced = true;
    }

    /// Ends the open segment with a `mac` when a command whose line is `bytes` long starts the next.
    /// Error cases:
    /// - the log cannot be written
    pub(super) fn journal_before_command(&mut self, bytes: u64) -> anyhow::Result<()> {
        if self.log.starts_segment(bytes) { self.append_mac() } else { Ok(()) }
    }

    /// At a batch's end, before it is staged: appends the seals signed so far, asks for one when due, and ends the
    /// batch with a `mac` when it wrote an entry.
    /// Error cases:
    /// - a seal failed to sign, or the log cannot be written
    pub(super) fn journal_batch_end(&mut self) -> anyhow::Result<()> {
        self.take_seals()?;
        if self.seal_due() {
            self.ask_seal()?;
        }
        self.append_mac()
    }

    /// The loop's wake-up for the journal: appends the seals signed so far, and asks for one when due.
    /// Error cases:
    /// - a seal failed to sign, or the thread ended
    pub(super) fn journal_wake(&mut self) -> anyhow::Result<()> {
        self.take_seals()?;
        if self.seal_due() {
            self.ask_seal()?;
        }
        Ok(())
    }

    /// When the loop wakes to ask for a seal over a quiet log's last commands: the interval after the last one
    /// was asked for, while commands no seal covers wait and none is being signed.
    pub(super) fn journal_deadline(&self) -> Option<TokioInstant> {
        let journal = &self.journal;
        let idle = journal.signer.is_some() && journal.asked.is_empty() && journal.uncovered() && self.may_seal();
        let since = |at| self.clock.instant().saturating_duration_since(at);
        let left = journal.asked_at.map_or(Duration::ZERO, |at| SEAL_INTERVAL.saturating_sub(since(at)));
        idle.then(|| TokioInstant::now() + left)
    }

    /// Asks for the seal over the last command, which a checkpoint over it needs, before the checkpoint waits for a
    /// member's confirmation of its seq: a member confirms only a sealed seq. Nothing while sequencing has stopped.
    /// Error cases:
    /// - the thread has ended
    pub(super) fn seal_before_confirmation(&mut self) -> anyhow::Result<()> {
        if self.stopped() { Ok(()) } else { self.ask_checkpoint_seal().map(drop) }
    }

    /// The state root after `seq`, the last command, with the seal over it appended first: the seal signs while the
    /// root is computed and goes before the checkpoint entry. `None`, writing nothing, when the command needs a seal
    /// and sequencing has stopped.
    /// Error cases:
    /// - the root cannot be computed, a seal failed to sign, or the log cannot be written
    pub(super) fn sealed_root(&mut self, seq: u64) -> anyhow::Result<Option<[u8; 32]>> {
        if !self.ask_checkpoint_seal()? {
            return Ok(None);
        }
        let root = self.checkpoint_root(seq)?.0;
        self.seal_checkpoint(seq)?;
        Ok(Some(root))
    }

    /// Asks for a seal over the last command unless one has been, so a checkpoint over it can wait for it beside its
    /// root (`seal_checkpoint`). `false` when the command needs a seal and sequencing has stopped, which signs none:
    /// no checkpoint may then end its run.
    /// Error cases:
    /// - the thread has ended
    fn ask_checkpoint_seal(&mut self) -> anyhow::Result<bool> {
        if !self.journal.uncovered() {
            return Ok(true);
        }
        if self.journal.writes() && self.stopped() {
            return Ok(false);
        }
        self.ask_seal().map(|()| true)
    }

    /// Appends every seal asked for, waiting for those still being signed, before a checkpoint entry at `seq`, which
    /// must be the last one a seal names.
    /// Error cases:
    /// - a seal failed to sign, or the thread ended, or the log cannot be written
    /// - with the journal written, no seal names `seq`: the checkpoint would end a run no seal covers
    fn seal_checkpoint(&mut self, seq: u64) -> anyhow::Result<()> {
        let began = std::time::Instant::now();
        self.drain_seals()?;
        #[cfg(test)]
        self.journal.checkpoint_waits.push(began.elapsed());
        #[cfg(not(test))]
        let _ = began;
        if self.journal.writes() && self.journal.last.is_some() {
            ensure!(
                self.journal.sealed.is_some_and(|sealed| sealed.seq == seq),
                "no pq seal names seq {seq}, which the checkpoint covers"
            );
        }
        Ok(())
    }

    /// Seals the log's last command and appends every seal asked for, waiting for them: before a drain or stop ends
    /// the log, so nothing it acknowledged stays covered by ECDSA alone.
    /// Error cases:
    /// - a seal failed to sign, or the thread ended, or the log cannot be written
    pub(super) fn seal_log_end(&mut self) -> anyhow::Result<()> {
        self.ask_checkpoint_seal()?;
        self.drain_seals()
    }

    /// Appends every seal asked for, blocking for the ones still being signed.
    /// Error cases:
    /// - a seal failed to sign, or the thread ended, or the log cannot be written
    fn drain_seals(&mut self) -> anyhow::Result<()> {
        while !self.journal.asked.is_empty() {
            let signer = self.journal.signer.as_ref().context("a seal was asked for with no pq-seal thread")?;
            let seal = signer.wait()?;
            self.append_seal(seal)?;
        }
        Ok(())
    }

    /// Appends each seal signed so far, in the order they were asked for.
    /// Error cases:
    /// - a seal failed to sign, or the log cannot be written
    fn take_seals(&mut self) -> anyhow::Result<()> {
        while let Some(seal) = self.journal.signer.as_ref().and_then(signer::Signer::try_take) {
            self.append_seal(seal?)?;
        }
        Ok(())
    }

    /// Whether the next seal is due: a command no seal covers waits, none is being signed, and the interval since the
    /// last one was asked for has passed.
    fn seal_due(&self) -> bool {
        let journal = &self.journal;
        journal.signer.is_some()
            && journal.asked.is_empty()
            && journal.uncovered()
            && journal.asked_at.is_none_or(|at| self.clock.instant().saturating_duration_since(at) >= SEAL_INTERVAL)
            && self.may_seal()
    }

    /// Whether a seal may be asked for now: sequencing has not stopped, and the open segment takes an entry, which a
    /// segment a crash left linked and empty does only once its first command opens it.
    fn may_seal(&self) -> bool {
        !self.stopped() && self.log.takes_non_command()
    }

    /// Asks the `pq-seal` thread for a seal over the last command, naming the last seal asked for as its previous.
    /// Nothing while sequencing has stopped, without a journal, or while the open segment takes no entry yet.
    /// Error cases:
    /// - the thread has ended
    fn ask_seal(&mut self) -> anyhow::Result<()> {
        let (Some(signer), Some(last)) = (&self.journal.signer, self.journal.last) else { return Ok(()) };
        if !self.may_seal() {
            return Ok(());
        }
        let seal = PqSeal {
            signer: AccountId(self.key.address()),
            domain: CheckpointDomain { chain_id: self.chain_id, vault: self.vault },
            seq: last.seq,
            link: last.link,
            prefix: last.prefix,
            previous: self.journal.previous,
            signature: String::new(),
        };
        signer.send(self.key.clone(), seal)?;
        self.journal.previous = Some(last.seq);
        self.journal.asked_at = Some(self.clock.instant());
        self.journal.asked.push_back(last);
        Ok(())
    }

    /// Appends `seal`, the oldest asked for, after this signer's `signer` entry when the open segment lacks it.
    /// Error cases:
    /// - the log cannot be written
    fn append_seal(&mut self, seal: PqSeal) -> anyhow::Result<()> {
        let asked = self.journal.asked.pop_front().context("a seal arrived that was never asked for")?;
        ensure!(asked.seq == seal.seq, "the pq-seal thread returned seq {} for seq {}", seal.seq, asked.seq);
        let segment = self.log.open_segment();
        if self.journal.segment != segment {
            self.record(LogEntry::Signer(SignerKey::of(seal.signer, self.key.pq_public_key())))?;
            self.journal.segment = segment;
        }
        self.record(LogEntry::Pq(seal))?;
        // A head stands only where a seal follows its command with no command between, so a promotion that goes
        // on from it keeps every run end sealed (`Cover::clean`).
        if self.journal.last.is_some_and(|last| last.seq == asked.seq) {
            self.journal.sealed = Some(asked);
        }
        Ok(())
    }

    /// Ends what has been appended with a `mac` over the link after it, at the offset it takes, when an entry has been
    /// appended since the last.
    /// Error cases:
    /// - the log cannot be written
    fn append_mac(&mut self) -> anyhow::Result<()> {
        let Some(key) = self.journal.key.as_ref().filter(|_| self.journal.unmacced) else { return Ok(()) };
        let Some(at) = self.log.last_offset().filter(|_| self.log.takes_non_command()).map(crate::log::Offset::next)
        else {
            return Ok(());
        };
        let mac = key.entry(CheckpointDomain { chain_id: self.chain_id, vault: self.vault }, at, self.command_link);
        let offset = self.record(LogEntry::Mac(mac))?;
        ensure!(offset == at, "the journal MAC for {at} was appended at {offset}");
        self.journal.unmacced = false;
        Ok(())
    }
}
