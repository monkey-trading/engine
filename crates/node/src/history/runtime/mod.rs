//! This module runs the history owner, the blocking task that changes the authenticated index while the node runs.
//! Before the owner starts, the node's start trims the index or rebuilds it (`history::startup`).
//!
//! A supervisor runs the owner. The owner applies history updates, checkpoint sealing and verified repair one at a
//! time, so none of them overlaps another. Each pass of the owner's loop is a turn. In a turn, the owner receives up
//! to `history::QUEUE` inputs, 1,024. It then indexes the turn's commands in updates of at most `INDEX_BATCH`
//! commands. When a waiting capture's checkpoint arrives during the turn, the owner indexes the commands before it
//! at once.
//!
//! A capture holds what the sequencer collects at a checkpoint for a recovery cache, such as the engine's encoded
//! state. The owner completes a capture into a recovery cache, paired with the history indexed at the capture's
//! checkpoint. A turn that receives a full `history::QUEUE` of inputs shows that the owner's input runs ahead of it.
//! The owner then pairs a waiting capture with the history indexed by the end of that turn instead. A capture
//! therefore never waits for a backlog. A capture can also be dropped instead of completed, as `Actor::seal`
//! describes.
//!
//! This module does not prove or store history. `history::authenticated` does that.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::spawn_blocking;
use tracing::{info, warn};

use crate::api::Feed;
use crate::authenticated::Store;
use crate::config::SnapshotSection;
use crate::history::authenticated::{Head, Index};
use crate::history::derived::{Deriver, Taken};
use crate::history::reader::{Generation, Published, Reader};
use crate::log::{CheckpointDomain, Offset};
use crate::sequencer::{StreamBody, StreamMsg};
use crate::snapshot::head::StoreId;
use crate::snapshot::lifecycle::Lifecycle;
use crate::snapshot::{
    pins::Pins,
    sealing::{Capture, Endpoint, WriteAlert},
};
use crate::tee::EnclaveKey;

mod capture;
mod heads;
#[cfg(test)]
mod inspect;
mod stop;

#[cfg(test)]
pub(crate) use inspect::TestState;

/// The number of commands indexed, 1,024, after which the owner signs a head and collects retired versions again.
///
/// The signing interval counts from the last head that the owner certified in this process. The collection
/// interval counts from the last collection in this process that went idle or stopped moving the root. A collection
/// that is still progressing stays due. The first turn after a start in which the index holds any command, even a
/// turn that indexes nothing new, therefore signs a head and collects at once. The owner also signs heads at captured
/// checkpoints, after a collection moves the root, at a drain, after a repair and at shutdown.
///
/// Signing a head and collecting each cost several fsyncs, so they run at this interval rather than on every
/// turn. The owner checks whether a signed head is due only once a turn, and a failed signing leaves it due. A
/// crash can therefore re-index more than this many commands from the log.
const CERTIFY_COMMANDS: u64 = 1024;

/// The largest number of collection calls in one run of `maintain`, 32. Each call consumes up to `MAX_UPDATES`
/// whole receipts. A collection still progressing after this many calls continues in a later run. Tests use two, so
/// that a small backlog spans turns.
const MAX_COLLECTION_TURNS: usize = if cfg!(test) { 2 } else { 32 };

/// The largest number of commands in one update of a turn's commands, 512. Each update ends in one synced commit, so
/// an owner behind the log catches up faster with larger updates. The owner checks for a requested stop before it
/// removes each batch of these commands from its buffer.
pub(crate) const INDEX_BATCH: usize = 512;

pub(crate) enum Input {
    Entry(Arc<StreamMsg>),
    Repair,
    Drain(oneshot::Sender<()>),
    Stop,
    #[cfg(test)]
    Inspect(oneshot::Sender<TestState>),
    /// An input at which the owner waits until the sender sends or is dropped. Tests use it to let the owner's input
    /// run ahead of it.
    #[cfg(test)]
    Pause(std::sync::mpsc::Receiver<()>),
}

/// A handle that asks the history owner to stop at its next check, never in the middle of a transaction. The owner
/// checks between two inputs and between two updates, so it can stop part way through a turn. A repair's rebuild
/// also checks, and a stop there makes the repair fail with an error. The commands that the owner has not indexed are
/// indexed from the log after the next start.
#[derive(Clone)]
pub(crate) struct Stopper {
    input: mpsc::Sender<Input>,
    stopped: Arc<AtomicBool>,
}

/// A complete generation of the index, with its store and the store's id. The node's start resumes one from the
/// store at a head, or builds one from the log. A repair's rebuild function builds one from the verified log.
pub(crate) struct Replacement {
    pub id: StoreId,
    pub store: Store,
    pub index: Index,
}

pub(crate) type Rebuild = Box<dyn FnMut(&Head, &AtomicBool) -> Result<Replacement> + Send>;

pub(crate) struct Config {
    pub snapshots: SnapshotSection,
    pub domain: CheckpointDomain,
    pub key: Arc<EnclaveKey>,
    pub lifecycle: Arc<Lifecycle>,
    pub catalog_store: StoreId,
}

/// The history owner and the task that forwards its input. The node owns the forwarder. The forwarder's blocking
/// child, the `Actor`, owns every change to the history and every certificate while the `Actor` runs.
pub(crate) struct Runtime {
    actor: Actor,
    reader: Reader,
    input: mpsc::Sender<Input>,
    received: mpsc::Receiver<Input>,
    repair: mpsc::Receiver<StoreId>,
    stopped: Arc<AtomicBool>,
    endpoint: Endpoint,
    resume_at: Offset,
}

struct Actor {
    current: Replacement,
    generation: Arc<Generation>,
    published: watch::Sender<Option<Arc<Published>>>,
    ready: watch::Sender<bool>,
    ready_at: Option<u64>,
    cfg: SnapshotSection,
    domain: CheckpointDomain,
    key: Arc<EnclaveKey>,
    pins: Pins,
    /// The sequencer's next capture. The sequencer hands it over before it publishes the checkpoint at which the
    /// capture is taken.
    seals: mpsc::Receiver<Box<Capture>>,
    pending: Option<Box<Capture>>,
    /// Whether a `snapshot_write_failed` episode may be open. The sealing endpoint shares this value.
    write_alert: WriteAlert,
    /// The commands received this turn with their derived rows, not yet indexed. `index_commands` indexes them in
    /// updates of at most `INDEX_BATCH` commands.
    commands: Vec<Taken>,
    /// How many log entries this owner has received. The sealing endpoint shares the count, so a test can watch the
    /// owner's progress without joining its queue.
    #[cfg(test)]
    taken: Arc<std::sync::atomic::AtomicU64>,
    /// While set, the owner receives its input but indexes none of it, so a test can hold the index behind the log.
    /// The sealing endpoint shares this flag.
    #[cfg(test)]
    index_held: Arc<AtomicBool>,
    retained_catalog: BTreeMap<Offset, Arc<crate::log::catalog::LazyCatalogView>>,
    /// The last entry read, not counting journal entries. `complete_capture` completes a capture only when the
    /// capture's checkpoint is this entry. `complete_behind` completes a waiting capture before its checkpoint.
    last_entry: Option<Offset>,
    /// The last entry read, including journal entries. A test reads it to see how far the owner has read the log.
    #[cfg(test)]
    read_to: Option<Offset>,
    /// The checkpoint at `last_entry`, when the last entry read is a checkpoint.
    at_checkpoint: Option<crate::log::Checkpoint>,
    rebuild: Rebuild,
    stopped: Arc<AtomicBool>,
    lifecycle: Arc<Lifecycle>,
    last_certified: Option<crate::authenticated::Root>,
    /// The seq of the last command in the newest head that this process signed, or whose capture it stored. It is
    /// `None` after a start, whatever heads an earlier run signed.
    certified_seq: Option<u64>,
    /// The seq of the last command indexed when a collection last went idle or stopped moving the root, in this
    /// process. It is `None` after a start.
    collected_seq: Option<u64>,
    #[cfg(test)]
    inspections: Vec<oneshot::Sender<TestState>>,
}

impl Runtime {
    /// Returns the history owner for `current`. The node calls this only after it has authorized writes to disk and
    /// restored the caches' pins.
    /// Error cases:
    /// - a required proof of the head fails
    /// - the first publication cannot be built
    pub(crate) fn new(current: Replacement, pins: Pins, config: Config, rebuild: Rebuild) -> Result<Self> {
        let Config { snapshots: cfg, domain, key, lifecycle, catalog_store } = config;
        let (ready, ready_rx) = watch::channel(false);
        let generation = Generation::new(current.id);
        let head = current.index.head();
        let resume_at = head.resume_at();
        let initial = Published::new(current.store.clone(), head, generation.clone())?;
        let (published, published_rx) = watch::channel(Some(initial));
        let (input, received) = mpsc::channel(super::QUEUE);
        let (seal_tx, seals) = mpsc::channel(1);
        let (repair_tx, repair) = mpsc::channel(1);
        let reader = Reader::authenticated(ready_rx, published_rx, repair_tx);
        let endpoint = Endpoint::new(seal_tx, catalog_store, cfg.interval);
        #[cfg(test)]
        let endpoint = endpoint.inspecting(input.clone());
        let stopped = Arc::new(AtomicBool::new(false));
        Ok(Self {
            actor: Actor {
                current,
                generation,
                published,
                ready,
                ready_at: None,
                cfg,
                domain,
                key,
                pins,
                seals,
                pending: None,
                write_alert: endpoint.write_alert.clone(),
                commands: Vec::new(),
                #[cfg(test)]
                taken: endpoint.taken.clone(),
                #[cfg(test)]
                index_held: endpoint.index_held.clone(),
                retained_catalog: BTreeMap::new(),
                last_entry: None,
                #[cfg(test)]
                read_to: None,
                at_checkpoint: None,
                rebuild,
                stopped: stopped.clone(),
                lifecycle,
                last_certified: None,
                certified_seq: None,
                collected_seq: None,
                #[cfg(test)]
                inspections: Vec::new(),
            },
            reader,
            input,
            received,
            repair,
            endpoint,
            resume_at,
            stopped,
        })
    }

    /// Records `tip`, the last command in the log at startup, and holds readers until the index has indexed it. The
    /// entries at that seq that act as fences stay in the feed. When `tip` is `None`, or the index already holds it,
    /// readers are let in at once.
    pub(crate) fn catch_up_to(&mut self, tip: Option<u64>) {
        self.actor.ready_at =
            tip.filter(|tip| self.actor.current.index.head().last_seq().is_none_or(|held| held < *tip));
        self.actor.ready.send_replace(self.actor.ready_at.is_none());
    }

    pub(crate) fn resume_at(&self) -> Offset {
        self.resume_at
    }
    pub(crate) fn reader(&self) -> Reader {
        self.reader.clone()
    }
    pub(crate) fn endpoint(&self) -> Endpoint {
        self.endpoint.clone()
    }
    pub(crate) fn stopper(&self) -> Stopper {
        Stopper { input: self.input.clone(), stopped: self.stopped.clone() }
    }
    #[cfg(test)]
    pub(crate) fn is_ready(&self) -> bool {
        *self.actor.ready.borrow()
    }

    /// Forwards every log entry to the owner, including the checkpoints that act as fences. A stop wakes the owner
    /// with an explicit input. The owner receives each command's derived rows from `deriver`.
    /// Error cases:
    /// - the feed fails, as for `Feed::next`
    /// - the owner fails, which includes a repair that a requested stop cancels
    /// - the owner panics
    /// - the owner ends without a requested stop
    pub(crate) async fn run(self, mut feed: Feed, deriver: Deriver) -> Result<()> {
        let Self { actor, input, received, mut repair, stopped, .. } = self;
        let guard = stop::Stop { input: input.clone(), stopped: stopped.clone() };
        let deriver = deriver.stopped_by(stopped.clone());
        // In a test, the test's collector sees the blocking owner's alerts. In production, the owner logs to the
        // global subscriber.
        #[cfg(test)]
        let collector = tracing::dispatcher::get_default(Clone::clone);
        let mut written = spawn_blocking(move || {
            #[cfg(test)]
            let _collector = tracing::dispatcher::set_default(&collector);
            actor.run(received, deriver)
        });
        let forward = async {
            let mut repair_open = true;
            loop {
                tokio::select! {
                    signal = repair.recv(), if repair_open => {
                        match signal {
                            Some(_) => if input.send(Input::Repair).await.is_err() { break; },
                            None => repair_open = false,
                        }
                    }
                    next = feed.next() => {
                        let Some(message) = next? else { break };
                        if input.send(Input::Entry(message)).await.is_err() { break; }
                    }
                }
            }
            stop::drain(&input, &stopped).await
        };
        let outcome = tokio::select! {
            result = forward => result,
            result = &mut written => {
                result.context("authenticated history owner panicked")??;
                if stopped.load(Ordering::Acquire) {
                    return Ok(());
                }
                bail!("authenticated history owner stopped");
            }
        };
        drop(guard);
        written.await.context("authenticated history owner panicked")??;
        outcome
    }
}

impl Actor {
    /// Runs the owner's loop, which applies every change in turn. Before it returns at shutdown, it releases any
    /// optional capture still pending.
    /// Error cases:
    /// - a verified repair fails
    /// - indexing commands fails, as for `index_commands`
    /// - a command's derived rows cannot be found (`Deriver::rows`)
    fn run(mut self, mut input: mpsc::Receiver<Input>, mut deriver: Deriver) -> Result<()> {
        while !self.stopped.load(Ordering::Acquire) {
            let Some(first) = input.blocking_recv() else { break };
            self.take(first, &mut deriver)?;
            let mut taken = 1;
            while taken < super::QUEUE && !self.stopped.load(Ordering::Acquire) {
                let Ok(next) = input.try_recv() else { break };
                self.take(next, &mut deriver)?;
                taken += 1;
            }
            if self.stopped.load(Ordering::Acquire) {
                break;
            }
            self.index_commands()?;
            if taken == super::QUEUE {
                // A full turn shows that the input runs ahead of the owner. A capture waiting for its checkpoint
                // is therefore paired with the history indexed so far, rather than waiting for the backlog.
                self.complete_behind();
            }
            if self.certification_due() {
                self.certify_latest();
            }
            if self.collection_due() {
                self.maintain()?;
            }
            #[cfg(test)]
            self.reply_inspections();
        }
        self.pending.take();
        // A requested stop leaves the turn's commands to the next start. That start discards anything unsigned,
        // then indexes the commands from the log.
        if !self.stopped.load(Ordering::Acquire) {
            self.index_commands()?;
        }
        self.certify_latest();
        Ok(())
    }

    /// Handles `input`, after first handling any capture waiting in its slot. The capture comes first because the
    /// checkpoint it is taken at follows it in the input (`Slot::submit`).
    ///
    /// A repair signal only wakes the owner. The current generation's validity decides whether a repair is needed.
    /// Error cases:
    /// - a verified repair fails
    /// - indexing commands fails, as for `index_commands`
    /// - a command's derived rows cannot be found (`Deriver::rows`)
    fn take(&mut self, input: Input, deriver: &mut Deriver) -> Result<()> {
        if !self.generation.valid() {
            self.repair()?;
        }
        if let Ok(capture) = self.seals.try_recv() {
            self.seal(capture)?;
        }
        match input {
            Input::Entry(message) => self.entry(message, deriver)?,
            Input::Repair | Input::Stop => {}
            Input::Drain(done) => {
                self.index_commands()?;
                self.certify_latest();
                self.maintain()?;
                let _ = done.send(());
            }
            #[cfg(test)]
            Input::Inspect(done) => {
                self.inspections.push(done);
            }
            #[cfg(test)]
            Input::Pause(release) => {
                let _ = release.recv();
            }
        }
        Ok(())
    }

    /// Buffers a command, with its derived rows, for the turn's updates. When the entry reaches a pending capture's
    /// checkpoint, the buffered commands are indexed before the capture is completed. Unless a stop interrupts that
    /// indexing, the capture's history head is then the checkpoint's command.
    /// Error cases:
    /// - indexing the buffered commands fails, as for `index_commands`, which includes commands out of order
    /// - a command's derived rows cannot be found (`Deriver::rows`)
    fn entry(&mut self, message: Arc<StreamMsg>, deriver: &mut Deriver) -> Result<()> {
        #[cfg(test)]
        self.taken.fetch_add(1, Ordering::AcqRel);
        #[cfg(test)]
        {
            self.read_to = Some(message.offset);
        }
        if matches!(message.body, StreamBody::Pq(_) | StreamBody::Mac(_) | StreamBody::Signer(_)) {
            // A journal entry indexes nothing and moves no capture's fence. The MAC entry that ends a batch comes after
            // the checkpoint that a shutdown's capture pairs with.
            return Ok(());
        }
        if let StreamBody::Command(command) = &message.body {
            // A stop that ends a replay of the log leaves the command to the next start.
            let Some(taken) = deriver.taken(command)? else { return Ok(()) };
            self.commands.push(taken);
        }
        let at = message.offset;
        if self.pending.as_ref().is_some_and(|capture| capture.snapshot.offset <= at) {
            // A repair during indexing drops the pending capture, so the capture is removed from `pending` only
            // afterwards.
            self.index_commands()?;
        }
        self.at_checkpoint = match &message.body {
            StreamBody::Checkpoint(checkpoint) => Some(checkpoint.clone()),
            _ => None,
        };
        self.last_entry = Some(at);
        if let Some(capture) = self.pending.take_if(|capture| capture.snapshot.offset <= at) {
            let checkpoint = self.at_checkpoint.clone();
            self.complete_capture(capture, checkpoint.as_ref());
        }
        Ok(())
    }

    /// Indexes the buffered commands in updates of at most `INDEX_BATCH` commands, and publishes the resulting
    /// complete version. Before it removes each batch from the buffer, the owner checks for a requested stop.
    /// Error cases:
    /// - indexing fails for a reason that a fresh generation cannot fix
    /// - a repair fails
    /// - indexing a batch fails again after a repair
    fn index_commands(&mut self) -> Result<()> {
        #[cfg(test)]
        if self.index_held.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.commands.is_empty() {
            return Ok(());
        }
        let mut commands = std::mem::take(&mut self.commands);
        while !commands.is_empty() && !self.stopped.load(Ordering::Acquire) {
            let batch: Vec<_> = commands.drain(..commands.len().min(INDEX_BATCH)).collect();
            if let Err(error) = self.current.index.ingest_taken(&batch) {
                if !self.current.index.requires_rebuild() {
                    return Err(error);
                }
                self.damaged(&error);
                self.repair()?;
                self.current.index.ingest_taken(&batch)?;
            }
        }
        if let Err(error) = self.publish() {
            self.damaged(&error);
            self.repair()?;
        }
        Ok(())
    }

    /// Publishes the index's current complete version, which is immutable. A reader that holds a previous version
    /// keeps it.
    /// Error cases:
    /// - the generation is marked damaged
    /// - the storage, or the check of the fixed metadata, fails
    /// - the version cannot be leased
    fn publish(&mut self) -> Result<()> {
        let head = self.current.index.head();
        self.published.send_replace(Some(Published::new(
            self.current.store.clone(),
            head.clone(),
            self.generation.clone(),
        )?));
        if self.ready_at.is_none_or(|tip| head.last_seq().is_some_and(|held| held >= tip)) {
            self.ready_at = None;
            self.ready.send_replace(true);
        }
        Ok(())
    }

    /// Marks the generation damaged and withholds pages from then on, before any replacement is built from the
    /// public log.
    fn damaged(&self, error: &anyhow::Error) {
        self.generation.invalidate();
        self.ready.send_replace(false);
        warn!(alert = "history_index_damaged", "withholding pages until verified repair: {error:#}");
    }

    /// Builds a fresh generation from the log and publishes it in place of the damaged one. The repair changes no
    /// row in the damaged generation and takes no authority from it. Old readers keep the damaged generation's
    /// store alive. The repair drops a waiting capture, with no alert.
    /// Error cases:
    /// - building the fresh generation from the log fails, including when a requested stop cancels the rebuild
    /// - the fresh generation's command prefix or progress differs from the damaged generation's head
    /// - the pin on the fresh head's version cannot be taken
    /// - publishing the fresh generation fails
    fn repair(&mut self) -> Result<()> {
        self.ready.send_replace(false);
        self.pending.take();
        let expected = self.current.index.head();
        let replacement =
            (self.rebuild)(&expected, &self.stopped).context("rebuilding damaged authenticated history")?;
        ensure!(
            replacement.index.head().command_prefix == expected.command_prefix,
            "repair returned a different command prefix"
        );
        ensure!(
            replacement.index.head().last_seq() == expected.last_seq()
                && replacement.index.head().last_ts() == expected.last_ts()
                && replacement.index.head().retention_ms == expected.retention_ms,
            "repair returned different history progress"
        );
        let generation = Generation::new(replacement.id);
        let published = Published::new(replacement.store.clone(), replacement.index.head(), generation.clone())?;
        let mut pins = Pins::new(replacement.id, replacement.store.clone(), self.lifecycle.payloads());
        pins.protect(&replacement.index.head().root)?;
        self.current = replacement;
        self.generation = generation;
        self.pins = pins;
        self.last_certified = None;
        self.published.send_replace(Some(published));
        self.publish()?;
        self.certify_latest();
        info!(alert_resolved = "history_index_damaged", "verified history generation rebuilt");
        Ok(())
    }
}
