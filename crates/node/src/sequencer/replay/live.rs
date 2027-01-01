//! A replay kept live: a follower's replica applies every entry its copy takes, so a start from it
//! finishes the replay the recovery of the same log would have produced, without reading the log
//! again. It retains what that finish needs: each recent checkpoint's custody work, which anchors the
//! checkpoint gate at the vault's finalized checkpoint, and the latest commands' cumulative prefixes,
//! the evidence that the replica holds a posted log head or a predecessor's tip.

mod cover;
mod retained;
mod rooted;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::{AccountId, Millis};
use engine_wire::PqPublicKey;

use crate::checkpoints::Work;
use crate::history::derived::RowsStore;
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, LogWriter};
use crate::sequencer::replay::live::retained::Retained;
use crate::sequencer::replay::{Replay, ReplayedLog};
use crate::stats::Stats;

/// How many checkpoints' custody work a replica retains: the vault's finalized checkpoint must be
/// among them for a start from the replica, which otherwise recovers from the log on disk.
const RETAINED_CHECKPOINTS: usize = 4096;
/// How many of the latest commands' cumulative prefixes a replica retains.
pub(crate) const RETAINED_LINKS: usize = if cfg!(test) { 256 } else { 1 << 16 };

/// A command's cumulative command-prefix digest, its sequenced time, and the key that sealed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Link {
    pub seq: u64,
    pub link: B256,
    pub ts: Millis,
    pub sealer: Option<AccountId>,
}

/// A replay of a follower's copy that takes each entry the copy takes.
pub(crate) struct LiveReplay {
    replay: Replay,
    /// Each retained checkpoint's custody work, and the stamp of the command it covers, by seq.
    checkpoints: BTreeMap<u64, (Work, Millis)>,
    /// Whether every checkpoint since the log's start is retained.
    complete: bool,
    /// The latest commands' links, the pinned posted head, and the links and checkpoints kept past them.
    retained: Retained,
    /// Where a member's replica records each checkpoint it verifies, for its log check answers.
    checked: Option<crate::log_check::answer::CheckedHeads>,
    /// Where each command's derived rows are written as the replica applies it (`store_rows_in`).
    rows: Option<Arc<RowsStore>>,
    /// The seqs whose state root the replica takes as it passes them (`want_root`), and the roots it took. It is boxed,
    /// as a member's futures hold a replica by value across their awaits, several times over, on a thread's stack.
    rooted: Box<rooted::Rooted>,
    /// The checkpoint of the daily snapshot the replica went on from, before which it read no entry.
    resumed_at: Option<u64>,
}

impl LiveReplay {
    /// An empty replica of a log in `domain`, accepting checkpoints, typed withdrawals and command
    /// seals from the `attested` signers: the vault's recorded signers, as a follower spans every
    /// signer epoch the log does. The copy is another node's log, so every command a checkpoint covers
    /// must carry a seal by one of them (`Replay::copy`); a follower cuts back a tail no checkpoint covers
    /// that holds another seal or none (`Follower::open_pinned`).
    pub(crate) fn new(domain: CheckpointDomain, attested: BTreeSet<AccountId>) -> Self {
        Self::wrapping(Replay::copy(domain, attested), true)
    }

    /// A replica whose replay is `replay`, retaining no checkpoint's work yet: every one since the log's start
    /// when `complete`, or, for a replay that goes on from a state it did not apply the log to, from its own.
    fn wrapping(replay: Replay, complete: bool) -> Self {
        Self {
            replay,
            checkpoints: BTreeMap::new(),
            complete,
            retained: Retained::default(),
            checked: None,
            rows: None,
            rooted: Box::default(),
            resumed_at: None,
        }
    }

    /// A replica of a copy in `domain` under `attested`, as `new`, going on from `snapshot`, a daily snapshot whose
    /// checkpoint the copy holds: its engine with the replay state it carries (`Replay::resume`), the links it
    /// carries retained as a replica retains them, with the links at `keep`, after the snapshot's checkpoint, and
    /// its checkpoint's custody work, and every later checkpoint's from there on. The copy before the checkpoint
    /// is not read.
    /// Error cases:
    /// - the snapshot carries no replay state, or does not stand for its engine and checkpoint (`Replay::resume`)
    pub(crate) fn resume(
        domain: CheckpointDomain,
        attested: BTreeSet<AccountId>,
        snapshot: crate::daily_snapshots::DailySnapshot,
        keep: &[u64],
    ) -> anyhow::Result<Self> {
        let crate::daily_snapshots::DailySnapshot { offset, checkpoint, engine, carried, .. } = snapshot;
        let carried = carried.context("the daily snapshot carries no replay state")?;
        let (links, last_sealer) = (carried.links.clone(), carried.last_sealer());
        let replay = Replay::copy(domain, attested).resume(engine, carried, checkpoint.clone(), offset)?;
        let mut live = Self::wrapping(replay, false);
        live.retained.keeping = keep.iter().copied().collect();
        links.iter().skip(links.len().saturating_sub(RETAINED_LINKS)).for_each(|link| live.retained.command(*link));
        live.retained.checkpoint(&checkpoint);
        // The snapshot's checkpoint, verified as the replay went on from it, is the first entry the replica holds.
        live.record_entry_root(&checkpoint);
        live.resumed_at = Some(checkpoint.seq);
        let engine = &live.replay.engine;
        let work = Work::capture(checkpoint.clone(), live.replay.accounting, engine);
        live.checkpoints.insert(checkpoint.seq, (work, engine.now()));
        live.replay.seed_last_sealer(last_sealer);
        Ok(live)
    }

    /// `new`, starting from `engine`, a state no log holds (`Sequencer::take_over`), where a replica
    /// of a whole log starts from an empty one.
    #[cfg(test)]
    pub(crate) fn seeded(domain: CheckpointDomain, attested: BTreeSet<AccountId>, engine: engine_core::Engine) -> Self {
        let mut live = Self::new(domain, attested);
        live.replay.engine = engine;
        live
    }

    /// Has the replica write the derived rows of each command it applies to `store`, the history's, so an
    /// index that resumes where a turn left it finds them there once the replica's memory has dropped them
    /// (`Deriver`), not only the newest `RETAINED` commands'. A file already holding a command's rows is
    /// left as it is, so a build over a copy whose files are in place writes none. A write is not synced:
    /// the replica's replay derives the rows again. A failed write is paged and leaves the
    /// replica as it was: the index replays the log for those rows instead.
    pub(crate) fn store_rows_in(&mut self, store: Arc<RowsStore>) {
        self.rows = Some(store);
    }

    /// Has the replica record each checkpoint it verifies, with the turn assignment taken there, into
    /// `checked`.
    pub(crate) fn record_checked_with(&mut self, checked: crate::log_check::answer::CheckedHeads) {
        self.checked = Some(checked);
    }

    /// Keeps the command link and the checkpoint at `seq` past the retention windows, once replayed.
    pub(crate) fn keep(&mut self, seq: u64) {
        self.retained.keeping.insert(seq);
    }

    /// Drops every retained link and checkpoint, as a replay long past them leaves the windows.
    #[cfg(test)]
    pub(crate) fn forget_retained(&mut self) {
        self.retained.links.clear();
        self.checkpoints.clear();
        self.retained.pinned = None;
    }

    /// Has the replica record every command it applies into `stats`, which starts over.
    pub(crate) fn record_stats_with(&mut self, stats: Stats) {
        self.replay.record_stats_with(stats);
    }

    /// Has the replica record every command it applies into `stats` as it stands (see
    /// `Replay::record_stats_continuing`).
    pub(crate) fn record_stats_continuing(&mut self, stats: Stats) {
        self.replay.record_stats_continuing(stats);
    }

    /// Keeps the stats worker in step with the replica from here, if it records stats, so a start from
    /// it makes no copy of the state (see `Replay::warm_stats`).
    pub(crate) fn warm_stats(&self) {
        self.replay.warm_stats();
    }

    /// Has the replica hand each market's mark, as it changes, to `sink`, as recovery's replay
    /// seeds the marks cache.
    pub(crate) fn sample_marks_with(&mut self, sink: crate::history::marks::MarkSink) {
        self.replay.sample_marks_with(sink);
    }

    /// Applies the copy's next entry, as recovery's replay checks it (see `Replay::apply`).
    /// Error cases:
    /// - the entry fails replay; the replica may then hold part of it and must be rebuilt
    pub(crate) fn apply(&mut self, entry: &LogEntry) -> anyhow::Result<()> {
        // A command sealed by another key than the last: a promotion's first, where the copy may hold
        // no entry for the vault's checkpoint at the last command.
        if let LogEntry::Command(command) = entry
            && let Some(sealer) = command.seal.as_ref().map(|seal| seal.signer)
            && self.replay.last_sealer().is_some_and(|last| last != sealer)
        {
            self.capture_tip();
        }
        self.replay.apply(entry)?;
        match entry {
            LogEntry::Command(command) => {
                if let Some(store) = &self.rows
                    && let Some(rows) = self.replay.derived_at(command.sequenced.seq)
                {
                    store.keep(command.sequenced.seq, command.sequenced.ts, &rows);
                }
                self.retained.command(Link {
                    seq: command.sequenced.seq,
                    link: B256::from(self.replay.command_prefix),
                    ts: command.sequenced.ts,
                    sealer: command.seal.as_ref().map(|seal| seal.signer),
                });
                let seq = command.sequenced.seq;
                let at_link = self.rooted.pass_link_boundary(seq);
                if self.rooted.wanted.remove(&seq) | at_link {
                    self.take_root(seq);
                }
                // A posted link there is compared on the command's prefix and stamp too, whenever it lands.
                if at_link {
                    self.keep_link_present(seq);
                }
            }
            LogEntry::Checkpoint(checkpoint) => {
                self.anchor_link_roots(checkpoint.seq);
                self.retained.checkpoint(checkpoint);
                self.record_entry_root(checkpoint);
                let engine = &self.replay.engine;
                let work = Work::capture(checkpoint.clone(), self.replay.accounting, engine);
                // A second checkpoint at one seq extends no outstanding chain in recovery's replay
                // either: the first stays.
                self.checkpoints.entry(checkpoint.seq).or_insert((work, engine.now()));
                if let Some(checked) = &self.checked {
                    let link = B256::from(self.replay.command_prefix);
                    let head =
                        crate::log_check::VerifiedHead { seq: checkpoint.seq, link, root: checkpoint.root.parse()? };
                    let taken = engine.daily_turns().taken.map(|taken| (taken.turn, taken.position));
                    // The replay checked the checkpoint's signature against its signer above.
                    let signer = checkpoint.signer.parse()?;
                    let from = self.replay.takings.applied_from().unwrap_or(0);
                    checked.record(crate::log_check::answer::Checked { head, taken, signer, from });
                }
                if self.checkpoints.len() > RETAINED_CHECKPOINTS {
                    self.checkpoints.pop_first();
                    self.complete = false;
                }
            }
            // A rebuilt link is outstanding work as a checkpoint entry is, at its own seq's stamp, and what a posting at
            // its seq is compared with; the replay checked its signature above.
            LogEntry::Link(link) => {
                let work = &link.work;
                if let Some(v3) = &work.checkpoint.v3 {
                    let stamp = Millis::try_from(v3.stamp).unwrap_or(Millis::MAX);
                    self.checkpoints.insert(work.checkpoint.seq, (work.clone(), stamp));
                }
                let unsigned =
                    crate::log::Checkpoint { signature: String::new(), pq_signature: None, ..work.checkpoint.clone() };
                // A later link at the same seq, as a rebuild in a new signer epoch logs one, replaces the earlier.
                self.rooted.links.insert(work.checkpoint.seq, unsigned);
                self.anchor_link_roots(work.checkpoint.seq);
                if self.checkpoints.len() > RETAINED_CHECKPOINTS {
                    self.checkpoints.pop_first();
                    self.complete = false;
                }
            }
            LogEntry::Withdrawal(_) => {}
            LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_) => {}
        }
        Ok(())
    }

    /// The engine as the entries applied so far leave it.
    pub(crate) fn engine(&self) -> &engine_core::Engine {
        &self.replay.engine
    }

    /// The state root of the entries applied so far, for a test that compares replicas.
    #[cfg(test)]
    pub(crate) fn state_root(&mut self) -> [u8; 32] {
        self.replay.engine.state_root()
    }

    /// The `TurnTaken` commands and mirrored reassignments the entries applied so far record.
    pub(crate) fn takings(&self) -> &crate::log_check::Takings {
        &self.replay.takings
    }

    /// The seq of the last command applied.
    pub(crate) fn last_seq(&self) -> Option<u64> {
        self.replay.engine.last_seq()
    }

    /// The first command of the replica's tail that no accepted signer sealed, if any, with the key that
    /// sealed it, if one did (`Origin::copy`).
    pub(crate) fn unaccepted_from(&self) -> Option<(u64, Option<AccountId>)> {
        self.replay.origin.first_untrusted()
    }

    /// The key that sealed the last command, if it was sealed.
    pub(crate) fn tip_sealer(&self) -> Option<AccountId> {
        self.replay.last_sealer()
    }

    /// The cumulative command-prefix digest after the last command: what a log head commits to.
    pub(crate) fn head_link(&self) -> B256 {
        B256::from(self.replay.command_prefix)
    }

    /// The last checkpoint applied.
    pub(crate) fn last_checkpoint(&self) -> Option<&Checkpoint> {
        self.replay.last_signed_checkpoint.as_ref()
    }

    /// Records the anchor work at the last command as a checkpoint there carries it, when the copy
    /// holds no checkpoint entry there: the vault's latest checkpoint a promotion fixed may be one the
    /// outgoing key posted while no member received its entry (#595). It names the last command's
    /// sealer, the key that signed the vault's checkpoint if there is one, and the state root computed
    /// now beside the last checkpoint entry's version (`tip_root`), so it anchors only a start whose vault
    /// checkpoint is at this seq with this root, and is kept past the retention window, as a checkpoint
    /// entry is, when `keep` names its seq.
    pub(crate) fn capture_tip(&mut self) {
        let (Some(seq), Some(signer)) = (self.last_seq(), self.replay.last_sealer()) else { return };
        if self.checkpoints.contains_key(&seq) {
            return;
        }
        let root = self.tip_root();
        let checkpoint = crate::sequencer::replay::unheld::unheld(seq, root, signer, self.replay.domain);
        let engine = &self.replay.engine;
        self.retained.checkpoint(&checkpoint);
        let work = Work::capture(checkpoint, self.replay.accounting, engine);
        self.checkpoints.insert(seq, (work, engine.now()));
        if self.checkpoints.len() > RETAINED_CHECKPOINTS {
            self.checkpoints.pop_first();
            self.complete = false;
        }
    }

    /// The retained, or kept, checkpoint at `seq`.
    pub(crate) fn checkpoint_at(&self, seq: u64) -> Option<&Checkpoint> {
        let retained = self.checkpoints.get(&seq).map(|(work, _)| &work.checkpoint);
        retained.or_else(|| self.retained.kept_checkpoints.get(&seq))
    }

    /// The ML-DSA key the copy's seals by `signer` verified under, as the replay took it.
    pub(crate) fn signer_pq_key(&self, signer: &AccountId) -> Option<&PqPublicKey> {
        self.replay.origin.cover().keys().get(signer)
    }

    /// The cumulative prefix after the command at `seq`, with its stamp, while the replica retains
    /// it: one of the latest `RETAINED_LINKS` commands, or the pinned posted head.
    pub(crate) fn link_at(&self, seq: u64) -> Option<Link> {
        self.retained.link_at(seq)
    }

    /// Whether the replica read the log's entries at `seq` itself, a command after it included, so it holds every
    /// checkpoint entry the log has there: `None` until it passes `seq`, and `Some(false)` for a seq before the
    /// snapshot it went on from.
    pub(crate) fn walked(&self, seq: u64) -> Option<bool> {
        if self.resumed_at.is_some_and(|at| seq < at) {
            return Some(false);
        }
        self.replay.engine.last_seq().is_some_and(|last| last > seq).then_some(true)
    }

    /// Takes `signer`, a key the vault names that the replica's attested set predates, as attested
    /// from here on (see `Replay::admit`).
    pub(crate) fn admit(&mut self, signer: AccountId) {
        self.replay.admit(signer);
    }

    /// Where the replica's read of the copy ended (`Origin::tail`).
    pub(crate) fn tail(&self) -> &crate::sequencer::origin::tail::Tail {
        self.replay.origin.tail()
    }

    /// The offset of the copy's last entry the replica applied and the seal link after it (`Origin::end`).
    pub(crate) fn end(&self) -> Option<(crate::log::Offset, B256)> {
        self.replay.origin.end()
    }

    /// The latest links the replica retains, oldest first, at most `crate::liveness::link`'s window.
    pub(crate) fn retained_links(&self) -> impl Iterator<Item = &Link> {
        let links = &self.retained.links;
        links.iter().skip(links.len().saturating_sub(RETAINED_LINKS / 4))
    }

    /// Keeps the posted head `(seq, link)` as one the replica holds, once its own link at `seq`
    /// is that one, so a start long after it still proves it. `None` while the replica has not
    /// reached `seq`, or no longer retains it unpinned.
    pub(crate) fn pin(&mut self, seq: u64, link: B256) -> Option<bool> {
        self.retained.pin(seq, link)
    }

    /// The log this replica holds, ready for `Sequencer::recover_from`, with `writer` the copy's
    /// writer at its end: the replay finished as recovery's would be with the vault's finalized
    /// checkpoint `parent` as its anchor (`None` without a checkpoint service), its commands'
    /// authority pinned to `signer`, and the posted log head at `posted` located for the startup
    /// check. The copy must end at a checkpoint `signer` signed, as a handover's head does, so no
    /// command past it needs another authority; only `signer`'s outstanding checkpoints extend the
    /// anchor, since the vault takes no other key's.
    /// Error cases:
    /// - the writer and the replica end at different entries, or the copy does not end at a
    ///   checkpoint `signer` signed
    /// - the anchor is older than the checkpoints the replica retains, or an outstanding
    ///   checkpoint's signed parent breaks the chain from it
    pub(crate) fn into_log(
        mut self,
        writer: LogWriter,
        parent: Option<CheckpointParent>,
        signer: AccountId,
        posted: Option<u64>,
    ) -> anyhow::Result<ReplayedLog> {
        ensure!(
            writer.last_offset() == self.replay.last_offset,
            "the copy ends at {:?} but the replica at {:?}",
            writer.last_offset(),
            self.replay.last_offset
        );
        let domain = self.replay.domain.context("a replica replays in a deployment")?;
        let last = self.replay.last_signed_checkpoint.as_ref();
        ensure!(
            last.is_some_and(
                |cp| Some(cp.seq) == self.last_seq() && cp.signer.parse::<AccountId>().ok() == Some(signer)
            ),
            "the replica does not end at a checkpoint {signer} signed, so its tail has no authority to start from"
        );
        if let Some(parent) = parent {
            self.anchor(parent, Some(signer))?;
        }
        self.replay.origin.pin(domain, signer)?;
        self.replay.trusted_signer = Some(signer);
        if let Some(found) = posted.and_then(|seq| self.link_at(seq)) {
            (self.replay.captured_link, self.replay.captured_ts) = (Some(found.link), Some(found.ts));
        }
        Ok(ReplayedLog::live(writer, self.replay.finish()))
    }

    /// `into_log` for a promoted member (#595): the standby key the promotion made the vault's signer
    /// has signed no checkpoint, so the copy need not end at one; its commands after the last
    /// checkpoint are the outgoing key's, sealed and attested as the replay checked them, and the
    /// promotion's fixed head and checkpoint, which the caller checked the copy holds, are the start's
    /// authority. The new key joins the attested signers before it is pinned.
    /// Error cases:
    /// - the writer and the replica end at different entries
    /// - as `into_log`'s anchor and pin
    pub(crate) fn into_promoted_log(
        mut self,
        writer: LogWriter,
        parent: Option<CheckpointParent>,
        signer: AccountId,
        posted: Option<u64>,
    ) -> anyhow::Result<ReplayedLog> {
        ensure!(
            writer.last_offset() == self.replay.last_offset,
            "the copy ends at {:?} but the replica at {:?}",
            writer.last_offset(),
            self.replay.last_offset
        );
        let domain = self.replay.domain.context("a replica replays in a deployment")?;
        if let Some(parent) = parent {
            self.anchor(parent, Some(signer))?;
        }
        self.replay.admit(signer);
        self.replay.origin.pin(domain, signer)?;
        self.replay.trusted_signer = Some(signer);
        if let Some(found) = posted.and_then(|seq| self.link_at(seq)) {
            (self.replay.captured_link, self.replay.captured_ts) = (Some(found.link), Some(found.ts));
        }
        Ok(ReplayedLog::live(writer, self.replay.finish()))
    }

    /// Sets the checkpoint gate's recovery facts as a recovery replay anchored at `parent` sets
    /// them: the anchor's work and stamp, and the outstanding checkpoints after it, those `signed_by`
    /// signed when given, each over the anchor or an earlier one (`admit_outstanding`), which a
    /// recovery sorts into chains (`recovery::chains`).
    /// Error cases:
    /// - the anchor is not retained, a root is not hex, or an outstanding checkpoint names a parent no
    ///   outstanding chain holds, or would supersede another key's
    fn anchor(&mut self, parent: CheckpointParent, signed_by: Option<AccountId>) -> anyhow::Result<()> {
        let replay = &mut self.replay;
        replay.recovery_origin = Some(parent);
        if parent.has_checkpoint {
            let (work, ts) = self
                .checkpoints
                .get(&parent.seq)
                .filter(|(work, _)| work.checkpoint.root.parse::<B256>().ok() == Some(parent.root))
                .with_context(|| {
                    format!(
                        "the vault's finalized checkpoint at seq {} is not among the checkpoints the replica retains",
                        parent.seq
                    )
                })?;
            replay.recovery_anchor = Some(work.checkpoint.clone());
            replay.recovery_anchor_ts = Some(*ts);
            replay.recovery_anchor_work = Some(work.clone());
        } else {
            ensure!(self.complete, "the replica no longer retains every checkpoint since the log's start");
        }
        let mut running = parent;
        // The outstanding work is the starting key's only: what another key signed past the vault's
        // latest the vault never accepted and never will, and the next checkpoint extends that latest.
        let outstanding = self.checkpoints.values().filter(|(work, _)| {
            work.checkpoint.parent.is_some()
                && (!parent.has_checkpoint || work.checkpoint.seq > parent.seq)
                && signed_by.is_none_or(|signer| work.checkpoint.signer.parse::<AccountId>().ok() == Some(signer))
        });
        for (work, _) in outstanding {
            if let Some(signed) = work.checkpoint.parent.filter(|signed| *signed != running) {
                let signer = work.checkpoint.signer.parse()?;
                let retained = self.checkpoints.get(&signed.seq).map(|(work, _)| work.checkpoint.root.clone());
                let origin = (Some(parent), false, retained == Some(signed.root.to_string()));
                if !super::checkpoint::admit_outstanding(&replay.recovery_work, origin, signed, signer)? {
                    continue;
                }
            }
            replay.recovery_work.push(work.clone());
            running = CheckpointParent {
                has_checkpoint: true,
                seq: work.checkpoint.seq,
                root: work.checkpoint.root.parse()?,
            };
        }
        replay.recovery_parent = Some(running);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
