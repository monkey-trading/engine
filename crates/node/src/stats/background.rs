//! The scan of every account off the sequencer's thread. A worker thread holds a copy of the engine
//! and applies every command the sequencer applies, in order, so when the command that makes a
//! scan due has been applied there, the worker's engine is the sequencer's at that seq and the scan
//! reads exactly it. A member's replica keeps the worker in step the same way while it follows, so
//! the sequencer it starts takes the worker on and copies nothing. The sequencer pays one command
//! clone per command, and a scan request; nothing walks the accounts on its thread. The result is
//! installed by the next command or read that finds it, with the seq and time of the command it was
//! due at.
//!
//! The copy is also what the API's views read (`Reader`): it applies a batch's commands only once
//! the batch is durable in the log, and a read queues behind them, so a read sees every command
//! whose reply its caller has had and none that a crash could take back.
//!
//! The copy also encodes the engine for a checkpoint's recovery cache (`Job::Encode`), so the
//! sequencer never holds a price while a large state encodes. While an encode is queued or runs,
//! reads go to the sequencer instead, so no read, and no request admitted on one, waits behind it.
//!
//! The worker is as deterministic as replay: `Engine::apply` is its only mutator, and it is fed the
//! commands the log holds. If it stops, or its copy would differ, the record scans on the
//! sequencer's thread as it did before, and an alert says so.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context;
use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use engine_core::types::{AccountId, Millis};
use tracing::warn;

use crate::log::LogEntry;
use crate::sequencer::replay::Fold;
use crate::stats::snapshot::{self, Layout, Snapshot};

/// Commands the worker may lag behind by before the sequencer waits for it: far more than arrive
/// during one scan, so the wait is a bound on memory and not part of the normal path.
const QUEUE: usize = 100_000;

/// One step of the worker's queue, in the order the sequencer produced it.
pub(crate) enum Job {
    /// A command to apply, with its cumulative command prefix and its seal's signer when the sequencer logged
    /// it, for the fold.
    Apply(Box<Sequenced>, Option<Logged>),
    /// A withdrawal or checkpoint entry the sequencer logged, for the fold.
    Entry(Box<LogEntry>),
    /// The replay state after the commands and entries handed over so far, from which the fold goes on.
    Seed(Box<Fold>),
    /// Encodes the replay state the fold holds at the checkpoint after the command at `seq`, for a daily
    /// snapshot, and sends it, or why there is none, to `reply`.
    Carry {
        seq: u64,
        /// The prefix points the sequencer holds from the vault's finalized checkpoint, which the fold cannot know.
        points: Option<crate::log::points::CarriedPoints>,
        reply: SyncSender<Encoded>,
    },
    /// A scan of the state after the command at `seq`; `sampled` puts its books in the series, which a
    /// recovery's scan, made due by no command, leaves out.
    Scan {
        seq: u64,
        ts: Millis,
        layout: Layout,
        full: bool,
        sampled: bool,
    },
    Read(ReadJob),
    /// Encodes the copy for the recovery cache of the checkpoint after the command at `seq`, which
    /// was stamped `ts`, and sends the encoding, or why there is none, to `reply`.
    Encode {
        seq: u64,
        ts: Millis,
        reply: SyncSender<Encoded>,
    },
}

/// The engine's encoding at a checkpoint, or why the worker has none.
pub(crate) type Encoded = Result<String, String>;

/// A logged command's cumulative command prefix and its seal's signer.
pub(crate) type Logged = (B256, Option<AccountId>);

/// A read of the worker's copy of the engine.
pub(crate) type ReadJob = Box<dyn FnOnce(&Engine) + Send>;

/// A handle that queues reads behind the commands already handed to the worker.
#[derive(Clone)]
pub(crate) struct Reader {
    jobs: SyncSender<Job>,
    /// Commands handed over, shared with the worker's handle.
    sent: Arc<AtomicU64>,
    /// Encodes handed over that the worker has not finished, shared with it.
    encodes: Arc<AtomicUsize>,
    /// Held while a read checks `encodes` and queues, and while an encode is counted, so no read
    /// that found none pending is queued behind one.
    admission: Arc<Mutex<()>>,
    /// Called at the two points admission guards, for tests to hold a thread there.
    #[cfg(test)]
    pub(super) probe: Arc<Mutex<Option<Probe>>>,
}

/// Where admission is held that a test may stop at, and whether `admission` is held there.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    /// A read has seen `encodes` and not yet queued.
    Checked,
    /// An encode is counted and not yet queued.
    Counted,
    /// A command is queued, and its sender not yet returned.
    Queued,
}

#[cfg(test)]
pub(super) type Probe = Arc<dyn Fn(Point, bool) + Send + Sync>;

impl Reader {
    #[cfg(test)]
    fn reached(&self, point: Point) {
        let probe = self.probe.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(probe) = probe {
            // Taken before the probe runs, so a probe that holds its thread does not hold admission with it.
            let held = self.admission.try_lock().is_err();
            probe(point, held);
        }
    }

    /// Hands the worker a job, behind those already queued, waiting while its queue is full. A read
    /// the worker runs takes the record's lock, so the caller must not hold it. `false` once the
    /// worker has stopped.
    pub(super) fn send(&self, job: Job) -> bool {
        let (command, encode) = (matches!(job, Job::Apply(..)), matches!(job, Job::Encode { .. } | Job::Carry { .. }));
        // Counted before it is queued, and between reads, so no read queues behind it.
        if encode {
            let _admission = self.admission.lock().unwrap_or_else(PoisonError::into_inner);
            self.encodes.fetch_add(1, Ordering::AcqRel);
            #[cfg(test)]
            self.reached(Point::Counted);
        }
        // A command is counted before it is queued too, so the worker, which counts it once applied, is never
        // ahead of `sent`.
        self.sent.fetch_add(u64::from(command), Ordering::Relaxed);
        let sent = self.jobs.send(job).is_ok();
        #[cfg(test)]
        if command {
            self.reached(Point::Queued);
        }
        self.sent.fetch_sub(u64::from(command && !sent), Ordering::Relaxed);
        self.encodes.fetch_sub(usize::from(encode && !sent), Ordering::AcqRel);
        sent
    }

    /// Queues `read` to run on the worker's copy, after every command delivered so far. Hands it
    /// back when the worker has stopped, its queue is full, or an encode is queued or running, for
    /// the caller to run elsewhere.
    pub(crate) fn read(&self, read: ReadJob) -> Result<(), ReadJob> {
        // Held to the queueing, which never waits, so an encode counted after the check is queued
        // after this read.
        let _admission = self.admission.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = self.encodes.load(Ordering::Acquire);
        #[cfg(test)]
        self.reached(Point::Checked);
        if pending > 0 {
            return Err(read);
        }
        match self.jobs.try_send(Job::Read(read)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(Job::Read(read)) | TrySendError::Disconnected(Job::Read(read))) => Err(read),
            Err(_) => unreachable!("only a read was sent"),
        }
    }
}

pub(super) enum Done {
    /// A scan, and whether its books go in the series.
    Scan(Box<Snapshot>, bool),
    Failed(String),
}

/// The sequencer's end of the worker.
pub(super) struct Background {
    jobs: SyncSender<Job>,
    done: Receiver<Done>,
    /// Scans requested whose results are not yet taken.
    in_flight: usize,
    /// Commands handed over, and commands the worker has applied.
    sent: Arc<AtomicU64>,
    /// Encodes handed over that the worker has not finished, and the readers' admission to it.
    encodes: Arc<AtomicUsize>,
    admission: Arc<Mutex<()>>,
    #[cfg(test)]
    applied: Arc<AtomicU64>,
}

impl Background {
    /// Starts a worker over a copy of `engine`. The copy is encoded here and decoded on the worker's
    /// thread, so a node that recovers a large state does not wait for it.
    /// Error cases:
    /// - the engine cannot be encoded
    /// - the thread cannot start
    pub(super) fn start(engine: &Engine) -> anyhow::Result<Self> {
        let state = serde_json::to_vec(engine)?;
        let (jobs, work) = sync_channel(QUEUE);
        let (reply, done) = channel();
        let applied = Arc::new(AtomicU64::new(0));
        let encodes = Arc::new(AtomicUsize::new(0));
        let counters = (Arc::clone(&applied), Arc::clone(&encodes));
        std::thread::Builder::new()
            .name("stats-scan".into())
            .spawn(move || run(state, &work, &reply, (&counters.0, &counters.1)))?;
        Ok(Self {
            jobs,
            done,
            in_flight: 0,
            sent: Arc::default(),
            encodes,
            admission: Arc::default(),
            #[cfg(test)]
            applied,
        })
    }

    /// A handle for queueing jobs and reads.
    pub(super) fn reader(&self) -> Reader {
        Reader {
            jobs: self.jobs.clone(),
            sent: Arc::clone(&self.sent),
            encodes: Arc::clone(&self.encodes),
            admission: Arc::clone(&self.admission),
            #[cfg(test)]
            probe: Arc::default(),
        }
    }

    /// Commands handed over that the worker has not applied yet.
    #[cfg(test)]
    pub(super) fn behind(&self) -> u64 {
        // `applied` first: a command is counted in `sent` before it is queued, and the worker counts it in
        // `applied`, with release, only once it has received it, so a later `sent` is at least an earlier
        // `applied`. The subtraction saturates all the same, so a test reading the counts cannot panic.
        let applied = self.applied.load(Ordering::Acquire);
        self.sent.load(Ordering::Relaxed).saturating_sub(applied)
    }

    /// Scans requested whose results are not yet taken.
    pub(super) fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// The job that asks for a scan, full or light, of the state after the command at `seq`, to queue
    /// behind that command, its books sampled into the series if `sampled`. Every due scan is asked for,
    /// however many are still running, so what is sampled does not depend on how fast the worker is.
    pub(super) fn scan_job(&mut self, seq: u64, ts: Millis, layout: Layout, (full, sampled): (bool, bool)) -> Job {
        self.in_flight += 1;
        Job::Scan { seq, ts, layout, full, sampled }
    }

    /// The finished scan, if there is one, and whether its books go in the series. An `Err` says the
    /// worker is gone.
    pub(super) fn poll(&mut self) -> Result<Option<(Box<Snapshot>, bool)>, String> {
        match self.done.try_recv() {
            Ok(Done::Scan(snapshot, sampled)) => {
                self.in_flight -= 1;
                Ok(Some((snapshot, sampled)))
            }
            Ok(Done::Failed(reason)) => Err(reason),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("the worker thread ended".into()),
        }
    }

    /// Waits for the worker's next answer. For tests, which must not sleep to synchronise.
    #[cfg(test)]
    pub(super) fn wait(&mut self) -> Result<(Box<Snapshot>, bool), String> {
        match self.done.recv() {
            Ok(Done::Scan(snapshot, sampled)) => {
                self.in_flight -= 1;
                Ok((snapshot, sampled))
            }
            Ok(Done::Failed(reason)) => Err(reason),
            Err(_) => Err("the worker thread ended".into()),
        }
    }
}

/// The worker's loop over `work`, from the engine `state` encodes, counting each command it applies in
/// `applied` and each encode it finishes off `encodes`.
fn run(
    state: Vec<u8>,
    work: &Receiver<Job>,
    reply: &std::sync::mpsc::Sender<Done>,
    (applied, encodes): (&AtomicU64, &AtomicUsize),
) {
    let decoded = serde_json::from_slice(&state);
    // The encoding is as large as the engine; it is not kept for the life of the thread.
    drop(state);
    let mut engine: Engine = match decoded {
        Ok(engine) => engine,
        Err(error) => {
            let _ = reply.send(Done::Failed(format!("decoding the engine copy: {error}")));
            return;
        }
    };
    // The replay state folded beside the copy, once the sequencer seeds it.
    let mut fold: Option<Fold> = None;
    for job in work {
        match job {
            Job::Apply(sequenced, logged) => {
                let before = engine.protocol_version();
                let events = match engine.apply(&sequenced) {
                    Ok(events) => events,
                    Err(error) => {
                        let _ = reply.send(Done::Failed(format!("applying seq {}: {error}", sequenced.seq)));
                        return;
                    }
                };
                // The copy never computes a root, the only thing that drains the engine's record of
                // changed keys, so it is dropped here or it grows for the life of the process.
                engine.discard_changed_keys();
                applied.fetch_add(1, Ordering::Release);
                if let Some(folding) = fold.as_mut() {
                    let folded = logged
                        .context("a command came with no link")
                        .and_then(|logged| folding.command(&engine, &sequenced, &events, before, logged));
                    if let Err(error) = folded {
                        fold = None;
                        fold_stopped(&format!("seq {}: {error:#}", sequenced.seq));
                    }
                }
            }
            Job::Entry(entry) => {
                let folded = fold.as_mut().map_or(Ok(()), |folding| folding.entry(&entry));
                if let Err(error) = folded {
                    fold = None;
                    fold_stopped(&format!("{error:#}"));
                }
            }
            Job::Seed(seeded) => fold = Some(*seeded),
            Job::Carry { seq, points, reply: encoded } => {
                let carried = match &fold {
                    Some(folding) => folding.carried(seq).and_then(|carried| {
                        Ok(serde_json::to_string(&crate::sequencer::replay::Carried { points, ..carried })?)
                    }),
                    None => Err(anyhow::anyhow!("the stats worker folds no replay state")),
                };
                encodes.fetch_sub(1, Ordering::AcqRel);
                let _ = encoded.send(carried.map_err(|error| format!("{error:#}")));
            }
            Job::Read(read) => read(&engine),
            Job::Scan { seq, ts, layout, full, sampled } => {
                if engine.last_seq() != Some(seq) {
                    let reason = format!("the copy is at {:?}, not seq {seq}", engine.last_seq());
                    let _ = reply.send(Done::Failed(reason));
                    return;
                }
                let snapshot = snapshot::scan(&engine, seq, ts, layout, full);
                if reply.send(Done::Scan(Box::new(snapshot), sampled)).is_err() {
                    return;
                }
            }
            Job::Encode { seq, ts, reply: encoded } => {
                // A copy out of step with the checkpoint would encode another state: it stops, as a
                // scan's does, and the capture fails rather than wait.
                if (engine.last_seq(), engine.now()) != (Some(seq), ts) {
                    let reason = format!("the copy is at {:?}, not seq {seq} at {ts}", engine.last_seq());
                    encodes.fetch_sub(1, Ordering::AcqRel);
                    let _ = encoded.send(Err(reason.clone()));
                    let _ = reply.send(Done::Failed(reason));
                    return;
                }
                let encoding = serde_json::to_string(&engine).map_err(|error| format!("encoding the copy: {error}"));
                // Reads come back to the copy before the encoding is handed over.
                encodes.fetch_sub(1, Ordering::AcqRel);
                let _ = encoded.send(encoding);
            }
        }
    }
}

/// The warning for a fold that stopped: the node's daily snapshots carry no replay state from here, so they
/// fail until a restart seeds the fold again.
fn fold_stopped(reason: &str) {
    warn!(alert = "daily_snapshot_failed", "the stats worker stopped folding the replay state: {reason}");
}

/// The alert for a worker that stopped: the record scans on the sequencer's thread from here.
pub(super) fn stopped(reason: &str) {
    warn!(alert = "stats_scan_inline", "the background stats scan stopped, so scans run on the sequencer: {reason}");
}
