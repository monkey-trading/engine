//! The sequencer owns the engine. Commands arrive over one channel, get a seq and a timestamp, and
//! are applied in order; each then goes into the log with the events it produced. Nothing is
//! acknowledged or published until its log entry is written and synced to storage. One task, no
//! locks, and no queue beyond the channel: a fill costs about one engine step plus a buffered
//! write, and each batch of fills one data sync.

mod catch_up;
mod config;
mod run;
pub(crate) use config::InputHold;
pub use config::SequencerConfig;
pub(crate) mod history_rebuild;
pub(crate) mod legacy;
mod marks;
pub(crate) mod origin;
mod recovery;
pub(crate) mod replay;
#[cfg(test)]
pub(crate) use replay::replay_path_with_authorities;
pub use replay::{
    Coverage, Expected, Identities, Replayed, ReplayedLog, replay, replay_path, replay_path_expecting,
    replay_path_in_domain, replay_path_with_attested, replay_path_with_trust, replay_with_signer,
};
pub(crate) use replay::{replay_copy_from, replay_path_filling, replay_path_with_authorities_filling};
mod checkpoints;
pub use crate::root_worker::{ClaimAnswer, Later};
use checkpoints::publish::After;
use checkpoints::{Gate, HandoverGate};
pub(crate) mod journal;
mod messages;
pub use messages::{
    AccountPayouts, CheckWait, HandoverRefused, PayoutView, Query, QuoteOrigin, Reissue, ReissueScreening, Request,
    SignedWithdrawal, StreamBody, StreamMsg,
};
mod access;
mod benchmark_schedule;
pub(crate) mod house;
mod log_check;
pub(crate) use log_check::LogCheckSetup;
mod payout_schedule;
#[cfg(test)]
mod payout_tests;
mod payouts;
pub(crate) mod pipeline;
pub(crate) mod prefixes;
mod roots;
mod stamped;
use pipeline::{Batch, Pipeline};
pub use stamped::Stamped;
#[cfg(test)]
pub(crate) mod withdrawal_scenario;
use access::AccessAlerts;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use engine_core::auth::{ClientAuth, Operator};
use engine_core::command::{Command, Sequenced};
use engine_core::deposits::LegacyDeposit;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Millis};
use engine_core::{Engine, Fixed};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{info, info_span, warn};

use crate::benchmarks::BenchmarkSchedule;
use crate::checkpoints::accounting::Accounting;
use crate::clock::Clock;
use crate::feeds;
use crate::feeds::venue::Listings;
use crate::history::derived::Derived;
use crate::log::{LogEntry, LogWriter, SegmentedLog};
use crate::metrics::Metrics;
use crate::sequencer::alerts::{
    BenchmarkAlerts, DeficitAlert, LossAlert, NotesAlert, SourcesAlert, alert_on, reinstated_receipts, resolve_reversal,
};
use crate::snapshot::{Progress, RecoveryBase};
use crate::tee::EnclaveKey;
use crate::trusted_time::TimeGate;

/// Most requests of any kind taken into one batch before it is flushed and answered.
const MAX_BATCH: usize = 1024;

/// How long the drain waits for an in-flight snapshot capture before its final checkpoint, well
/// inside the node's ten-second shutdown grace.
const SHUTDOWN_CAPTURE_WAIT: Duration = Duration::from_secs(5);

pub struct Sequencer {
    /// Test-only: the newest version the node activates on its own, below its operator's (`required::latest_for`), so
    /// a test holds a log before the latest and activates it on a populated book.
    #[cfg(test)]
    pub(crate) activates_up_to: Option<ProtocolVersion>,
    legacy_deposits: BTreeMap<String, LegacyDeposit>,
    legacy_approvals: legacy::Approvals,
    legacy_authorizations: legacy::Authorizations,
    engine: Engine,
    log: LogWriter,
    key: Arc<EnclaveKey>,
    command_link: engine_core::eip712::B256,
    checkpoint_every: u64,
    next_seq: u64,
    last_ts: Millis,
    last_checkpoint: Option<u64>,
    /// The seq the last written checkpoint covers, wherever this process found or wrote it:
    /// `checkpoint` deduplicates against it, so a scheduled and an explicit checkpoint cannot
    /// meet at one seq.
    dedup_checkpoint_seq: Option<u64>,
    chain_id: u64,
    vault: AccountId,
    stream: broadcast::Sender<Arc<StreamMsg>>,
    withdrawals: mpsc::UnboundedSender<SignedWithdrawal>,
    outbox: Vec<Arc<StreamMsg>>,
    clock: Arc<dyn Clock>,
    time: TimeGate,
    /// Commands the engine must accept, waiting for a stamp trusted time admits, each group with what it is for.
    required: Vec<(&'static str, Vec<Command>)>,
    client_auth: ClientAuth,
    access_policy: Option<engine_core::access::AccessPolicy>,
    /// The close-spread ceilings the config's genesis adopts, which an upgrade to `V40` carries
    /// into a legacy log before its activation (see `Sequencer::activate_protocol`).
    close_spread_ceilings: Vec<engine_core::close_spread::CloseSpreadCeiling>,
    /// The alert for house NAV below zero.
    deficit: DeficitAlert,
    /// From `V62`, the alert for a house that has lost money to its clients over the trailing day.
    loss: LossAlert,
    notes_alert: NotesAlert,
    sources_alert: SourcesAlert,
    binary_vol_alert: alerts::BinaryVolAlert,
    /// Benchmark clears already emitted during this process, limited to listed names.
    benchmark_alerts: BenchmarkAlerts,
    access_alerts: AccessAlerts,
    operator: Operator,
    /// The registry's operator in effect at startup, while rotation is off (see `hold_has_signer`).
    registry_operator: Option<crate::checkpoints::RegistryOperator>,
    /// This enclave's release, which takes the daily turns the log assigns `operator` (see `take_turn`).
    turn_release: Option<engine_core::eip712::B256>,
    /// With sealed keys, the generation each `TurnTaken` waits for them to be sealed in.
    turn_sealing: Option<turns::TurnSealing>,
    /// The sealed keys' store, whose release a v3 checkpoint binds while no turn names this node's assignment.
    sealed_keys: Option<std::sync::Arc<crate::tee::sealing::KeyStore>>,
    /// The log check, which `release_payouts` gates signatures on.
    log_check: log_check::LogCheck,
    governance: Option<engine_core::governance::GovernanceConfig>,
    fault_proof: Option<engine_core::operator_faults::FaultProofConfig>,
    sub_account_factory: Option<engine_core::sub_accounts::SubAccountFactory>,
    /// Whether custody is the vault's, as the config says (`SequencerConfig::vault_custody`).
    vault_custody: bool,
    governance_record: Option<watch::Receiver<crate::custody::GovernanceRecord>>,
    /// What holds a checkpoint near the allowed lag `InputProof` names (`checkpoints::inputs`).
    inputs: InputHold,
    metrics: Arc<Metrics>,
    gate: Option<Gate>,
    roots: roots::Roots,
    accounting: Accounting,
    /// Holds commands for a signed, complete publisher attempt before an unpaid rollover's catch-up.
    benchmark_sync: bool,
    benchmark_sync_enabled: bool,
    /// A `benchmark_sync_skipped` episode may be open, until a snapshot applies: from each start, since
    /// the alert outbox keeps an episode an earlier start opened, and from each lifted hold.
    benchmark_sync_skipped: bool,
    benchmark_time_refused: bool,
    benchmark_schedule: watch::Sender<BenchmarkSchedule>,
    benchmark_schedule_dirty: bool,
    benchmark_schedule_pending: bool,
    sealing: Option<crate::snapshot::sealing::Endpoint>,
    progress: Progress,
    command_prefix: [u8; 32],
    prefixes: crate::log::PrefixRing,
    /// The prefix points from where the replay this sequencer recovered from started, which a v3 checkpoint signs
    /// the root of (`log::points`).
    points: crate::log::Points,
    /// The vault signer epoch this key holds, which each command's seal signs: the start's, raised by custody
    /// evidence of a later epoch naming the key; zero with no vault.
    signer_epoch: u64,
    /// The epoch the last command's seal signs, when this key sealed it in the v2 format, which a checkpoint at its
    /// seq signs too.
    tip_seal_epoch: Option<u64>,
    /// The newest commands' derived rows, for the history index and the financing read.
    derived: watch::Sender<crate::history::derived::DerivedRows>,
    /// The history at the newest durable released head, which v2 answers and frames name (`api::signing`).
    history: watch::Sender<Option<engine_wire::Head>>,
    snapshot_base: Option<RecoveryBase>,
    snapshot_work: Vec<crate::checkpoints::Work>,
    snapshot_anchor_work: Option<crate::checkpoints::Work>,
    snapshot_signers: BTreeSet<AccountId>,
    /// Each signer's ML-DSA key the log's seals adopted, as recovery's replay held them, which a rebuild holds a daily
    /// snapshot's signature to (`checkpoints::rebuild`).
    signer_pq_keys: std::collections::BTreeMap<AccountId, engine_wire::PqPublicKey>,
    /// When a recovery cache is next due, and the newest checkpoint not captured, for shutdown.
    captures: snapshots::Captures,
    /// Live mark reporting for the derived marks cache, and the dashboard record fed beside it.
    marks: marks::Marks,
    house: house::Latest,
    /// The thread that syncs the log, once `pipeline_log_syncs` has started one.
    pipeline: Option<Pipeline>,
    /// What checkpoints written in the batch so far wait for its sync to do.
    after_sync: Vec<After>,
    /// The on-chain log-head poster's publish end: the released-head watch, and the rollback
    /// freeze latch the poster sets the moment it detects a rollback — before its `Freeze`
    /// request dequeues — so nothing queued behind the detection is stamped or checkpointed.
    log_heads: Option<crate::log_heads::Publisher>,
    /// A checkpoint waiting for another member to confirm holding its seq, and whether it was
    /// paced: nothing is stamped past that seq until it is written or, paced, given up (`liveness`).
    checkpoint_waits: Option<bool>,
    paced_waits: liveness::PacedWaits,
    /// A handover's stop parked while its final checkpoint waits, and when the wait runs out.
    handover_waits: Option<(tokio::sync::oneshot::Sender<anyhow::Result<()>>, Instant)>,
    /// The log's MACs, ML-DSA seals and signer keys (`journal`).
    journal: journal::Journal,
    /// A catch-up the horizon guard stalled: nothing is stamped before a restart (`alerts::horizon`).
    horizon_stalled: bool,
    /// The passed changes the horizon guard refused, which this process sequences no more (`governance`).
    horizon_held_proposals: BTreeSet<u64>,
}

impl Sequencer {
    /// The sources each market's listing names, and a listing notice pending for it, which the venue feeds hold their
    /// symbols to until the engine first answers them (`feeds::venue::listings`).
    pub(crate) fn listings(&self) -> Listings {
        feeds::venue::listings(&self.engine)
    }

    /// `sequence`, with the stamp also refused for a venue's quote that `quote` names (see
    /// `admitted_ts`), and the quote dropped where the market's listing names its source under another symbol once
    /// the changes due apply (`Sequencer::withholds`).
    /// Error cases:
    /// - the log cannot be written
    /// - the engine rejects a queued required command
    /// - the engine refuses the sequence, which means this sequencer is broken
    fn sequence_stamped(
        &mut self,
        mut cmd: Command,
        quote: Option<(Instant, &QuoteOrigin)>,
    ) -> anyhow::Result<Option<Stamped>> {
        let Some(ts) = self.admitted_ts(quote.map(|(not_after, _)| not_after)) else {
            return Ok(None);
        };
        self.sequence_queued(ts)?;
        if !access::gate_withdrawal(&mut cmd, self.gate.as_ref().map(checkpoints::Gate::admits_withdrawals)) {
            return Ok(None);
        }
        // A turn's first command is its `TurnTaken`, even behind a benchmark hold: it runs no catch-up.
        self.take_turn(ts)?;
        if self.benchmark_sync && !matches!(&cmd, Command::SignedAdmin(req) if req.command.is_benchmark_snapshot()) {
            return Ok(None);
        }
        self.apply_due_changes(ts, &cmd)?;
        if quote.is_some_and(|(_, origin)| self.withholds(&cmd, origin)) {
            return Ok(None);
        }
        let snapshot = matches!(&cmd, Command::SignedAdmin(req) if req.command.is_benchmark_snapshot());
        let Some(events) = self.stamp(ts, cmd)? else {
            // Frozen mid-request: refuse like an unadmitted stamp, dropping the reply.
            return Ok(None);
        };
        if snapshot && events.contains(&Event::AdminApplied) {
            self.benchmark_schedule_pending = false;
            if std::mem::take(&mut self.benchmark_sync_skipped) {
                info!(alert_resolved = "benchmark_sync_skipped", "publisher snapshot installed");
            }
        }
        if self.benchmark_sync && snapshot && events.contains(&Event::AdminApplied) {
            self.benchmark_sync = false;
            info!(alert_resolved = "benchmark_sync_pending", "publisher snapshot installed; sequencing resumed");
            self.sequence_queued(ts)?;
        }
        Ok(Some(events))
    }

    /// Applies one command at `ts`, logs it with its events (`log_command`), signs any approved
    /// withdrawal, and checkpoints on schedule and where an interval closes. The command's span carries
    /// its seq as `id`.
    /// Error cases:
    /// - the log cannot be written
    /// - the engine refuses the sequence, which means this sequencer is broken
    fn stamp_once(&mut self, ts: Millis, cmd: Command) -> anyhow::Result<Stamped> {
        if self.halted() {
            // The common per-command boundary: a rollback that froze sequencing, or a fence that
            // closed, while this request was admitted — mid catch-up, or before its own stamp —
            // refuses here, like an unadmitted stamp, with nothing logged.
            return Ok(Stamped::default());
        }
        let previous_schedule =
            house::set_params_of(&cmd).map(|_| self.engine.params().map(|params| params.rollover.clone()));
        let admin = matches!(&cmd, Command::Admin(_) | Command::SignedAdmin(_) | Command::ApplyProposal(_));
        let previous_benchmarks = admin.then(|| BenchmarkAlerts::listed(&self.engine));
        let sequenced = Sequenced { seq: self.next_seq, ts, cmd };
        let _span = info_span!("command", id = sequenced.seq).entered();
        legacy::check_activation_ledger(&sequenced.cmd, &self.legacy_deposits)?;
        let version = self.engine.protocol_version();
        let events = self.engine.apply(&sequenced).context("sequencer produced an invalid sequence")?;
        self.send_tree_event()?;
        let derived = Derived::of(sequenced.seq, &events, self.engine.take_derived())?;
        let derived = derived.map(|derived| (sequenced.seq, derived));
        #[cfg(test)]
        withdrawal_scenario::before_approval_log(&sequenced, &events)?;
        self.accounting.apply(&sequenced.cmd, &events)?;
        self.progress.genesis.command(&sequenced, &events);
        house::note_params(&mut self.progress.params_seq, &sequenced, &events);
        if self.engine.protocol_version() != version {
            self.progress.activations.push((self.engine.protocol_version(), sequenced.seq));
        }
        if !self.engine.deposit_finality_enabled()
            && let Some(deposit) = LegacyDeposit::from_command(&sequenced.cmd, &events)
        {
            self.legacy_deposits.insert(deposit.chain_ref.clone(), deposit);
        }
        self.legacy_approvals.observe(&self.engine, &sequenced, &events, true);
        let reinstated = reinstated_receipts(&sequenced.cmd, &events);
        self.access_alerts.note(&self.engine, &sequenced.cmd, &events);
        self.report_marks(&sequenced);
        self.log_check.applied(sequenced.seq, sequenced.ts, &events);
        self.next_seq += 1;
        self.last_ts = ts;
        self.note_trace(&sequenced, &events);
        let stamped = self.log_command(sequenced, events, derived.as_ref().map(|(_, rows)| rows))?;
        let events: &[Event] = &stamped;
        if let Some((seq, derived)) = derived {
            self.derived.send_modify(|kept| kept.keep(seq, derived));
        }
        if let Some(previous) = previous_schedule.filter(|_| events.contains(&Event::AdminApplied)) {
            self.note_benchmark_schedule(previous);
        }
        self.metrics.commands.inc();
        self.metrics.access_pending_deposits.set(self.engine.pending_deposits().len() as i64);
        self.note_unsigned(events);
        for (event_index, event) in events.iter().enumerate() {
            alert_on(event);
            self.benchmark_alerts.note(event);
            self.metrics.record(event);
            if let Event::WithdrawalApproved { account, amount, nonce } = event {
                if let Some(approval) = self.engine.withdrawal_approval(*account, *nonce).copied() {
                    if let Some(gate) = &mut self.gate {
                        gate.payouts.insert((*account, *nonce), payouts::Payout::new(approval, event_index));
                        gate.schedule.insert((approval.approved_seq, event_index), (*account, *nonce), true);
                        gate.unproved.insert((*account, *nonce));
                        gate.unregistered.insert((*account, *nonce));
                    } else {
                        self.sign_mock_payout(approval)?;
                    }
                } else if let Some(gate) = &mut self.gate {
                    gate.pending.push((
                        self.engine.last_seq().expect("applied command has a seq"),
                        *account,
                        *amount,
                        *nonce,
                    ));
                } else {
                    self.sign_withdrawal(*account, *amount, *nonce)?;
                }
            }
        }
        reinstated.iter().for_each(|chain_ref| resolve_reversal(chain_ref));
        if let Some(previous) = previous_benchmarks.filter(|_| events.contains(&Event::AdminApplied)) {
            self.benchmark_alerts.retain_listed(&self.engine, &previous);
        }
        self.note_alerts();
        self.loss.note(self.engine.house_loss_level(), || self.engine.house_loss().map_or(Fixed::ZERO, |r| r.loss));
        if self.last_checkpoint != self.engine.last_seq()
            && (self.next_seq.is_multiple_of(self.checkpoint_every)
                || self.tip_closes_interval()
                || self.marker_due()
                || (self.gate.is_some()
                    && events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. }))))
        {
            self.paced_checkpoint()?;
        }
        Ok(stamped)
    }
}

pub(crate) mod alerts;
pub(crate) mod genesis;
mod governance;
mod liveness;
mod snapshots;
pub use genesis::{GenesisProgress, carried_genesis_commands, genesis_commands};
mod quotes;
mod required;
pub(crate) mod turns;

#[cfg(test)]
mod batch_tests;
#[cfg(test)]
mod checkpoint_tests;
#[cfg(test)]
pub(crate) mod fixture_tests;
#[cfg(test)]
mod margin_tests;
#[cfg(test)]
mod metrics_tests;
#[cfg(test)]
mod pace_tests;
#[cfg(test)]
pub(crate) mod recovery_scale;
#[cfg(test)]
mod resting_bench;
#[cfg(test)]
mod rollover_tests;
#[cfg(test)]
mod seeded;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod wait_bench;
