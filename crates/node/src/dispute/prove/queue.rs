//! The queue of proofs that a side's prover makes, and the backend that makes them.
//!
//! A proof of a disputed step takes tens of GiB of memory and many cores, for minutes or hours. A backend therefore
//! makes only a few proofs at a time, `at_once`. Games that reach their proof together each ask for their proof at
//! every poll. A proof that is not yet made waits its turn, and the proof whose window closes first is made first. Two
//! games of one challenge that narrow to the same step with the same lists state the same statement. The queue
//! therefore stores proofs by the statement's hash, and makes each proof once.
//!
//! The trading server's defender plays each game in a task of its own, and the watcher plays its games in turn within
//! a poll. The queue's state sits behind a lock, which no await holds, for the defender's tasks. Each proof runs in a
//! task of its own.
//!
//! # Deadlines
//!
//! A proof that several games share is ordered by the earliest proof window that is still open when the backend takes
//! its next proof. The queue reads that time as the chain's time at the latest ask plus the monotonic time since, so a
//! window that closed after the last ask orders nothing. A proof whose windows have all closed goes after every proof
//! with a window still open. It is still made, since a session opened before its window closed can take it. A proof's
//! time limit is the latest window, so that a proof one game no longer waits for still serves the others. The backend
//! reads the limit through a watch channel, so a game that asks later moves the limit of a proof already being made. A
//! proof is forgotten once no game can use it, after the end of its latest window and one session.
//!
//! # Failures
//!
//! A proof that fails is made again `RETRY` later. The queue reports the failure at every ask until a proof succeeds,
//! also while the retry waits or runs. The side's failure alert therefore pages once the failure has lasted for its
//! patience (`crate::dispute::alerts`). A task that ends without a result, as when it panics, counts as a failure.
//!
//! The queue holds proofs in memory only. After a restart, each game asks again, and the local backend reads back a
//! proof that it already made (`crate::dispute::prove::local`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use futures_util::future::BoxFuture;
use tokio::time::Instant;
use tracing::{Instrument, error, info, info_span};

use crate::dispute::chain::Reads;
use crate::dispute::prove::Step;
use crate::dispute::prove::parts::Proof;
use crate::dispute::prove::session::Run;

/// How long a failed proof waits before it is made again. A minute keeps a backend that fails at once from running in
/// a loop, and costs little of a proof window.
const RETRY: Duration = Duration::from_secs(60);

/// Each proof's run in a verifier for a program, by the statement's hash, the verifier and the program.
type Runs = Mutex<BTreeMap<(B256, Address, B256), Arc<Run>>>;

/// The time after which a proof gives up, which the queue moves while the proof is being made.
pub(crate) type Limit = tokio::sync::watch::Receiver<Instant>;

/// A prover's backend, which makes a step's proof.
pub(crate) trait Backend: Send + Sync {
    /// Returns the program hashes of the guests that the backend proves with. A release must record one of them.
    /// Error cases:
    /// - the backend cannot read a guest
    fn programs(&self) -> BoxFuture<'_, anyhow::Result<Vec<B256>>>;

    /// Proves `step` with the guest of `program`, and returns the proof cut into the verifier's parts. The proof gives
    /// up once the time that `limit` holds has passed, and `limit` may move while the proof is being made.
    /// Error cases:
    /// - the backend holds no guest of `program`
    /// - the proof fails, runs past its limit, or states another statement than the step's
    fn prove(&self, step: Arc<Step>, program: B256, limit: Limit) -> BoxFuture<'static, anyhow::Result<Proof>>;
}

/// What the queue says of a step's proof.
#[derive(Debug)]
pub(crate) enum Status {
    /// The proof waits for the backend.
    Waiting,
    /// The backend is making the proof.
    Proving,
    /// The proof is made.
    Ready(Arc<Proof>),
    /// An attempt failed for the reason given, and no attempt has succeeded since.
    Failed(String),
}

/// What a poll asks the queue for, which is a step's proof, the program to prove it with, and the game's times.
pub(crate) struct Ask<'a> {
    /// The hash of the step's statement, by which the queue stores the proof.
    pub hash: B256,
    pub step: &'a Arc<Step>,
    pub program: B256,
    /// When the game's proof window closes, in the chain's Unix seconds.
    pub deadline: u64,
    /// When the game stops needing the proof, in the chain's Unix seconds.
    pub keep_until: u64,
}

/// The queue of proofs, its backend, and the runs computed for its proofs.
pub(crate) struct Queue {
    backend: Arc<dyn Backend>,
    at_once: usize,
    jobs: Mutex<Jobs>,
    programs: tokio::sync::OnceCell<Vec<B256>>,
    runs: Runs,
}

/// The queue's proofs, by the statement's hash, and the order the waiting ones arrived in.
#[derive(Default)]
struct Jobs {
    jobs: BTreeMap<B256, Job>,
    /// The proofs contract's session that the side has started feeding, by the game and the statement's hash.
    feeding: BTreeMap<(u64, B256), U256>,
    /// The waiting proofs, by the order they arrived in.
    waiting: BTreeSet<(u64, B256)>,
    running: usize,
    arrived: u64,
    /// The latest chain's time that an ask gave, and the monotonic time of the latest ask.
    clock: Option<(u64, Instant)>,
}

/// One proof, and where it stands. Every time is in the chain's Unix seconds.
struct Job {
    step: Arc<Step>,
    program: B256,
    /// When the proof window of each game that asks closes. The earliest one still open orders the proof, and the
    /// latest limits the proof's time.
    deadlines: BTreeSet<u64>,
    keep_until: u64,
    /// The monotonic time after which the proof gives up, at the latest window, which each ask moves.
    limit: tokio::sync::watch::Sender<Instant>,
    /// The last attempt's failure, while no attempt has succeeded since.
    failure: Option<String>,
    state: State,
}

/// Where a proof stands.
enum State {
    Waiting {
        arrived: u64,
    },
    Proving,
    Ready(Arc<Proof>),
    /// The last attempt failed at `at`, and the next waits for `RETRY` to pass.
    Failed {
        at: Instant,
    },
}

impl Queue {
    /// Returns a queue that makes at most `at_once` proofs at a time with `backend`.
    pub(crate) fn new(backend: Arc<dyn Backend>, at_once: usize) -> Self {
        let at_once = at_once.max(1);
        Self { backend, at_once, jobs: Default::default(), programs: Default::default(), runs: Default::default() }
    }

    /// Returns the program hashes of the backend's guests, which the backend is asked for once.
    /// Error cases:
    /// - the backend cannot give them
    pub(crate) async fn programs(&self) -> anyhow::Result<&[B256]> {
        Ok(self.programs.get_or_try_init(|| self.backend.programs()).await?.as_slice())
    }

    /// Returns where the proof `ask` names stands, and asks for it if no game has. `now` is the chain's time. A proof
    /// that failed is made again once `RETRY` has passed, and reads as failed until an attempt succeeds.
    pub(crate) fn proof(self: &Arc<Self>, ask: Ask<'_>, now: u64) -> Status {
        let hash = ask.hash;
        {
            let mut jobs = self.jobs.lock().expect("the queue's lock");
            jobs.forget_before(now, &self.runs);
            jobs.ask(ask, now);
        }
        // The status is read once the queue has tried to start the proof, so a proof started by this ask reads as
        // being made.
        self.start();
        self.jobs.lock().expect("the queue's lock").status(hash)
    }

    /// Returns the proofs contract's session that the side has started feeding in `game` with the proof of the
    /// statement hashing to `hash`, if any.
    pub(crate) fn feeding(&self, game: u64, hash: B256) -> Option<U256> {
        self.jobs.lock().expect("the queue's lock").feeding.get(&(game, hash)).copied()
    }

    /// Records that the side feeds the proofs contract's session `session` in `game` with the proof of the statement
    /// hashing to `hash`. The record goes when the queue forgets the proof.
    pub(crate) fn feed(&self, game: u64, hash: B256, session: U256) {
        self.jobs.lock().expect("the queue's lock").feeding.insert((game, hash), session);
    }

    /// Returns the run of `proof`, whose statement hashes to `hash`, in the verifier at `verifier` for `program`. The
    /// run is computed once.
    /// Error cases:
    /// - as `Run::compute`
    pub(crate) async fn run(
        &self,
        hash: B256,
        verifier: Address,
        program: B256,
        proof: &Proof,
        reads: &impl Reads,
    ) -> anyhow::Result<Arc<Run>> {
        let key = (hash, verifier, program);
        if let Some(run) = self.runs.lock().expect("the runs' lock").get(&key) {
            return Ok(Arc::clone(run));
        }
        let run = Arc::new(Run::compute(reads, verifier, program, proof).await?);
        self.runs.lock().expect("the runs' lock").insert(key, Arc::clone(&run));
        Ok(run)
    }

    /// Starts the waiting proofs with the earliest open deadlines while fewer than `at_once` run, each in a task of its
    /// own. The proofs are taken under the lock and spawned after it is released. A task dropped at once, as while a
    /// runtime shuts down, reports its end through the lock. Outside a runtime, nothing starts, and the next ask starts
    /// the proofs.
    fn start(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let starting = {
            let mut jobs = self.jobs.lock().expect("the queue's lock");
            let mut starting = Vec::new();
            while jobs.running < self.at_once {
                let Some(hash) = jobs.take_next() else { break };
                let job = jobs.jobs.get_mut(&hash).expect("a waiting proof is a job");
                job.state = State::Proving;
                starting.push((hash, Arc::clone(&job.step), job.program, job.limit.subscribe()));
                jobs.running += 1;
            }
            starting
        };
        for (hash, step, program, limit) in starting {
            let (backend, finish) = (Arc::clone(&self.backend), Finish { queue: Arc::clone(self), hash, done: false });
            let span = info_span!("proof", id = %hash, program = %program);
            runtime.spawn(
                async move {
                    let within = limit.borrow().saturating_duration_since(Instant::now());
                    info!(within_s = within.as_secs(), "proving the step with the release's guest");
                    let began = Instant::now();
                    let result = backend.prove(step, program, limit).await;
                    match &result {
                        Ok(_) => info!(seconds = began.elapsed().as_secs(), "the step's proof is made"),
                        Err(e) => error!(seconds = began.elapsed().as_secs(), "the step's proof failed: {e:#}"),
                    }
                    finish.finish(result);
                }
                .instrument(span),
            );
        }
    }
}

impl Jobs {
    /// Records the ask that `ask` names, and asks for the proof if no game has, as `Queue::proof` describes.
    fn ask(&mut self, ask: Ask<'_>, now: u64) {
        let Ask { hash, step, program, deadline, keep_until } = ask;
        let latest = self.clock.map_or(now, |(seen, _)| seen.max(now));
        self.clock = Some((latest, Instant::now()));
        let Some(job) = self.jobs.get_mut(&hash) else {
            let state = self.wait(hash);
            let job = Job {
                step: Arc::clone(step),
                program,
                deadlines: BTreeSet::from([deadline]),
                keep_until,
                limit: tokio::sync::watch::Sender::new(limit_at(deadline, now)),
                failure: None,
                state,
            };
            self.jobs.insert(hash, job);
            return;
        };
        job.keep_until = job.keep_until.max(keep_until);
        job.deadlines.insert(deadline);
        let last = *job.deadlines.last().expect("a job holds its first deadline");
        // The chain's time and the monotonic clock can drift apart, so each ask reads the limit from the chain afresh.
        job.limit.send_replace(limit_at(last, now));
        let retry = matches!(job.state, State::Failed { at } if at.elapsed() >= RETRY);
        if retry {
            let state = self.wait(hash);
            self.jobs.get_mut(&hash).expect("the job asked for").state = state;
        }
    }

    /// Takes the waiting proof to start next, and returns its statement's hash. That is the proof whose earliest open
    /// deadline is earliest, then the proof that arrived first. A proof whose deadlines have all closed goes after every
    /// proof with one still open, by its latest deadline. The chain's time is read as the latest that an ask gave,
    /// plus the monotonic time since the latest ask.
    fn take_next(&mut self) -> Option<B256> {
        let now = self.clock.map_or(0, |(seen, at)| seen.saturating_add(at.elapsed().as_secs()));
        let order = |job: &Job| match job.deadlines.range(now.saturating_add(1)..).next() {
            Some(&open) => (false, open),
            None => (true, *job.deadlines.last().expect("a job holds its first deadline")),
        };
        let next = self.waiting.iter().min_by_key(|&&(arrived, hash)| (order(&self.jobs[&hash]), arrived)).copied()?;
        self.waiting.remove(&next);
        Some(next.1)
    }

    /// Returns where the proof of the statement hashing to `hash` stands. A proof that failed reads as failed until an
    /// attempt succeeds. A proof that another ask forgot in the meantime reads as waiting, and the next ask asks again.
    fn status(&self, hash: B256) -> Status {
        let Some(job) = self.jobs.get(&hash) else { return Status::Waiting };
        match (&job.state, &job.failure) {
            (State::Ready(proof), _) => Status::Ready(Arc::clone(proof)),
            (_, Some(failure)) => Status::Failed(failure.clone()),
            (State::Waiting { .. }, None) => Status::Waiting,
            (State::Proving | State::Failed { .. }, None) => Status::Proving,
        }
    }

    /// Puts the proof of the statement hashing to `hash` among the waiting proofs, after those that arrived before it,
    /// and returns its waiting state.
    fn wait(&mut self, hash: B256) -> State {
        let arrived = self.arrived;
        self.arrived += 1;
        self.waiting.insert((arrived, hash));
        State::Waiting { arrived }
    }

    /// Forgets every proof that no game needs at the chain's time `now`, with its runs. A proof being made stays, since
    /// its task still reports to it.
    fn forget_before(&mut self, now: u64, runs: &Runs) {
        let stale: Vec<B256> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.keep_until < now && !matches!(job.state, State::Proving))
            .map(|(hash, _)| *hash)
            .collect();
        for hash in stale {
            if let Some(Job { state: State::Waiting { arrived }, .. }) = self.jobs.remove(&hash) {
                self.waiting.remove(&(arrived, hash));
            }
            runs.lock().expect("the runs' lock").retain(|(of, _, _), _| *of != hash);
            self.feeding.retain(|(_, of), _| *of != hash);
        }
    }
}

/// Returns the monotonic time at which the proof window closing at `deadline` closes, read from the chain's time
/// `now`.
fn limit_at(deadline: u64, now: u64) -> Instant {
    Instant::now() + Duration::from_secs(deadline.saturating_sub(now))
}

/// Reports a proof's end to the queue, and starts the next. A task that ends without a result, as when it panics,
/// reports a failure as it drops, so that its proof is made again instead of waiting for ever.
struct Finish {
    queue: Arc<Queue>,
    hash: B256,
    done: bool,
}

impl Finish {
    /// Records `result` as the proof's.
    fn finish(mut self, result: anyhow::Result<Proof>) {
        self.done = true;
        self.record(result.map_err(|e| format!("{e:#}")));
    }

    /// Records the proof's outcome, frees its place and starts the next.
    fn record(&self, outcome: Result<Proof, String>) {
        {
            let mut jobs = self.queue.jobs.lock().expect("the queue's lock");
            jobs.running -= 1;
            if let Some(job) = jobs.jobs.get_mut(&self.hash) {
                match outcome {
                    Ok(proof) => (job.state, job.failure) = (State::Ready(Arc::new(proof)), None),
                    Err(error) => (job.state, job.failure) = (State::Failed { at: Instant::now() }, Some(error)),
                }
            }
        }
        self.queue.start();
    }
}

impl Drop for Finish {
    fn drop(&mut self) {
        if !self.done {
            self.record(Err("the proof's task ended without a result".to_owned()));
        }
    }
}

#[cfg(test)]
mod tests;
