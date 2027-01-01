//! Rebuilds the interval links a checkpoint chain lacks, off the sequencer's thread.
//!
//! A rebuild replays the log from the newest daily snapshot at or before its anchor whose signer's checkpoints the log
//! holds, or from the log's first command when none stands there. The replay takes each link as it passes its boundary
//! (`replay::links`). It must reach the anchor's root. At the last command it was asked to read through, it must reach
//! the command prefix the sequencer holds there. It then reads on to the log's end, and the gate holds the last command
//! it read to the sequencer's retained prefix there. A prefix chains every command, so these checks authenticate every
//! command the host's log gave the replay. The rebuild then signs each link over the one before it.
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
    /// What the gate holds a checkpoint to near the input proof's allowed lag, which each link is held to.
    pub inputs: crate::sequencer::InputHold,
    /// The pairs whose daily snapshots a rebuild may start from: each key whose checkpoints the log holds, with the
    /// ML-DSA key the log's seals adopted for it, and this node's own.
    pub signers: std::collections::BTreeMap<engine_core::types::AccountId, crate::tee::SignerPair>,
    /// The sequencer's command prefix after the command at `plan.through`, which the replay must reach.
    pub prefix: B256,
}

impl Rebuild {
    /// Replays the log and returns the links of the plan, each signed over the one before it, oldest first.
    ///
    /// The sequencer may not have written the plan's last command to the log's file yet, nor all of the line holding
    /// it. A read that ends before that command is read again from the last entry applied, for up to `LOG_WAIT`.
    ///
    /// The sequencer goes on while the rebuild runs. The links must reach within a cap of its tip, or the next
    /// checkpoint passes the cap again. So the replay then reads on to the log's end, taking a link at every boundary it
    /// passes. It stops once a read takes fewer than `CAUGHT_UP` commands. The gate holds the last command read to the
    /// sequencer's own prefix there.
    /// Error cases:
    /// - an entry fails to replay, or the replay does not reach the anchor's root
    /// - the log does not reach the plan's last command within `LOG_WAIT`, or reaches another prefix there than the
    ///   sequencer's
    /// - the key fails to sign
    pub(in crate::sequencer) fn run(self) -> anyhow::Result<Vec<Rebuilt>> {
        let (mut replay, mut applied) = self.start();
        // The vault's deposits a link leaves uncounted are bounded by the live state's receipts when the gate takes
        // the links (`deposits_held`), as an earlier state holds none it had not scanned yet.
        let scanned = crate::custody::ScanTime::fixed(u64::MAX);
        let inputs = crate::sequencer::InputHold { scanned, ..self.inputs.clone() };
        replay.taking_links(self.plan, inputs, self.signers.keys().copied().collect());
        let waited = std::time::Instant::now();
        while !replay.reached_through() {
            let read = self.read_on(&mut replay, &mut applied, true)?;
            if replay.reached_through() {
                break;
            }
            ensure!(
                waited.elapsed() < LOG_WAIT,
                "the log does not reach seq {} within {LOG_WAIT:?}: {:?}",
                self.plan.through,
                read.1.err()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        for _ in 0..READS_ON {
            if self.read_on(&mut replay, &mut applied, false)?.0 < CAUGHT_UP {
                break;
            }
        }
        let reached = replay.through_prefix();
        ensure!(
            reached == Some(self.prefix),
            "the log replays to prefix {reached:?} at seq {}, not the sequencer's {}",
            self.plan.through,
            self.prefix
        );
        ensure!(replay.links_taken(), "the log ends before the last interval link");
        let (links, last) = replay.take_links();
        let end = last.map(|last| (last.seq, last.prefix));
        let count_through = last.and_then(|last| last.vault_count);
        let signed = links.into_iter().map(|link| {
            let (vault, chain) = (link.vault, link.chain.clone());
            Ok(Rebuilt { link: LinkEntry::sign(self.sign(link)?, &self.key)?, vault, chain, count_through, end })
        });
        signed.collect()
    }

    /// Reads the log from after `applied`, the last entry `replay` applied, to its end, or with `to_through` to the
    /// plan's last command, applying each entry. Returns how many commands it applied and how the read ended: at a line
    /// a crash or the writer cut short, as at the end of the file being written, or at its end.
    /// Error cases:
    /// - an entry fails to replay
    fn read_on(
        &self,
        replay: &mut Replay,
        applied: &mut Option<Offset>,
        to_through: bool,
    ) -> anyhow::Result<(u64, anyhow::Result<()>)> {
        let (mut offset, mut failed, mut commands) = (None, None, 0);
        let read = crate::log::read_from(&self.log, applied.map_or(0, |at: Offset| at.seq), |entry| {
            offset = Some(crate::log::offset_of(offset, &entry)?);
            // A replay from a snapshot, or one read again, goes on after the last entry it applied.
            if applied.is_some_and(|applied| offset <= Some(applied)) {
                return Ok(());
            }
            commands += u64::from(matches!(entry, LogEntry::Command(_)));
            if let Err(e) = replay.apply(&entry) {
                failed = Some(e);
                return Err(crate::log::Stop.into());
            }
            *applied = offset;
            if to_through && replay.reached_through() { Err(crate::log::Stop.into()) } else { Ok(()) }
        });
        match failed {
            Some(e) => Err(e.context("replaying the log for the missing interval links")),
            None => Ok((commands, read)),
        }
    }

    /// The replay the rebuild starts from, and the offset of the snapshot's checkpoint entry it goes on after.
    ///
    /// The replay starts from the newest daily snapshot at or before the anchor that one of `signers` signed. Both of
    /// its signatures must verify under the pair held for that signer. A snapshot at the anchor's own seq must hold
    /// the anchor's root. With no such snapshot, the replay starts at the log's first command. The replay pins no
    /// signer, as a log a promotion moved to another key holds checkpoints of both. The anchor's root and the
    /// sequencer's prefix authenticate what it reads (`run`).
    fn start(&self) -> (Replay, Option<Offset>) {
        let empty = || Replay::with_trust(Some(self.domain), None);
        let Some(dir) = &self.snapshots else { return (empty(), None) };
        let listed = crate::daily_snapshots::list(dir).unwrap_or_else(|e| {
            warn!(dir = %dir.display(), "the daily snapshots cannot be listed for the interval links' rebuild: {e:#}");
            Vec::new()
        });
        for (offset, path) in listed.iter().rev().filter(|(offset, _)| offset.seq <= self.plan.anchor.seq) {
            let opened =
                self.signer_of(path).and_then(|pair| crate::daily_snapshots::open_signed(path, self.domain, pair));
            let opened = opened.and_then(|signed| {
                let crate::daily_snapshots::DailySnapshot { checkpoint, engine, carried, .. } = signed.snapshot;
                let carried = carried.context("the daily snapshot carries no replay state")?;
                // A replay from a snapshot at the anchor passes no command there, so the snapshot holds the root check.
                let anchor = self.plan.anchor;
                ensure!(
                    checkpoint.seq != anchor.seq || checkpoint.root.parse::<B256>()? == anchor.root,
                    "the daily snapshot at the anchor's seq {} holds another root than the anchor's",
                    anchor.seq
                );
                empty().resume(engine, carried, checkpoint, *offset)
            });
            match opened {
                Ok(replay) => {
                    info!(seq = offset.seq, "the interval links' rebuild goes on from the daily snapshot there");
                    return (replay, Some(*offset));
                }
                Err(e) => {
                    warn!(snapshot = %path.display(), "a daily snapshot cannot start the interval links' rebuild: {e:#}")
                }
            }
        }
        (empty(), None)
    }

    /// The pair the daily snapshot at `path` must be signed by: the one `signers` holds for its checkpoint's signer.
    /// Error cases:
    /// - the snapshot cannot be read, or `signers` holds no pair for its checkpoint's signer
    fn signer_of(&self, path: &std::path::Path) -> anyhow::Result<crate::tee::SignerPair> {
        let covering = crate::daily_snapshots::covering(path)?;
        let address: engine_core::types::AccountId = covering.checkpoint.signer.parse()?;
        self.signers.get(&address).copied().with_context(|| format!("no ML-DSA key is held for its signer {address}"))
    }

    /// Signs `link` with the rebuild's key over its parent, and puts the signed checkpoint in its work.
    /// Error cases:
    /// - the key fails to sign
    fn sign(&self, link: crate::sequencer::replay::links::TakenLink) -> anyhow::Result<Work> {
        let crate::sequencer::replay::links::TakenLink { seq, root, parent, v3, mut work, vault: _, chain: _ } = link;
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

/// A link the rebuild signed, with what the replay saw of the vault's deposits it leaves uncounted
/// (`TakenLink::vault`), and the vault's input counter's count after the last command the replay read.
pub(in crate::sequencer) struct Rebuilt {
    pub link: LinkEntry,
    pub vault: Option<crate::sequencer::replay::links::Uncounted>,
    /// What the replay saw of the other counted contracts' events the link leaves uncounted.
    pub chain: Vec<crate::sequencer::replay::links::ChainUncounted>,
    pub count_through: Option<u64>,
    /// The last command the rebuild read, its seq and the command prefix after it, which the gate holds to its own.
    pub end: Option<(u64, B256)>,
}

impl Rebuilt {
    /// Whether the frontier covered, after the last command the rebuild read, the first deposit the link leaves
    /// uncounted. Neither the replay nor the live state then holds the deposit's emission time.
    pub(in crate::sequencer) fn covered_after_read(&self, engine: &engine_core::Engine) -> bool {
        let Some(vault) = self.vault else { return false };
        let live = engine.input_counters().and_then(|counters| counters.vault).map(|counter| counter.count);
        live.is_some_and(|live| live > vault.count) && self.count_through.is_none_or(|read| read <= vault.count)
    }
}

/// The gate's interval links while they are rebuilt: the directories a rebuild reads, and its stage.
#[derive(Default)]
pub(crate) struct Links {
    /// The log's directory and the daily snapshots', which a rebuild reads.
    pub paths: Option<(PathBuf, Option<PathBuf>)>,
    /// A rebuild running on a thread of its own, the parent and signer epoch it was planned over, and where it gives
    /// its links.
    running: Option<Running>,
    /// Links rebuilt over the gate's parent, waiting for a member to confirm the last one's seq (`links_admitted`), and
    /// the signer epoch they sign.
    ready: Vec<LinkEntry>,
    ready_epoch: u64,
    /// When the last rebuild failed, after which the next waits `RETRY_AFTER`, and how many failed in a row.
    failed_at: Option<std::time::Instant>,
    /// How many rebuilds in a row have failed, which sets the wait before the next.
    failures: u32,
    /// Whether Warning `interval_links_rebuilding` is raised.
    raised: bool,
}

impl Links {
    /// Whether a rebuild runs.
    #[cfg(test)]
    pub(crate) fn rebuilding(&self) -> bool {
        self.running.is_some()
    }
}

/// A rebuild on its thread.
struct Running {
    anchor: crate::log::CheckpointParent,
    epoch: u64,
    results: std::sync::mpsc::Receiver<anyhow::Result<Vec<Rebuilt>>>,
}

/// How long a rebuild waits for the log's file to hold the command it reads through.
const LOG_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long after a failed rebuild the next starts: a minute, doubled for each further failure in a row.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// The longest wait between failed rebuilds, an hour. A boundary the gate's checks hold fails every rebuild alike, and
/// each rebuild replays up to a day of log beside the sequencer.
const RETRY_MOST: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// How many reads on to the log's end a rebuild makes past the plan's last command, sixteen. Each read takes what the
/// sequencer wrote while the one before ran, so each is shorter than the one before. Sixteen reads cover a rebuild
/// sixteen times longer than the sequencer takes to write what the first read takes.
const READS_ON: usize = 16;

/// The fewest commands a read on takes for another to follow, a thousand. Fewer leave the links a thousand commands or
/// so short of the tip, well within a cap.
const CAUGHT_UP: u64 = 1_000;

impl crate::sequencer::Sequencer {
    /// Whether the checkpoint at `seq` waits for the interval links its chain lacks. It waits when it would pass the
    /// store's cap over the gate's parent and over the fallback chain's tip, as after a crash between a boundary's
    /// command and its checkpoint entry. The first such attempt starts the links' rebuild from the gate's parent, and
    /// pages Warning `interval_links_rebuilding`. A later attempt takes the rebuild's links. It drops them if the
    /// gate's parent or the signer epoch has moved since the rebuild started. Otherwise it logs them once the liveness
    /// rule admits their seqs (`log_links`). A rebuild that fails pages Critical `interval_links_rebuild_failed`. The
    /// next starts a minute later, and each further failure in a row doubles the wait, up to an hour. Once no wait is
    /// due, the alerts raised resolve.
    /// Error cases:
    /// - the rebuild's thread cannot be started, or its links cannot be logged (`log_links`)
    pub(super) fn waits_for_links(&mut self, seq: u64) -> anyhow::Result<bool> {
        let Some(gate) = &mut self.gate else { return Ok(false) };
        let Some(max) = gate.max_interval else { return Ok(false) };
        if let Some(running) = &gate.links.running {
            let links = match running.results.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(true),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err(anyhow::anyhow!("the interval links' rebuild stopped"))
                }
                Ok(links) => links,
            };
            let (anchor, epoch) = (running.anchor, running.epoch);
            gate.links.running = None;
            // The next attempt reads the log again, through the command that covered the deposit.
            if let Ok(links) = &links
                && links.iter().any(|rebuilt| rebuilt.covered_after_read(&self.engine))
            {
                info!(anchor = anchor.seq, "a deposit a rebuilt link leaves uncounted was finalized after the rebuild");
                return Ok(true);
            }
            // The commands the rebuild read past the plan's last one must be the sequencer's own. The prefix after the
            // last it read chains every one, and must be the one the sequencer retains there.
            let prefixes = &self.prefixes;
            let links = links.and_then(|links| {
                if let Some((seq, prefix)) = links.first().and_then(|rebuilt| rebuilt.end) {
                    let held = prefixes.prefix_at(seq);
                    ensure!(
                        held.is_none_or(|held| held == prefix),
                        "the log replays to prefix {prefix} at seq {seq}, not the sequencer's {held:?}"
                    );
                }
                Ok(links)
            });
            if let Ok(links) = &links
                && let Some((seq, _)) = links.first().and_then(|rebuilt| rebuilt.end)
                && prefixes.prefix_at(seq).is_none()
            {
                info!(
                    seq,
                    "the rebuild read to a command whose prefix the sequencer no longer retains: rebuilding again"
                );
                return Ok(true);
            }
            // A deposit the live state holds that a link's state left uncounted for longer than the allowed lag would let a
            // proof strike the link, as it would a checkpoint the gate holds for its inputs.
            let links = links.and_then(|links| {
                for rebuilt in &links {
                    let why = deposits_held(&self.engine, &self.inputs, rebuilt)
                        .or_else(|| chain_held(super::frontier_secs(&self.engine), &self.inputs, rebuilt));
                    if let Some(why) = why {
                        anyhow::bail!(
                            "the link at seq {} would sign input counters a proof could strike: {why}",
                            rebuilt.link.work.checkpoint.seq
                        );
                    }
                }
                Ok(links.into_iter().map(|rebuilt| rebuilt.link).collect::<Vec<_>>())
            });
            match links {
                // A parent the worker superseded, or a new signer epoch, while the rebuild ran leaves its links on no
                // chain the store takes: the next attempt plans again from where the gate stands.
                Ok(_) if gate.parent != anchor || self.signer_epoch != epoch => {
                    info!(anchor = anchor.seq, "the rebuilt interval links no longer extend the gate's parent");
                    return Ok(true);
                }
                Ok(links) => (gate.links.ready, gate.links.ready_epoch) = (links, epoch),
                Err(e) => {
                    error!(alert = "interval_links_rebuild_failed", "the missing interval links: {e:#}");
                    gate.links.failed_at = Some(self.clock.instant());
                    gate.links.failures = gate.links.failures.saturating_add(1);
                    return Ok(true);
                }
            }
        }
        if let Some(last) = gate.links.ready.last().map(|link| link.work.checkpoint.seq) {
            let parent = gate.links.ready.first().and_then(|link| link.work.checkpoint.parent);
            if parent != Some(gate.parent) || gate.links.ready_epoch != self.signer_epoch {
                gate.links.ready.clear();
                return Ok(true);
            }
            if self.links_admitted(last) {
                let ready = std::mem::take(&mut self.gate.as_mut().expect("checked above").links.ready);
                self.log_links(ready)?;
            }
            return Ok(true);
        }
        let over =
            |parent: crate::log::CheckpointParent| parent.interval_to(seq).is_some_and(|interval| interval > max);
        if !(over(gate.parent) && over(gate.chains.tip())) {
            gate.links.failures = 0;
            if gate.links.failed_at.take().is_some() {
                info!(alert_resolved = "interval_links_rebuild_failed", "no checkpoint waits for interval links");
            }
            if std::mem::take(&mut gate.links.raised) {
                info!(alert_resolved = "interval_links_rebuilding", "no checkpoint waits for interval links");
            }
            return Ok(false);
        }
        let Some((log, snapshots)) = gate.links.paths.clone() else { return Ok(false) };
        // A rebuild that failed is tried again a while later, not at every attempt, and later each time it fails again:
        // a boundary the gate's checks hold fails every rebuild alike.
        let now = self.clock.instant();
        let doubled = RETRY_AFTER.saturating_mul(1 << gate.links.failures.saturating_sub(1).min(6));
        let wait = doubled.min(RETRY_MOST);
        if gate.links.failed_at.is_some_and(|failed| now.saturating_duration_since(failed) < wait) {
            return Ok(true);
        }
        // The links extend the main chain, which goes on from the parent once the store takes it. One the store refuses
        // moves the main chain onto the fallback chain, past the cap too, and the links are rebuilt from there.
        let anchor = gate.parent;
        let keys = self.turn_release.zip(self.turn_sealing.as_ref().map(|sealing| sealing.generation()));
        let sealed = self.sealed_keys.as_ref().map(|store| (B256::from(store.release().id()), store.generation()));
        let assignment = crate::log::Assignment::of(&self.engine, keys, sealed);
        let epoch = self.signer_epoch;
        let plan = LinkPlan { anchor, max, through: seq, epoch, assignment };
        let domain = CheckpointDomain { chain_id: self.chain_id, vault: self.vault };
        let prefix = B256::from(self.command_prefix);
        let (key, inputs) = (self.key.clone(), self.inputs.clone());
        let signers = self.snapshot_pairs();
        let rebuild = Rebuild { log, snapshots, domain, key, plan, inputs, signers, prefix };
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
        let gate = self.gate.as_mut().expect("checked above");
        gate.links.running = Some(Running { anchor, epoch, results });
        gate.links.raised = true;
        Ok(true)
    }

    /// The pairs a rebuild may start from a daily snapshot of: this node's own, and each other key whose checkpoints the
    /// log holds with the ML-DSA key the log's seals adopted for it.
    fn snapshot_pairs(&self) -> std::collections::BTreeMap<engine_core::types::AccountId, crate::tee::SignerPair> {
        let adopted = self.signer_pq_keys.iter().filter(|(signer, _)| self.snapshot_signers.contains(signer));
        let mut pairs: std::collections::BTreeMap<_, _> = adopted
            .map(|(signer, key)| {
                (*signer, crate::tee::SignerPair { address: *signer, pq_key_id: B256::from(key.key_id()) })
            })
            .collect();
        let own = self.key.pair();
        pairs.insert(own.address, own);
        pairs
    }

    /// Whether the liveness rule admits a checkpoint at `seq`, as it admits each signed checkpoint
    /// (`checkpoint_waits_for`): a member confirmed it, the start check passed and no fence holds; one not confirmed
    /// is asked for. With no log heads, any.
    fn links_admitted(&self, seq: u64) -> bool {
        let Some(publisher) = &self.log_heads else { return true };
        let gate = &publisher.gate;
        let admitted = gate.confirmed() >= seq && gate.signs() && gate.start_checked();
        if !admitted && gate.signs() {
            gate.want(seq);
        }
        admitted
    }

    /// Logs `links`, each over the one before it, the first over the gate's parent, and hands each to the worker once
    /// the log is durable. Each one's prefix is kept, for the points of the checkpoint after it. The main chain then
    /// stands on the last, which the next checkpoint is signed over at once (`marker_due`), as it covers the approvals
    /// the links prove none of.
    /// Error cases:
    /// - a link is not a v3 checkpoint, or its root is not hex
    /// - the log cannot be written, or the registry is poisoned (`publish_link`)
    fn log_links(&mut self, links: Vec<LinkEntry>) -> anyhow::Result<()> {
        let Some(last) = links.last() else { return Ok(()) };
        let last = super::chains::as_parent(&last.work.checkpoint)?;
        let signed = links.iter().map(|link| super::chains::as_parent(&link.work.checkpoint));
        let signed = signed.collect::<anyhow::Result<Vec<_>>>()?;
        info!(links = links.len(), last = last.seq, "the missing interval links are rebuilt and logged");
        for link in links {
            let v3 = link.work.checkpoint.v3.as_ref().context("a rebuilt link is not a v3 checkpoint")?;
            self.points.keep(link.work.checkpoint.seq, v3.prefix);
            let work = link.work.clone();
            self.record(LogEntry::Link(link))?;
            self.snapshot_work.push(work.clone());
            self.publish_link(work)?;
        }
        let gate = self.gate.as_mut().context("checkpoint gate is absent")?;
        let max = gate.max_interval.unwrap_or(0);
        for link in signed {
            gate.chains.extend_main(gate.parent, link, max);
            gate.parent = link;
        }
        gate.chains.marker_due = true;
        (gate.links.raised, gate.links.failures) = (false, 0);
        info!(
            alert_resolved = "interval_links_rebuilding",
            "the rebuilt interval links are logged through seq {}: the next checkpoint is signed over it", last.seq
        );
        info!(alert_resolved = "interval_links_rebuild_failed", "the missing interval links are rebuilt");
        Ok(())
    }
}

/// Why a proof could strike `rebuilt` for the vault's deposits, if it could. Three things bound the emission times of
/// the deposits its state left uncounted:
/// - the receipts at deposit ids from the link's vault count up that the replay saw after the link's seq
/// - the same receipts in the live `engine`
/// - the block time the deposit scan has read through now, after which every receipt it has not recorded was emitted
///
/// One emitted more than the allowed lag, less `INPUT_LAG_MARGIN`, before the link's stamp holds the link, as the gate
/// holds a checkpoint for its inputs (`checkpoints::inputs`). The caller has ruled out a receipt the frontier covered
/// after the replay's last command (`Rebuilt::covered_after_read`).
pub(in crate::sequencer) fn deposits_held(
    engine: &engine_core::Engine,
    inputs: &crate::sequencer::InputHold,
    rebuilt: &Rebuilt,
) -> Option<String> {
    let (vault, lag) = (rebuilt.vault?, inputs.lag?);
    let stamp = rebuilt.link.work.checkpoint.v3.as_ref().map_or(0, |v3| v3.stamp / 1_000);
    let scanned = inputs.scanned.read().unwrap_or_default();
    let live = engine.oldest_deposit_from(vault.count);
    let since = [vault.oldest, live, Some(scanned)].into_iter().flatten().min().unwrap_or(scanned);
    let held_from = since.saturating_add(lag.as_secs()).saturating_sub(super::inputs::INPUT_LAG_MARGIN.as_secs());
    (held_from < stamp).then(|| {
        format!("a deposit from {since} s is uncounted at its state, and the allowed lag runs out before its stamp {stamp} s")
    })
}

/// Why a proof could strike `rebuilt` for the events of the contracts other than the vault, if it could. The first
/// event a link leaves out of each counted contract was emitted at the time of the mirrored command after the link
/// that names it, or else after `frontier`, the time in seconds of the live completed staking frontier, before which
/// every event is consumed. One emitted more than the allowed lag, less `INPUT_LAG_MARGIN`, before the link's stamp
/// holds the link, as the gate holds a checkpoint (`checkpoints::inputs`). A link whose state stands still under a
/// lagging watcher, with no event emitted, is therefore held only while the watcher lags.
pub(in crate::sequencer) fn chain_held(
    frontier: u64,
    inputs: &crate::sequencer::InputHold,
    rebuilt: &Rebuilt,
) -> Option<String> {
    let lag = inputs.lag?;
    if rebuilt.chain.is_empty() {
        return None;
    }
    let stamp = rebuilt.link.work.checkpoint.v3.as_ref().map_or(0, |v3| v3.stamp / 1_000);
    let since = rebuilt.chain.iter().filter_map(|chain| chain.oldest).chain([frontier]).min()?;
    let held_from = since.saturating_add(lag.as_secs()).saturating_sub(super::inputs::INPUT_LAG_MARGIN.as_secs());
    (held_from < stamp).then(|| {
        format!(
            "an event from {since} s is uncounted at its state, and the allowed lag runs out before its stamp {stamp} s"
        )
    })
}

#[cfg(test)]
mod tests;
