//! A batch's end: what it releases, taken as it ends, and its entries handed to the sync thread, at once or, while a
//! clean seal is signed, once the seal is appended before them (`journal::hold`).

use std::sync::Arc;
use std::time::Instant;

use super::{BATCH_CHARGE, Batch, Release};
use crate::benchmarks::BenchmarkSchedule;
use crate::history::marks::Report;
use crate::sequencer::checkpoints::publish::After;
use crate::sequencer::house::HouseState;
use crate::sequencer::{Sequencer, StreamBody};
use crate::stats::background::Job as StatsJob;

/// What a batch releases once its entries are durable, taken as it ends, but for its entries' sync and the log head
/// and stream messages that go with them.
pub(in crate::sequencer) struct Staged {
    batch: Batch,
    last_seq: Option<u64>,
    marks: Vec<Report>,
    house: Option<(Vec<tokio::sync::oneshot::Sender<HouseState>>, HouseState)>,
    schedule: Option<BenchmarkSchedule>,
    stats: Vec<StatsJob>,
    after: Vec<After>,
    roots: Vec<(u64, engine_core::eip712::B256)>,
}

impl Sequencer {
    /// Writes the batch's entries to the operating system and takes what it releases once they are durable, waiting
    /// first for a clean seal being signed. The entries go out in the next `finish` in line.
    /// Error cases:
    /// - the buffered write fails, or a file handle cannot be duplicated, or the held seal fails
    pub(in crate::sequencer) fn stage(&mut self, batch: Batch) -> anyhow::Result<Release> {
        self.settle_hold()?;
        self.journal_batch_end(false)?;
        let staged = self.staged(batch);
        self.release_staged(staged)
    }

    /// `stage`, at the end of a batch of the sequencer's loop: a clean seal may be due there, and while one is signed
    /// the batch is held, to be staged once the seal is appended (`journal::hold`), and `None` is returned.
    /// Error cases:
    /// - as `stage`
    pub(in crate::sequencer) fn stage_or_hold(&mut self, batch: Batch) -> anyhow::Result<Option<Release>> {
        let held = self.journal_batch_end(true)?;
        let staged = self.staged(batch);
        match held {
            true => match self.hold_batch(staged)? {
                Some(staged) => self.release_staged(staged).map(Some),
                None => Ok(None),
            },
            false => self.release_staged(staged).map(Some),
        }
    }

    /// What the batch ending now releases, but its sync.
    fn staged(&mut self, batch: Batch) -> Staged {
        let schedule =
            std::mem::take(&mut self.benchmark_schedule_dirty).then(|| BenchmarkSchedule::from_engine(&self.engine));
        Staged {
            batch,
            last_seq: self.engine.last_seq(),
            marks: self.marks.take_pending(),
            house: self.house.take_answer(&self.engine, self.progress.params_seq),
            schedule,
            stats: self.marks.stage_stats(),
            after: std::mem::take(&mut self.after_sync),
            roots: std::mem::take(&mut self.roots.releases),
        }
    }

    /// Hands what the log took since the last batch to the sync thread as `staged`'s entries, with the stream
    /// messages queued for them and the log head they make durable.
    /// Error cases:
    /// - the buffered write fails, or a file handle cannot be duplicated
    pub(in crate::sequencer) fn release_staged(&mut self, staged: Staged) -> anyhow::Result<Release> {
        let Staged { batch, last_seq, marks, house, schedule, stats, after, roots } = staged;
        if !batch.traces.is_empty() {
            let staged = Instant::now();
            batch.traces.iter().for_each(|trace| trace.staged(staged));
        }
        let withdrawals = self.outbox.iter().any(|msg| matches!(msg.body, StreamBody::Withdrawal(_)));
        let directory = withdrawals || !batch.syncs.is_empty() || !after.is_empty();
        let job = Arc::new(self.log.begin_sync(directory)?);
        let charge = job.appended_bytes() + BATCH_CHARGE;
        let head = self.released_head();
        Ok(Release {
            job,
            batch,
            last_seq,
            staged: tokio::time::Instant::now(),
            charge,
            head,
            history: head.map(|released| self.history_at(released.head)),
            outbox: std::mem::take(&mut self.outbox),
            marks,
            house,
            schedule,
            stats,
            after,
            roots,
        })
    }

    /// The log head a batch staged now makes durable, with the stamp of its command and of the commands past it: the
    /// last command a clean `pq` seal names, so a posted head, the liveness rule's tip and a member's confirmation all
    /// stand where the log is covered by ML-DSA and a promotion can go on from it, or `None` before the first. A
    /// sequencer that writes no journal, a release from before it, stands at its last command.
    pub(in crate::sequencer) fn released_head(&self) -> Option<crate::liveness::Released> {
        let stamp = |ts: engine_core::types::Millis| u64::try_from(ts).unwrap_or(0);
        if !self.journal.writes() {
            let head =
                crate::log_heads::Head { seq: self.engine.last_seq().unwrap_or(0), link: self.command_prefix.into() };
            return Some(crate::liveness::Released { head, stamp: stamp(self.engine.now()), past: None });
        }
        let sealed = self.journal.sealed()?;
        let past =
            self.journal.past().map(|(first, last)| crate::liveness::Past { first: stamp(first), last: stamp(last) });
        let head = crate::log_heads::Head { seq: sealed.seq, link: sealed.prefix };
        Some(crate::liveness::Released { head, stamp: stamp(sealed.ts), past })
    }

    /// The history a v2 answer or frame names at `head`: the epoch this key signs under and the assignment the engine
    /// names, after the batch being staged, under the release and generation the keys are sealed in, as a checkpoint
    /// signs them (`checkpoint_v3`). `head` may be earlier than the batch's last command, as a v2 log head's is: both
    /// name the assignment held as they are signed.
    pub(in crate::sequencer) fn history_at(&self, head: crate::log_heads::Head) -> engine_wire::Head {
        let keys = self.turn_release.zip(self.turn_sealing.as_ref().map(|sealing| sealing.generation()));
        let assignment = crate::log::Assignment::of(&self.engine, keys, None);
        let epoch = self.tip_seal_epoch.unwrap_or(self.signer_epoch);
        let (turn, position, seq, prefix) = (assignment.turn, assignment.position, head.seq, head.link.0);
        engine_wire::Head { epoch, turn, position, seq, prefix }
    }
}
