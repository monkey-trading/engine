//! The log's journal entries as the sequencer writes them (`log::journal`). Every batch that wrote an entry ends
//! with a `mac`, as does a segment before the command that starts the next, so no listed segment ends past one, and
//! the entries before a checkpoint entry, so a read that goes on from the checkpoint, as a start from a snapshot of it
//! does, knows from that `mac` the lines the next one binds, whatever segments before it the host holds.
//!
//! A `pq` seal names the last command. The sequencer asks for one at these points:
//!
//! - a second or more after it asked for the last one;
//! - at the next second once the log goes quiet;
//! - before every checkpoint entry;
//! - right after the genesis's house capital credit, before any later command;
//! - before a drain or stop ends the log.
//!
//! The first time this sequencer seals in a segment, a `signer` entry carrying the key comes before the seal. The seals
//! are signed on a thread of their own (`signer`) and appended to the next batch, so a periodic seal may follow
//! commands after the one it names. The sequencer's thread waits for a seal only at a checkpoint, at the genesis's
//! credit and at the log's end. A checkpoint's seal is asked for beside its state root. Nothing is sealed while
//! sequencing is frozen or fenced (`Sequencer::stopped`).
//! A start appends no `mac` before an entry of its own, so the log's last seq stays as its writer left it: a follower's
//! copy may end there in a segment it listed, as a handover's predecessor's own log does, and a listed segment takes no
//! entry after it but a command. Nor is a seal due there: a handover's log and a takeover's cut end at a checkpoint
//! and a promotion's cut at a seal, and only commands past the last of either wait for one.

mod hold;
#[cfg(test)]
mod hold_tests;
mod signer;
#[cfg(test)]
mod start_tests;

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
    /// An entry has been appended since the last `mac`, or since the sequencer started.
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
    /// The stamp of the first command logged after `sealed`'s.
    after_sealed: Option<Millis>,
    /// When the last clean seal was appended, on the sequencer's clock (`hold::CLEAN_INTERVAL`).
    last_clean_at: Option<std::time::Instant>,
    /// What the log takes while a clean seal is signed (`hold`).
    hold: Option<hold::Hold>,
    /// The interval between seals (`SEAL_INTERVAL`), which a test may shorten.
    interval: Duration,
    /// The interval between clean seals under flow (`hold::CLEAN_INTERVAL`), which a test may shorten.
    clean_interval: Duration,
    /// How long checkpoints waited on their seals, for the wait benchmark.
    #[cfg(test)]
    pub(super) checkpoint_waits: Vec<Duration>,
    /// How long each hold stood, for the wait benchmark.
    #[cfg(test)]
    pub(super) hold_waits: Vec<Duration>,
}

impl Journal {
    /// The journal of a sequencer whose log's last seal by this key names `previous`, and whose last command, when
    /// the log ends on one, is `last`, starting the `pq-seal` thread. `sealed` is where a log head stands, and
    /// `after_sealed` the stamp of the first command after it.
    /// Error cases:
    /// - the thread cannot start
    pub(super) fn recovered(
        key: &EnclaveKey,
        previous: Option<u64>,
        last: Option<Sealable>,
        (sealed, after_sealed): (Option<Sealable>, Option<Millis>),
    ) -> anyhow::Result<Self> {
        Ok(Self {
            key: Some(key.journal_mac_key()),
            signer: Some(signer::Signer::start().context("starting the pq-seal thread")?),
            // The start's first `mac` follows its first entry and covers, through the seal link, what its recovery
            // verified, a handover's tail included: one before it would stand where a follower's copy may end in a
            // segment it listed, as the predecessor's own log does.
            unmacced: false,
            last,
            previous,
            asked_at: None,
            asked: VecDeque::new(),
            segment: None,
            sealed,
            after_sealed,
            last_clean_at: None,
            hold: None,
            interval: SEAL_INTERVAL,
            clean_interval: hold::CLEAN_INTERVAL,
            #[cfg(test)]
            checkpoint_waits: Vec::new(),
            #[cfg(test)]
            hold_waits: Vec::new(),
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

    /// Whether a clean seal is being signed and the log's entries after its command are held (`hold`).
    pub(super) fn holding(&self) -> bool {
        self.hold.is_some()
    }

    /// Whether the hold holds a command (`hold::Hold::holds_command`).
    pub(super) fn holds_command(&self) -> bool {
        self.hold.as_ref().is_some_and(hold::Hold::holds_command)
    }

    /// The stamps of the first and last commands logged after the one a head stands at (`sealed`), if any.
    pub(super) fn past(&self) -> Option<(Millis, Millis)> {
        Some((self.after_sealed?, self.last?.ts))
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

    /// Seals at every batch's end that a seal is due at, for a test's log of many seals.
    #[cfg(test)]
    pub(crate) fn seal_every_batch(&mut self) {
        self.journal.interval = Duration::ZERO;
    }

    /// Holds a clean seal into place at every batch's end of the loop, for a benchmark of what a price waits behind
    /// one (`hold`).
    #[cfg(test)]
    pub(crate) fn hold_every_batch(&mut self) {
        self.journal.clean_interval = Duration::ZERO;
    }

    /// Notes the command just logged, at `seq` with seal link `link`, cumulative prefix `prefix` and stamp `ts`.
    pub(super) fn journal_command(&mut self, seq: u64, link: B256, prefix: B256, ts: Millis) {
        self.journal.last = Some(Sealable { seq, link, prefix, ts });
        self.journal.unmacced = true;
        if self.journal.after_sealed.is_none() && self.journal.sealed.is_some_and(|sealed| seq > sealed.seq) {
            self.journal.after_sealed = Some(ts);
        }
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
    /// batch with a `mac` when it wrote an entry. With `may_hold`, a clean seal due (`hold`) is asked for over the
    /// batch's last command and what the log takes after it is held. Whether the batch's own entries are held, by a
    /// hold that stood before its end and still does.
    /// Error cases:
    /// - a seal failed to sign, or the log cannot be written
    pub(super) fn journal_batch_end(&mut self, may_hold: bool) -> anyhow::Result<bool> {
        let held = self.journal.holding();
        self.take_seals()?;
        let clean = may_hold && self.clean_due();
        if clean || self.seal_due() {
            self.ask_seal()?;
        }
        self.append_mac()?;
        let held = held && self.journal.holding();
        if clean {
            self.start_hold();
        }
        Ok(held)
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
        let left = journal.asked_at.map_or(Duration::ZERO, |at| journal.interval.saturating_sub(since(at)));
        idle.then(|| TokioInstant::now() + left)
    }

    /// Asks for the seal over the last command, which a checkpoint over it needs, before the checkpoint waits for a
    /// member's confirmation of its seq: a member confirms only a sealed seq. Nothing while sequencing has stopped.
    /// Error cases:
    /// - the thread has ended
    pub(super) fn seal_before_confirmation(&mut self) -> anyhow::Result<()> {
        self.settle_hold()?;
        if self.stopped() { Ok(()) } else { self.ask_checkpoint_seal().map(drop) }
    }

    /// The state root after `seq`, the last command, with the seal over it appended first, and a `mac` after the seal:
    /// the seal signs while the root is computed, and both go before the checkpoint entry. `None`, writing nothing,
    /// when the command needs a seal and sequencing has stopped.
    /// Error cases:
    /// - the root cannot be computed, a seal failed to sign, or the log cannot be written
    pub(super) fn sealed_root(&mut self, seq: u64) -> anyhow::Result<Option<[u8; 32]>> {
        self.settle_hold()?;
        if !self.ask_checkpoint_seal()? {
            return Ok(None);
        }
        let root = self.checkpoint_root(seq)?.0;
        self.seal_checkpoint(seq)?;
        self.append_mac()?;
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

    /// Seals the log's last command and appends every seal asked for, waiting for them. A drain or stop calls it before
    /// it ends the log, so nothing the log acknowledged stays covered by ECDSA alone. The sequencer also calls it right
    /// after the genesis's house capital credit, so the log holds a seal over the credit before any later command
    /// (`Sequencer::sequence_queued`).
    /// Error cases:
    /// - a seal failed to sign, or the thread ended, or the log cannot be written
    pub(super) fn seal_log_end(&mut self) -> anyhow::Result<()> {
        self.settle_hold()?;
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
        // A thread that ended, as on a panic, with a seal asked for stops the sequencer at once: the commands after
        // its last seal would otherwise be acknowledged under ECDSA alone until the next checkpoint's wait.
        let ended = self.journal.signer.as_ref().is_some_and(signer::Signer::ended);
        ensure!(!(ended && !self.journal.asked.is_empty()), "the pq-seal thread ended with a seal asked for");
        Ok(())
    }

    /// Whether the next seal is due: a command no seal covers waits, none is being signed, and the interval since the
    /// last one was asked for has passed.
    fn seal_due(&self) -> bool {
        let journal = &self.journal;
        journal.signer.is_some()
            && journal.asked.is_empty()
            && journal.uncovered()
            && journal.asked_at.is_none_or(|at| self.clock.instant().saturating_duration_since(at) >= journal.interval)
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

    /// Appends `seal`, the oldest asked for, after this signer's `signer` entry when the open segment lacks it. A seal
    /// over the genesis credit with no command after it closes genesis (`GenesisProgress::sealed`).
    /// Error cases:
    /// - the log cannot be written
    fn append_seal(&mut self, seal: PqSeal) -> anyhow::Result<()> {
        let asked = self.journal.asked.pop_front().context("a seal arrived that was never asked for")?;
        ensure!(asked.seq == seal.seq, "the pq-seal thread returned seq {} for seq {}", seal.seq, asked.seq);
        let segment = self.log.open_segment();
        if self.journal.segment != segment {
            self.record_direct(LogEntry::Signer(SignerKey::of(seal.signer, self.key.pq_public_key())))?;
            self.journal.segment = segment;
        }
        let seq = seal.seq;
        self.record_direct(LogEntry::Pq(seal))?;
        self.progress.genesis.sealed(seq);
        // A head stands only where a seal follows its command with no command between, so a promotion that goes
        // on from it keeps every run end sealed (`Cover::clean`): a held seal, which the held entries follow, or one
        // over the last command.
        let hold = self.journal.hold.take();
        let released = hold.as_ref().is_some_and(|hold| hold.seq() == asked.seq);
        if released || self.journal.last.is_some_and(|last| last.seq == asked.seq) {
            (self.journal.sealed, self.journal.after_sealed) = (Some(asked), None);
            self.journal.last_clean_at = Some(self.clock.instant());
        }
        match hold {
            Some(hold) if released => self.release_hold(hold),
            hold => {
                self.journal.hold = hold;
                Ok(())
            }
        }
    }

    /// Ends what has been appended with a `mac` over the link after it and the lines since the last, at the offset it
    /// takes, when an entry has been appended since the last. While a hold stands, the `mac` is held after the held
    /// lines, and made over them as the hold's release appends them.
    /// Error cases:
    /// - the log cannot be written
    fn append_mac(&mut self) -> anyhow::Result<()> {
        if self.journal.hold.as_ref().is_some_and(|hold| !hold.holds_command()) && self.journal.unmacced {
            self.settle_hold()?;
        }
        if self.journal.key.is_none() || !self.journal.unmacced {
            return Ok(());
        }
        let last = match &self.journal.hold {
            Some(hold) => hold.last(),
            None => self.log.last_offset().filter(|_| self.log.takes_non_command()),
        };
        let Some(at) = last.map(crate::log::Offset::next) else {
            return Ok(());
        };
        if self.journal.hold.is_some() {
            self.hold_mac(at, self.command_link)?;
        } else {
            let mac = self.mac_at(at, self.command_link)?;
            let offset = self.record(mac)?;
            ensure!(offset == at, "the journal MAC for {at} was appended at {offset}");
        }
        self.journal.unmacced = false;
        Ok(())
    }

    /// The `mac` entry at `at`, after an entry whose seal link is `link`, over the lines the log has taken since its
    /// last `mac` line or the start of its segment (`journal::lines`): every line the writer has appended, or its
    /// recovery read, since then. Those are unknown only when that read began in a segment whose predecessor this host
    /// lacks and met no `mac` line, as in a log from before the journal that the local window trimmed: the MAC is then
    /// made over none (`B256::ZERO`), binds its place and link alone, as every reader verifies it, and the next binds
    /// the lines from it.
    /// Error cases:
    /// - the sequencer writes no journal
    pub(super) fn mac_at(&self, at: crate::log::Offset, link: B256) -> anyhow::Result<LogEntry> {
        let key = self.journal.key.as_ref().context("a journal MAC with no journal key")?;
        let lines = self.log.lines().digest().unwrap_or(B256::ZERO);
        Ok(LogEntry::Mac(key.entry(CheckpointDomain { chain_id: self.chain_id, vault: self.vault }, at, link, lines)))
    }
}
