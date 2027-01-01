//! Withdrawal signature release only after a custody checkpoint commits its approval.

use std::time::{Duration, Instant};

use anyhow::Context;
use engine_core::{Fixed, types::AccountId};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info, warn};

use crate::checkpoints::Work;
use crate::log::{Checkpoint, LogEntry};
use crate::sequencer::{Sequencer, SignedWithdrawal};

/// A recovered approval: its identity, event index, and latest logged `(signer epoch, expiry)`.
pub(super) type BacklogEntry = ((AccountId, u64), usize, Option<SignedWithdrawal>);

pub(super) struct Gate {
    sink: mpsc::Sender<Work>,
    pub registry: Option<crate::checkpoints::Registry>,
    pub parent: crate::log::CheckpointParent,
    /// The latest collateral reconciliation verdict; `None` before the first observation of this
    /// process (a failed observation leaves the previous verdict). Starts paused (`Pending`)
    /// until the first reconciliation succeeds, and a recovered deployment with posted
    /// checkpoints revalidates collateral before signing again.
    pub health: Option<crate::checkpoints::Health>,
    /// The latest finalized custody evidence shows the vault refusing withdrawal claims: they are
    /// paused, or its signer is retired. Starts clear, as signing waits for a first verdict anyway.
    pub halted: bool,
    /// The latest finalized custody evidence shows a retired signer, so the vault accepts no
    /// checkpoint.
    pub retired: bool,
    pub recovery: Vec<Work>,
    pub pending: Vec<(u64, AccountId, Fixed, u64)>,
    pub payouts: crate::sequencer::payouts::Payouts,
    pub approvals: Option<crate::checkpoints::ApprovalRegistry>,
    pub unproved: std::collections::BTreeSet<(AccountId, u64)>,
    pub unregistered: std::collections::BTreeSet<(AccountId, u64)>,
    pub schedule: crate::sequencer::payout_schedule::Schedule,
    /// Recovered approvals not yet loaded, live then dormant, each oldest first, with their event indices
    /// and the latest authorization the log holds for each (`payouts::backlog`).
    pub backlog: crate::sequencer::payouts::Backlog,
    /// Loaded recovered approvals that custody has not yet been asked about.
    pub unswept: usize,
    /// The newest checkpoint known final: the anchor recovery started from, then each the poster
    /// reports. The registry's entries past it are on their way (see `Gate::holds_back`).
    pub finalized: Option<u64>,
    /// When a checkpoint was first held back since one last became final.
    pub held_since: Option<Instant>,
    /// How long a hold may last with no checkpoint becoming final before it is a backlog.
    pub stalled_after: Duration,
    /// `stalled_after` passed with none becoming final: the `checkpoint_backlog` episode open
    /// until one does.
    pub stalled: bool,
    /// A checkpoint is being deferred because the posting queue is full.
    pub queue_full: bool,
    /// An earlier run may have left a `checkpoint_backlog` episode open, which the alert outbox
    /// keeps across a restart. Starts set; ends with the first evidence the poster is not behind.
    pub earlier_run_open: bool,
    /// The causes (see `Withheld`) whose `checkpoint_withheld` episode is open.
    pub withheld: std::collections::BTreeSet<Withheld>,
    /// The points of the last attempt were computed. Starts false, so the first signed checkpoint of a process ends a
    /// `checkpoint_points_unavailable` episode an earlier one left open.
    pub points_ok: bool,
    /// Told whether no cause is open after each checkpoint attempt, for a handover to check
    /// before it stops sequencing.
    pub signing: Option<tokio::sync::watch::Sender<bool>>,
    /// Signed checkpoints whose post waits for their batch's sync (`After`), each owed a queue slot.
    pub deferred_posts: usize,
    /// The times of the checkpoints unpaid authorizations name, as the worker read them (`payouts::times`).
    pub times: crate::sequencer::payouts::PayoutTimes,
    /// The hold of the input counters in force (`inputs`).
    inputs_held: Option<inputs::InputsHeld>,
    /// The most commands a checkpoint covers after its parent's that the vault's checkpoint store takes; `None` with
    /// no store, or one deployed before the cap. The checkpoint that reaches it is never held back or deferred
    /// (`interval`).
    pub max_interval: Option<u64>,
    /// Signed checkpoints, durable in the log, that the worker's full queue could not take, oldest first: each goes to
    /// it as room frees, before any later one.
    pub unqueued: std::collections::VecDeque<Work>,
    /// The main chain's safe point and the fallback chain beside it (`chains`).
    pub chains: chains::Chains,
    /// The interval links the chain lacks, while they are rebuilt and posted (`rebuild`).
    pub links: rebuild::Links,
}

/// Why signing is withheld. Each is its own alert episode, keyed by the cause alone: the sequence
/// number of the attempt goes in the message, so repeated attempts are one episode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Withheld {
    /// Collateral is unvalidated or diverged.
    Collateral,
    /// The custody prefix awaits the canonical scan.
    CustodyPrefix,
    /// The vault's signer is retired.
    SignerRetired,
    /// The checkpoint's points cannot be computed.
    Points,
    /// A proof against the checkpoint's input counters could strike it (`inputs`).
    Inputs,
}

impl Withheld {
    fn cause(self) -> &'static str {
        match self {
            Withheld::Collateral => "collateral",
            Withheld::CustodyPrefix => "custody_prefix",
            Withheld::SignerRetired => "signer_retired",
            Withheld::Points => "points",
            Withheld::Inputs => "inputs",
        }
    }
}

impl Gate {
    /// Ends the `checkpoint_withheld` episode of `cause`, if open, now that its hold has cleared.
    fn clear_withheld(&mut self, cause: Withheld, seq: u64) {
        let cleared = self.withheld.remove(&cause);
        self.publish_signing();
        if cleared {
            info!(
                alert_resolved = "checkpoint_withheld",
                cause = cause.cause(),
                "checkpoint signing no longer withheld at seq {seq}"
            );
        }
    }

    /// Opens the `checkpoint_withheld` episode of `cause`, if not open, for the caller to alert.
    fn withhold(&mut self, cause: Withheld) {
        self.withheld.insert(cause);
        self.publish_signing();
    }

    /// Tells `signing` whether no cause is open.
    fn publish_signing(&self) {
        if let Some(signing) = &self.signing {
            signing.send_replace(self.withheld.is_empty());
        }
    }

    /// Starts paused until the first reconciliation succeeds.
    pub fn new(sink: mpsc::Sender<Work>, parent: crate::log::CheckpointParent) -> Self {
        Self {
            sink,
            registry: None,
            parent,
            health: (!parent.has_checkpoint).then_some(crate::checkpoints::Health::Pending),
            halted: false,
            retired: false,
            recovery: Vec::new(),
            pending: Vec::new(),
            payouts: Default::default(),
            approvals: None,
            unproved: Default::default(),
            unregistered: Default::default(),
            schedule: Default::default(),
            backlog: Default::default(),
            unswept: 0,
            finalized: parent.has_checkpoint.then_some(parent.seq),
            held_since: None,
            stalled_after: Duration::MAX,
            stalled: false,
            queue_full: false,
            earlier_run_open: true,
            withheld: Default::default(),
            points_ok: false,
            signing: None,
            deferred_posts: 0,
            times: Default::default(),
            inputs_held: None,
            max_interval: None,
            links: rebuild::Links::default(),
            unqueued: Default::default(),
            chains: chains::Chains::new(parent),
        }
    }

    /// Whether withdrawal authorizations may be signed: collateral reconciles and the vault is not
    /// halting withdrawal claims.
    pub fn admits_withdrawals(&self) -> bool {
        matches!(self.health, Some(crate::checkpoints::Health::Healthy)) && !self.halted
    }

    /// Why the gate would withhold a checkpoint, for a handover's refusal.
    fn withhold_causes(&self) -> String {
        let mut causes: Vec<&str> = self.withheld.iter().map(|cause| cause.cause()).collect();
        if self.queue_full {
            causes.push("the checkpoint poster is behind");
        }
        if causes.is_empty() {
            causes.push("no command has applied");
        }
        causes.join(", ")
    }
}

impl Sequencer {
    /// The state root of the engine a test's recovered sequencer holds.
    #[cfg(test)]
    pub fn state_root(&mut self) -> [u8; 32] {
        self.engine.state_root()
    }

    /// Seals the log's open segment for an admitted handover stop, then the gate's records in the keys
    /// (`log_check_hand_over`), and answers it: the published archive and the successor the keys go to
    /// need the segment the final checkpoint is in, so it seals before the stop commits, and a failure
    /// is what the predecessor reports, not a stop. Once the segment is sealed the log is whole, so a
    /// failure to seal the keys' records is a refusal (`HandoverRefused`), and this node goes on
    /// sequencing. A full live catalog is folded first, as rotation does; a catalog that still cannot
    /// take the segment degrades to the plain manifest, which remains authoritative. With no stop the
    /// answer is `false` and nothing seals.
    pub(super) fn seal_handover_tail(&mut self, reply: Option<oneshot::Sender<anyhow::Result<()>>>) -> bool {
        let Some(reply) = reply else { return false };
        let sealed = self
            .settle_hold()
            .and_then(|()| self.log.seal_open_segment().context("sealing the log's final segment for the handover"));
        let sealed = sealed.and_then(|_| {
            let refused = |e: anyhow::Error| anyhow::anyhow!(crate::sequencer::HandoverRefused::new(format!("{e:#}")));
            self.log_check_hand_over().map_err(refused)
        });
        let ok = sealed.as_ref().inspect(|_| self.handed_over()).is_ok();
        let _ = reply.send(sealed);
        ok
    }

    /// Transfers replayed durable work to the worker before admitting live commands. A deployment
    /// recovering posted checkpoints has not yet observed collateral this process: signing waits
    /// for the worker's first reconciliation.
    pub(crate) fn take_recovery_checkpoints(&mut self) -> Vec<Work> {
        self.gate.as_mut().map_or_else(Vec::new, |gate| std::mem::take(&mut gate.recovery))
    }

    /// Logs and publishes a signed state root for the last applied seq, unless the gate withholds
    /// it or the posting queue is full, which defers only a checkpoint that does not close an interval
    /// (`interval`). What must not wait uses this: a handover's final checkpoint, the drain's, and
    /// those of required commands. From protocol `V9` the root rehashes only what changed since the
    /// previous checkpoint, and API proofs are taken against it.
    /// Error cases:
    /// - no command has applied, or the log cannot be written
    pub(super) fn checkpoint(&mut self) -> anyhow::Result<()> {
        self.attempt_checkpoint(false)
    }

    /// `checkpoint`, held back while the last signed one is not yet final (see `Gate::holds_back`),
    /// unless it closes an interval: the periodic cadence, the interval's, and what an approval needs.
    /// A later attempt covers what a held one would have: the next multiple of `checkpoint_every`, or
    /// `prove_loaded` on the next custody evidence.
    /// Error cases:
    /// - as `checkpoint`, or the checkpoint work registry is poisoned
    pub(super) fn paced_checkpoint(&mut self) -> anyhow::Result<()> {
        self.attempt_checkpoint(true)
    }

    /// Attempts a checkpoint, held back if `paced` and it closes no interval. Each attempt first hands
    /// the worker what waits in the gate while its queue has room. A held attempt still runs the gate's withholding
    /// checks, so their alerts and the handover's `signing` view stay current; one that withholds the checkpoint
    /// closing an interval leaves the next over the same parent past the store's cap (`interval`), until the gate
    /// rebuilds the missing links (`rebuild`). A fallback link and the checkpoint after a move onto another parent are
    /// not held either (`chains`). While a detected log rollback freezes sequencing, every checkpoint path — scheduled,
    /// approval-driven, required — is a logged no-op: what a checkpoint would attest must not stand as healthy history.
    /// Error cases:
    /// - as `paced_checkpoint`
    fn attempt_checkpoint(&mut self, paced: bool) -> anyhow::Result<()> {
        if self.frozen() {
            debug!("no checkpoint signed: sequencing is frozen after a detected log rollback");
            return Ok(());
        }
        // Room the worker freed since the last attempt goes first to what waits in the gate.
        if let Some(gate) = &mut self.gate {
            gate.send_unqueued();
        }
        let seq = self.engine.last_seq().context("checkpoint before any command")?;
        // After a crash in a segment's rotation no segment takes it until the next command; a later attempt covers it.
        if !self.log.takes_non_command() {
            return Ok(());
        }
        if self.dedup_checkpoint_seq == Some(seq) {
            // A scheduled and an explicit checkpoint can meet at one seq; the earlier entry
            // already commits this state, and two signed roots at one seq break historical
            // signer-authority recovery.
            return Ok(());
        }
        if self.gate.as_ref().is_some_and(|gate| gate.parent.has_checkpoint && gate.parent.seq == seq) {
            return Ok(());
        }
        // No later checkpoint over the same parent can take the place of one that closes an interval, the fallback
        // chain's link included, nor may a move onto another parent wait (`chains`).
        let closes_interval = self.gate.as_ref().is_some_and(|gate| gate.closes_interval(seq));
        let fallback = !closes_interval && self.gate.as_ref().is_some_and(|gate| gate.fallback_due(seq));
        let marker = self.gate.as_ref().is_some_and(|gate| gate.chains.marker_due);
        #[cfg(test)]
        {
            use crate::sequencer::withdrawal_scenario::{checkpoints_withheld, hold_before_interval_checkpoint};
            if closes_interval && crate::sequencer::withdrawal_scenario::interval_armed() {
                self.flush()?;
                hold_before_interval_checkpoint(seq)?;
            }
            if checkpoints_withheld() {
                return Ok(());
            }
        }
        let paced = paced && !closes_interval && !fallback && !marker;
        if let Some(gate) = &mut self.gate {
            // The vault accepts no checkpoint until a signer is installed, and the one signed then
            // carries the whole state, so a long retirement leaves no backlog to post one by one; past
            // the store's interval cap the store refuses that one (#2057).
            if gate.retired {
                gate.withheld.insert(Withheld::SignerRetired);
                warn!(
                    alert = "checkpoint_withheld",
                    cause = Withheld::SignerRetired.cause(),
                    "no checkpoint signed at seq {seq}: the vault's signer is retired"
                );
                return Ok(());
            }
            gate.clear_withheld(Withheld::SignerRetired, seq);
            if matches!(
                gate.health,
                Some(
                    crate::checkpoints::Health::Healthy
                        | crate::checkpoints::Health::Pending
                        | crate::checkpoints::Health::Unproven
                )
            ) {
                gate.clear_withheld(Withheld::Collateral, seq);
            } else {
                // A signed checkpoint is public: anyone may relay it to the vault, and its root makes
                // distributions claimable. Recovery must revalidate its finalized anchor before
                // publishing any successor; proved divergence also withholds every new signature.
                gate.withhold(Withheld::Collateral);
                warn!(
                    alert = "checkpoint_withheld",
                    cause = Withheld::Collateral.cause(),
                    "no checkpoint signed at seq {seq}: collateral is unvalidated or diverged"
                );
                return Ok(());
            }
        }
        let capturable = Work::can_capture(self.accounting, &self.engine);
        if let Some(gate) = &mut self.gate {
            if capturable {
                gate.clear_withheld(Withheld::CustodyPrefix, seq);
            } else {
                gate.withhold(Withheld::CustodyPrefix);
                warn!(
                    alert = "checkpoint_withheld",
                    cause = Withheld::CustodyPrefix.cause(),
                    "no checkpoint signed at seq {seq}: custody prefix awaits a canonical scan or a finalised frontier"
                );
                return Ok(());
            }
        }
        let hold = self.gate.is_some().then(|| inputs::input_hold(&self.engine, &self.inputs)).flatten();
        let now = self.clock.instant();
        if let Some(gate) = &mut self.gate
            && gate.hold_for_inputs(seq, hold, now)
        {
            return Ok(());
        }
        // A checkpoint past the store's cap over every chain waits for the interval links the chain lacks (`rebuild`),
        // which are signed only where a checkpoint could be.
        if self.waits_for_links(seq)? {
            return Ok(());
        }
        if paced
            && let Some(gate) = &mut self.gate
            && gate.holds_back(seq, self.clock.instant())?
        {
            return Ok(());
        }
        // Before a member's confirmation is asked for, so a deferral never stops stamping.
        if self.defers_for_root_work(seq, paced) {
            return Ok(());
        }
        self.seal_before_confirmation()?;
        if self.checkpoint_waits_for(seq, paced) {
            return Ok(());
        }
        // The worker finalizes one checkpoint at a time, so a full queue defers the next checkpoint
        // instead of stopping the sequencer, unless it closes an interval, which then waits in the gate;
        // unproved approvals wait for the next one that fits.
        if !closes_interval
            && !fallback
            && let Some(gate) = &mut self.gate
            && !gate.sink.is_closed()
            && (!gate.unqueued.is_empty() || gate.sink.capacity() <= gate.deferred_posts)
        {
            gate.note_queue_full(seq);
            return Ok(());
        }
        let Some(root) = self.sealed_root(seq)? else { return Ok(()) };
        // Points that cannot be computed withhold the checkpoint, which the next paced one retries, rather than stop the
        // sequencer.
        let parent = self.gate.as_ref().map(|gate| if fallback { gate.chains.tip() } else { gate.parent });
        let signed = match self.checkpoint_signatures(seq, &root, parent) {
            Err(e) if e.downcast_ref::<sign::PointsUnavailable>().is_some() => {
                if let Some(gate) = &mut self.gate {
                    gate.withhold(Withheld::Points);
                    gate.points_ok = false;
                }
                error!(alert = "checkpoint_points_unavailable", "no checkpoint signed at seq {seq}: {e:#}");
                warn!(
                    alert = "checkpoint_withheld",
                    cause = Withheld::Points.cause(),
                    "no checkpoint signed at seq {seq}: its points cannot be computed"
                );
                return Ok(());
            }
            signed => signed?,
        };
        // The first signed checkpoint of a process ends an episode an earlier process may have left open.
        if let Some(gate) = &mut self.gate
            && !gate.points_ok
        {
            gate.points_ok = true;
            gate.clear_withheld(Withheld::Points, seq);
            info!(
                alert_resolved = "checkpoint_points_unavailable",
                "the points of the checkpoint at seq {seq} are computed"
            );
        }
        let sign::Signed { signature, pq_signature, v3 } = signed;
        let cp = Checkpoint {
            parent,
            seq,
            root: format!("0x{}", hex::encode(root)),
            signature,
            pq_signature,
            signer: self.key.address_hex(),
            domain: Some(crate::log::CheckpointDomain { chain_id: self.chain_id, vault: self.vault }),
            deferred_withdrawals: self.gate.is_some(),
            v3,
        };
        let offset = self.record(LogEntry::Checkpoint(cp.clone()))?;
        self.points.checkpoint(seq, self.command_prefix.into());
        self.house.checkpointed(offset, &cp);
        if self.roots.detached() {
            self.roots.releases.push((seq, root.into()));
        }
        self.command_link = crate::log::command_seal::checkpoint_link(&cp)?;
        // An approval is proved on the main chain alone.
        if !fallback {
            self.capture_payout_proofs(seq, root.into())?;
        }
        if self.gate.is_some() {
            self.publish_checkpoint(&cp)?;
            if let Some(gate) = &mut self.gate {
                let signed = crate::log::CheckpointParent { has_checkpoint: true, seq, root: root.into() };
                if fallback {
                    gate.chains.fallback.push(signed);
                } else {
                    gate.chains.extend_main(gate.parent, signed, gate.max_interval.unwrap_or(0));
                    gate.chains.marker_due = false;
                    gate.parent = signed;
                }
                gate.note_queued(seq);
            }
        }
        if self.gate.is_some() {
            self.snapshot_work.push(Work::capture(cp.clone(), self.accounting, &self.engine));
        }
        self.snapshot_signers.insert(AccountId(self.key.address()));
        self.progress.genesis.checkpoint();
        self.progress.checkpoints += 1;
        // A cache or a daily snapshot, and a log check, stand on the main chain.
        if !fallback {
            self.store_snapshot(cp, offset)?;
        }
        (self.last_checkpoint, self.dedup_checkpoint_seq) = (Some(seq), Some(seq));
        if !fallback {
            self.log_check_checkpointed(seq, root);
        }
        self.metrics.last_checkpoint_seconds.set(self.last_ts as f64 / 1000.0);
        Ok(())
    }

    /// Queues a durable checkpoint for the worker, behind those the gate keeps while its queue is full.
    /// Error cases:
    /// - the checkpoint gate is absent, or the checkpoint work registry is poisoned
    #[tracing::instrument(skip_all, fields(checkpoint_seq = checkpoint.seq))]
    pub(super) fn queue_checkpoint(&mut self, checkpoint: Checkpoint) -> anyhow::Result<()> {
        let work = Work::capture(checkpoint, self.accounting, &self.engine);
        let gate = self.gate.as_mut().context("checkpoint gate is absent")?;
        if gate.sink.is_closed() {
            warn!(alert = "checkpoint_post_failed", "checkpoint worker stopped; durable checkpoint awaits restart");
            return Ok(());
        }
        if let Some(registry) = &gate.registry {
            registry
                .lock()
                .map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?
                .insert(work.checkpoint.seq, work.clone());
        }
        gate.send_in_order(work);
        Ok(())
    }
}

pub(super) mod chains;
mod handover;
pub(crate) use handover::HandoverGate;
mod hold_back;
mod inputs;
#[cfg(test)]
pub(in crate::sequencer) use inputs::input_hold;
pub(in crate::sequencer) use inputs::{frontier_secs, link_input_hold};
mod interval;
pub(super) mod publish;
pub(in crate::sequencer) mod rebuild;
mod sign;
mod status;
mod supersede;

#[cfg(test)]
mod accounting_tests;
