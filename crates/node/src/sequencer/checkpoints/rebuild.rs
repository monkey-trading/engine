//! Rebuilds the interval links a checkpoint chain lacks, off the sequencer's thread.
//!
//! A rebuild replays the log from the newest daily snapshot at or before its anchor that this node's key signed, or
//! from the log's first command when none stands there. The replay takes each link as it passes its boundary
//! (`replay::links`). It must reach the anchor's root, and, at the last command it was asked to read through, the
//! command prefix the sequencer holds there. That prefix chains every command, so the second check authenticates
//! every command the host's log gave the replay. The rebuild then signs each link over the one before it.
//!
//! The gate logs each link where it takes them, as a `link` entry, after the commands since its seq. A replay of the
//! log keeps each link's prefix, which the next checkpoint's points start from, and a recovery takes the links as
//! outstanding checkpoints, so a restart, a handover's tail and the archive hold them as they hold checkpoint entries.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use tracing::{error, info, warn};

use crate::checkpoints::Work;
use crate::log::{Checkpoint, CheckpointDomain, LinkEntry, LogEntry, Offset};
use crate::sequencer::replay::Replay;
use crate::sequencer::replay::links::LinkPlan;
use crate::tee::EnclaveKey;

/// What a rebuild reads and signs with.
pub(in crate::sequencer) struct Rebuild {
    /// The log's directory, which the sequencer goes on writing while the rebuild reads it.
    pub log: PathBuf,
    /// The daily snapshots' directory, when the node writes them.
    pub snapshots: Option<PathBuf>,
    pub domain: CheckpointDomain,
    pub key: Arc<EnclaveKey>,
    pub plan: LinkPlan,
    /// The sequencer's command prefix after the command at `plan.through`, which the replay must reach.
    pub prefix: B256,
}

impl Rebuild {
    /// Replays the log and returns the links of the plan, each signed over the one before it, oldest first. The
    /// sequencer may not have written the plan's last command to the log's file yet, nor all of the line holding it:
    /// a read that ends before it is read again from the last entry applied, for up to `LOG_WAIT`.
    /// Error cases:
    /// - an entry fails to replay, or the replay does not reach the anchor's root
    /// - the log does not reach the plan's last command within `LOG_WAIT`, or reaches another prefix there than the
    ///   sequencer's
    /// - the key fails to sign
    pub(in crate::sequencer) fn run(self) -> anyhow::Result<Vec<Work>> {
        let (mut replay, mut applied) = self.start();
        replay.taking_links(self.plan);
        let waited = std::time::Instant::now();
        while !replay.reached_through() {
            let (mut offset, mut failed) = (None, None);
            let read = crate::log::read_from(&self.log, applied.map_or(0, |at: Offset| at.seq), |entry| {
                offset = Some(crate::log::offset_of(offset, &entry)?);
                // A replay from a snapshot, or one read again, goes on after the last entry it applied.
                if applied.is_some_and(|applied| offset <= Some(applied)) {
                    return Ok(());
                }
                if let Err(e) = replay.apply(&entry) {
                    failed = Some(e);
                    return Err(crate::log::Stop.into());
                }
                applied = offset;
                if replay.reached_through() { Err(crate::log::Stop.into()) } else { Ok(()) }
            });
            if let Some(e) = failed {
                return Err(e.context("replaying the log for the missing interval links"));
            }
            if replay.reached_through() {
                break;
            }
            ensure!(
                waited.elapsed() < LOG_WAIT,
                "the log does not reach seq {} within {LOG_WAIT:?}: {:?}",
                self.plan.through,
                read.err()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let reached = replay.through_prefix();
        ensure!(
            reached == Some(self.prefix),
            "the log replays to prefix {reached:?} at seq {}, not the sequencer's {}",
            self.plan.through,
            self.prefix
        );
        ensure!(replay.links_taken(), "the log ends before the last interval link");
        replay.take_links().into_iter().map(|link| self.sign(link)).collect()
    }

    /// The replay the rebuild starts from, and the offset of the snapshot's checkpoint entry it goes on after: the newest
    /// daily snapshot at or before the anchor that this node's key signed, or the log's first command. The replay pins
    /// no signer, as a log a promotion moved to another key holds checkpoints of both: the anchor's root and the
    /// sequencer's prefix authenticate what it reads (`run`).
    fn start(&self) -> (Replay, Option<Offset>) {
        let empty = || Replay::with_trust(Some(self.domain), None);
        let Some(dir) = &self.snapshots else { return (empty(), None) };
        let listed = crate::daily_snapshots::list(dir).unwrap_or_default();
        for (offset, path) in listed.iter().rev().filter(|(offset, _)| offset.seq <= self.plan.anchor.seq) {
            let opened = crate::daily_snapshots::open_signed(path, self.domain, self.key.pair()).and_then(|signed| {
                let crate::daily_snapshots::DailySnapshot { checkpoint, engine, carried, .. } = signed.snapshot;
                let carried = carried.context("the daily snapshot carries no replay state")?;
                empty().resume(engine, carried, checkpoint, *offset)
            });
            match opened {
                Ok(replay) => return (replay, Some(*offset)),
                Err(e) => {
                    warn!(snapshot = %path.display(), "a daily snapshot cannot start the interval links' rebuild: {e:#}")
                }
            }
        }
        (empty(), None)
    }

    /// Signs `link` with the rebuild's key over its parent, and puts the signed checkpoint in its work.
    /// Error cases:
    /// - the key fails to sign
    fn sign(&self, link: crate::sequencer::replay::links::TakenLink) -> anyhow::Result<Work> {
        let crate::sequencer::replay::links::TakenLink { seq, root, parent, v3, mut work } = link;
        let (signature, pq_signature) = self.key.sign_checkpoint_v3(self.domain, seq, &root, parent, &v3)?.fields();
        work.checkpoint = Checkpoint {
            parent: Some(parent),
            seq,
            root: format!("0x{}", hex::encode(root)),
            signature,
            pq_signature,
            signer: self.key.address_hex(),
            domain: Some(self.domain),
            deferred_withdrawals: true,
            v3: Some(v3),
        };
        Ok(work)
    }
}

/// The gate's interval links while they are rebuilt: the directories a rebuild reads, and its stage.
#[derive(Default)]
pub(crate) struct Links {
    /// The log's directory and the daily snapshots', which a rebuild reads.
    pub paths: Option<(PathBuf, Option<PathBuf>)>,
    /// A rebuild running on a thread of its own, which gives its links here.
    running: Option<std::sync::mpsc::Receiver<anyhow::Result<Vec<Work>>>>,
    /// When the last rebuild failed, after which the next waits `RETRY_AFTER`.
    failed_at: Option<std::time::Instant>,
}

/// How long a rebuild waits for the log's file to hold the command it reads through.
const LOG_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long after a failed rebuild the next starts.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

impl crate::sequencer::Sequencer {
    /// Whether the checkpoint at `seq` waits for the interval links its chain lacks. It waits when it would pass the
    /// store's cap over the gate's parent and over the fallback chain's tip, as after a crash between a boundary's
    /// command and its checkpoint entry. The first such attempt starts the links' rebuild from the gate's parent, and
    /// pages Warning `interval_links_rebuilding`. A later attempt takes the rebuild's links and logs
    /// them (`log_links`). A rebuild that fails pages Critical `interval_links_rebuild_failed`, and the next starts a
    /// minute later.
    /// Error cases:
    /// - the rebuild's thread cannot be started, or its links cannot be logged (`log_links`)
    pub(super) fn waits_for_links(&mut self, seq: u64) -> anyhow::Result<bool> {
        let Some(gate) = &mut self.gate else { return Ok(false) };
        let Some(max) = gate.max_interval else { return Ok(false) };
        if let Some(results) = &gate.links.running {
            let links = match results.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(true),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err(anyhow::anyhow!("the interval links' rebuild stopped"))
                }
                Ok(links) => links,
            };
            gate.links.running = None;
            match links {
                Ok(links) => self.log_links(links)?,
                Err(e) => {
                    error!(alert = "interval_links_rebuild_failed", "the missing interval links: {e:#}");
                    gate.links.failed_at = Some(self.clock.instant());
                }
            }
            return Ok(true);
        }
        let over =
            |parent: crate::log::CheckpointParent| parent.interval_to(seq).is_some_and(|interval| interval > max);
        if !(over(gate.parent) && over(gate.chains.tip())) {
            return Ok(false);
        }
        let Some((log, snapshots)) = gate.links.paths.clone() else { return Ok(false) };
        // A rebuild that failed is tried again a while later, not at every attempt.
        let now = self.clock.instant();
        if gate.links.failed_at.is_some_and(|failed| now.saturating_duration_since(failed) < RETRY_AFTER) {
            return Ok(true);
        }
        // The links extend the main chain, which goes on from the parent once the store takes it. One the store refuses
        // moves the main chain onto the fallback chain, past the cap too, and the links are rebuilt from there.
        let anchor = gate.parent;
        let keys = self.turn_release.zip(self.turn_sealing.as_ref().map(|sealing| sealing.generation()));
        let sealed = self.sealed_keys.as_ref().map(|store| (B256::from(store.release().id()), store.generation()));
        let plan = LinkPlan { anchor, max, through: seq, epoch: self.signer_epoch, keys, sealed };
        let domain = CheckpointDomain { chain_id: self.chain_id, vault: self.vault };
        let rebuild =
            Rebuild { log, snapshots, domain, key: self.key.clone(), plan, prefix: B256::from(self.command_prefix) };
        let (send, results) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("interval-links".into())
            .spawn(move || {
                let _ = send.send(rebuild.run());
            })
            .context("starting the interval links' rebuild")?;
        warn!(
            alert = "interval_links_rebuilding",
            "the checkpoint at seq {seq} would pass the store's cap of {max} commands: rebuilding the missing links \
             from seq {}",
            anchor.seq
        );
        gate.links.running = Some(results);
        Ok(true)
    }

    /// Logs `links`, each over the one before it, the first over the gate's parent, and hands each to the worker once
    /// the log is durable. Each one's prefix is kept, for the points of the checkpoint after it. The main chain then
    /// stands on the last, which the next checkpoint is signed over at once (`marker_due`), as it covers the approvals
    /// the links prove none of.
    /// Error cases:
    /// - a link is not a v3 checkpoint, or its root is not hex
    /// - the log cannot be written, or the registry is poisoned (`publish_link`)
    fn log_links(&mut self, links: Vec<Work>) -> anyhow::Result<()> {
        let Some(last) = links.last() else { return Ok(()) };
        let last = super::chains::as_parent(&last.checkpoint)?;
        let signed =
            links.iter().map(|work| super::chains::as_parent(&work.checkpoint)).collect::<anyhow::Result<Vec<_>>>()?;
        info!(links = links.len(), last = last.seq, "the missing interval links are rebuilt and logged");
        for work in links {
            let v3 = work.checkpoint.v3.as_ref().context("a rebuilt link is not a v3 checkpoint")?;
            self.points.keep(work.checkpoint.seq, v3.prefix);
            self.record(LogEntry::Link(LinkEntry(work.clone())))?;
            self.snapshot_work.push(work.clone());
            self.publish_link(work)?;
        }
        let gate = self.gate.as_mut().context("checkpoint gate is absent")?;
        let max = gate.max_interval.unwrap_or(0);
        for link in signed {
            gate.chains.extend_main(gate.parent, link, max);
            gate.parent = link;
        }
        debug_assert_eq!(gate.parent, last);
        gate.chains.marker_due = true;
        info!(
            alert_resolved = "interval_links_rebuilding",
            "the rebuilt interval links are logged through seq {}: the next checkpoint is signed over it", last.seq
        );
        info!(alert_resolved = "interval_links_rebuild_failed", "the missing interval links are rebuilt");
        Ok(())
    }
}
