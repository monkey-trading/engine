//! On-chain checkpoint commitments, replay protection, and collateral reconciliation.
//!
//! While the vault's signer is retired the vault takes no checkpoint, so the sequencer signs none
//! (`checkpoint_withheld`, cause `signer_retired`), no uncredited deposit's catch-up deadline starts,
//! and sequencing goes on. Once the timelock installs this enclave's key again, a new signer epoch
//! begins, the next checkpoint carries the whole state, so the retirement leaves no backlog, though the
//! store refuses it once the retirement outlasts its interval cap (#2057), and each
//! unpaid authorization still usable is signed again in that epoch (`sequencer::payouts`); another key
//! stops the node with `checkpoint_conflict`. A node does not start while the signer is retired
//! (`setup`).

pub(crate) mod accounting;
pub(crate) mod history;
pub(crate) mod minter_schedule;
pub(crate) use history::{Prior, accepted_history, accepted_history_over_gaps};
mod lifecycle;
pub(crate) use lifecycle::{APPROVAL_PAGE_SIZE, AcceptedCheckpoint, ApprovalRegistry, Observation, SignerHistory};
pub use lifecycle::{ApprovalId, ApprovalStatus, LifecycleEvidence};
mod relayer_gas;
pub(crate) use relayer_gas::RelayerGas;
mod rpc;
pub(crate) mod setup;
pub(crate) mod signature;
pub(crate) mod store;
pub(crate) mod strikes;
mod times;
pub(crate) use rpc::{CheckpointRpc, Superseded, Takeover};
pub use times::CheckpointTimes;
pub(crate) use times::{TIMES_PER_READ, TimesRegistry};
mod chain;
pub(crate) use chain::{Assigned, CheckpointChain, CurrentRelease, HandoverSource, RegistryOperator, ScheduledTurn};

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::Fixed;
use engine_core::eip712::B256;
use engine_core::staking::UsdcUnits;
use engine_core::types::AccountId;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{Instrument, debug, error, warn};

use crate::checkpoints::accounting::Accounting;
use crate::log::{Checkpoint, CheckpointDomain};
use crate::sequencer::Request;

/// A signed checkpoint and the custody liabilities its replayed state carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Work {
    pub checkpoint: Checkpoint,
    pub liabilities: Fixed,
    pub deposits: u64,
    /// USDC base units the engine has allocated to stakers across closed epochs; the vault cannot
    /// legitimately have paid more than this. Logs written before distributions existed carry no
    /// value; they had none.
    #[serde(default)]
    pub distributed: UsdcUnits,
    pub authorized: Fixed,
    pub coverage: DepositCoverage,
}

/// Historical accounting is replayed unchanged; modern count coverage needs sequenced chain proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DepositCoverage {
    Historical,
    AwaitingCanonicalScan,
    Canonical,
}

impl Work {
    /// Captures custody accounting without traversing engine accounts or credited references.
    pub(crate) fn capture(checkpoint: Checkpoint, accounting: Accounting, engine: &engine_core::Engine) -> Self {
        let (deposits, coverage) = if engine.deposit_finality_enabled() {
            engine
                .custody_deposit_coverage()
                .map_or((accounting.deposits, DepositCoverage::AwaitingCanonicalScan), |count| {
                    (count, DepositCoverage::Canonical)
                })
        } else {
            (accounting.deposits, DepositCoverage::Historical)
        };
        let distributed = engine.staking().map_or(UsdcUnits(0), |staking| staking.distributed);
        Self {
            checkpoint,
            liabilities: accounting.liabilities,
            deposits,
            distributed,
            authorized: accounting.unpaid(),
            coverage,
        }
    }

    /// Whether signing now can produce work with a provable credited prefix: never while a
    /// reorganisation may be half applied (`Accounting::reorganising`).
    pub(crate) fn can_capture(accounting: Accounting, engine: &engine_core::Engine) -> bool {
        !accounting.reorganising
            && (!engine.deposit_finality_enabled()
                || engine.custody_deposit_coverage().is_some()
                || Self::empty_prefix(
                    accounting.deposits,
                    accounting.liabilities,
                    accounting.unpaid(),
                    engine.staking().map_or(UsdcUnits(0), |staking| staking.distributed),
                ))
    }

    /// No allocated custody liability can depend on the identity of a receipt in an empty prefix.
    fn empty_prefix(deposits: u64, liabilities: Fixed, authorized: Fixed, distributed: UsdcUnits) -> bool {
        deposits == 0 && liabilities == Fixed::ZERO && authorized == Fixed::ZERO && distributed == UsdcUnits(0)
    }

    /// An empty ledger has the exact empty credited prefix independently of a custody scan.
    pub(crate) fn has_proven_prefix(&self) -> bool {
        self.coverage != DepositCoverage::AwaitingCanonicalScan
            || Self::empty_prefix(self.deposits, self.liabilities, self.authorized, self.distributed)
    }

    /// Refuses restored signatures that could become an irreconcilable finalized checkpoint.
    /// Writable recovery runs it on the finalized anchor and on every outstanding recovered signature
    /// before the log opens for append or history is created or repaired, rather than serving
    /// permanently paused: a later scan cannot prove an older immutable root's prefix. Read-only
    /// `engine replay` still audits such a log. Resuming it needs a fresh deployment or a separately
    /// verified operator migration: deleting the log does not reset the vault's accepted checkpoint,
    /// and the node infers no migration proof.
    /// Error cases:
    /// - a nonempty modern checkpoint lacks its original canonical receipt coverage
    pub(crate) fn validate_recovery_prefix(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.has_proven_prefix(),
            "recovered checkpoint at seq {} has a nonempty unproven custody prefix; \
             later scans cannot authenticate that immutable prefix: preserve this prelaunch log \
             for audit and use a fresh deployment or an explicitly verified operator migration",
            self.checkpoint.seq
        );
        Ok(())
    }

    /// Whether this work carries `accounting`'s liabilities and approvals and, unless sequenced
    /// chain proof counted them, its deposits.
    pub(crate) fn matches_accounting(&self, accounting: Accounting) -> bool {
        self.liabilities == accounting.liabilities
            && self.authorized == accounting.unpaid()
            && (self.coverage == DepositCoverage::Canonical || self.deposits == accounting.deposits)
    }
}

/// Durable work registered by its sequencer before bounded queue admission.
pub(crate) type Registry = Arc<Mutex<BTreeMap<u64, Work>>>;

/// The latest commitment and collateral, read at one canonical block hash.
#[derive(Clone, Debug)]
pub(crate) struct VaultState {
    pub height: u64,
    pub signer: engine_core::types::AccountId,
    pub checkpoint: Option<(u64, String)>,
    pub balance: Fixed,
    pub deposits: u64,
    /// USDC the vault's deposits brought in, house deposits and booked surpluses included.
    pub deposited: Fixed,
    /// USDC the vault has paid out in staker distributions; the engine's ledger holds the
    /// liabilities, and this explains what has left the vault since.
    pub distributions_paid: Fixed,
}

/// The vault's latest checkpoint, as a claim sees it, and the checkpoint its exit proves against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatestCheckpoint {
    pub seq: u64,
    /// Whether a claim can prove against it: the signer that recorded it is still in force, neither
    /// replaced nor retired.
    pub claimable: bool,
    /// When its challenge window ends, from which a claim proven against it pays, while it is claimable; none
    /// from an adapter with no checkpoint store.
    pub payable_from: Option<u64>,
    /// The checkpoint the vault's exit proves against: its `exitSeq` once the exit has started, before it the latest
    /// checkpoint past its challenge window; none when there is none, the read failed, or the adapter has no store.
    pub exit_seq: Option<u64>,
    /// The newest checkpoint past its challenge window that a claim can prove against, with when that window ended
    /// in Unix seconds: from it the vault pays a claim proven against it, whatever checkpoints followed. None when
    /// there is none, no claim can prove against it under the signer in force, or its time could not be read.
    pub past_window: Option<(u64, u64)>,
}

/// Latest inclusion is progress; only final custody-policy state authorizes signature release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Latest,
    Finalized,
}

/// How the vault's collateral compared with the checkpoint's ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// No finalized ledger comparison is available; preserves the preceding reconciliation verdict.
    Unvalidated,
    /// The finalized checkpoint's nonempty custody prefix has no sequenced canonical receipt
    /// coverage, so its credits cannot be compared with the vault: withdrawals pause until a
    /// newer finalized checkpoint proves coverage. Signing continues, as that checkpoint is the
    /// way out.
    Unproven,
    /// Balance plus paid distributions equals the ledger and the deposit counts match.
    Healthy,
    /// Routine catch-up: the vault counts deposits the ledger has not credited yet, with the
    /// compensated collateral still at or above the ledger.
    Pending,
    /// The ledger and the vault disagree; withdrawals pause and no further checkpoint posts.
    Diverged,
}

#[derive(Debug)]
pub(super) struct Conflict(&'static str);

impl std::fmt::Display for Conflict {
    /// The commitment invariant that failed.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for Conflict {}

/// Supervised checkpoint worker; work is durable in the log before it reaches this queue.
pub(crate) struct Poster<R> {
    pub chain: R,
    pub registry: Option<Registry>,
    pub domain: CheckpointDomain,
    pub signer: engine_core::types::AccountId,
    pub retry: Duration,
    /// How long the first deposit the finalized checkpoint has not credited may stay uncredited.
    pub pending_deposits_critical_after: Duration,
    /// Whether the `checkpoint_withheld` episode for a diverged collateral view is open, so only
    /// the post that ends it logs the resolve.
    pub post_withheld: std::sync::atomic::AtomicBool,
    /// The alert episodes the reconciliation has raised, so a clear check logs no resolution.
    pub episodes: crate::episodes::Episodes,
    /// The relayer's gas balance, watched when `[checkpoints.relayer_gas]` is set.
    pub relayer_gas: Option<RelayerGas>,
    /// Set once a strike retires this node's signer (`strikes`), which the API reads to admit no client request.
    pub struck: crate::limits::StrikeFreeze,
}

impl<R: CheckpointChain> Poster<R> {
    /// Checks the chain anchor before recovery opens the log for writing or binds any listener.
    /// Error cases:
    /// - reading fails, the authorized signer differs, or the log does not contain the posted root
    pub async fn startup(&self, anchor: Option<&Checkpoint>) -> anyhow::Result<()> {
        let at = self.chain.observe(View::Finalized, &[]).await?;
        at.validate(&[])?;
        let state = &at.state;
        ensure!(state.signer == self.signer, "vault signer differs from this enclave; signer recovery is required");
        if let Some((seq, root)) = &state.checkpoint {
            let cp = anchor.context("log is shorter than the latest posted checkpoint")?;
            ensure!(cp.seq == *seq && cp.root == *root, "log differs from the latest posted checkpoint at seq {seq}");
            // An anchor the log holds no entry for carries no signature (#595): the vault's record of
            // the checkpoint authenticates it below, as it does a signed one.
            match cp.signature.is_empty() {
                true => ensure!(cp.domain.is_none_or(|domain| domain == self.domain), "checkpoint domain mismatch"),
                false => signature::verify_domain(cp, self.domain)?,
            }
            let accepted = self.chain.accepted_checkpoints(&at, &[*seq]).await?;
            ensure!(accepted.len() == 1, "vault did not authenticate the posted checkpoint");
            accepted[0].verify(cp)?;
        }
        Ok(())
    }

    /// `startup` for a promoted member, at the latest block, which names its key before the promotion
    /// is final and where the vault's historical authority is not read: the vault's latest checkpoint
    /// must be `anchor`, and that either the checkpoint the promotion fixed, `fixed` (seq and root),
    /// which the promotion's assignment authenticates, or one this key signed.
    /// Error cases:
    /// - reading fails, the vault names another signer, or the anchor is missing, differs from the
    ///   vault's latest, or is neither the promotion's nor signed by this key
    pub(crate) async fn startup_promoted(&self, anchor: Option<&Checkpoint>, fixed: (u64, B256)) -> anyhow::Result<()> {
        let at = self.chain.observe(View::Latest, &[]).await?;
        at.validate(&[])?;
        let state = &at.state;
        ensure!(state.signer == self.signer, "vault signer differs from this enclave; signer recovery is required");
        if let Some((seq, root)) = &state.checkpoint {
            let cp = anchor.context("log is shorter than the latest posted checkpoint")?;
            ensure!(cp.seq == *seq && cp.root == *root, "log differs from the latest posted checkpoint at seq {seq}");
            if cp.signer.parse::<AccountId>()? == self.signer {
                signature::verify_domain(cp, self.domain)?;
            } else {
                ensure!(
                    (cp.seq, cp.root.parse::<B256>()?) == fixed,
                    "the vault's latest checkpoint at seq {seq} is neither the promotion's nor this key's"
                );
            }
        }
        Ok(())
    }

    /// Posts checkpoints in log order, retries transport failures, and reports withdrawal health.
    /// Error cases:
    /// - the sequencer disappears, or the chain exposes an incompatible checkpoint/signer
    #[cfg(test)]
    pub async fn run(self, rx: mpsc::Receiver<Work>, tx: mpsc::Sender<Request>) -> anyhow::Result<()> {
        self.run_with_recovery(rx, tx, Vec::new()).await
    }

    /// Restores the durable signed tail before accepting newly sequenced checkpoints.
    /// Error cases:
    /// - the sequencer disappears or authenticated chain state conflicts
    #[cfg(test)]
    pub async fn run_with_recovery(
        self,
        rx: mpsc::Receiver<Work>,
        tx: mpsc::Sender<Request>,
        recovery: Vec<Work>,
    ) -> anyhow::Result<()> {
        self.run_with_approvals(rx, tx, recovery, Default::default(), Default::default()).await
    }

    /// `run_after_strikes` from no reads of the strikes.
    /// Error cases:
    /// - as `run_after_strikes`
    #[cfg(test)]
    pub async fn run_with_approvals(
        self,
        rx: mpsc::Receiver<Work>,
        tx: mpsc::Sender<Request>,
        recovery: Vec<Work>,
        approvals: ApprovalRegistry,
        times: TimesRegistry,
    ) -> anyhow::Result<()> {
        self.run_after_strikes(rx, tx, recovery, approvals, times, strikes::StrikeWatch::default()).await
    }

    /// Polls bounded pages of replay-registered approvals while extending the checkpoint chain, and reads the
    /// times of the checkpoints `times` names at each finalized observation. Its reads of the strikes go on from
    /// `strikes`, what a promoted member's wait for its promotion's finality read (`await_final_watching_strikes`), so
    /// a strike that wait paged is not paged again.
    /// Error cases:
    /// - the sequencer disappears, registry is poisoned, or two observations in a row conflict
    pub(crate) async fn run_after_strikes(
        self,
        mut rx: mpsc::Receiver<Work>,
        tx: mpsc::Sender<Request>,
        recovery: Vec<Work>,
        approvals: ApprovalRegistry,
        times: TimesRegistry,
        mut strikes: strikes::StrikeWatch,
    ) -> anyhow::Result<()> {
        let mut approval_cursor = None;
        let mut queued = VecDeque::from(recovery);
        let mut dead = supersede::Dead::default();
        let mut latest = None;
        // The final checkpoint the worker last dropped the checkpoints no chain from it reaches by (`admit`).
        let mut settled: Option<Checkpoint> = None;
        let mut uncredited = None;
        // A conflict from one observation, not yet repeated by a fresh one.
        let mut unconfirmed = false;
        let mut timer = interval(self.retry);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut gas_read: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                work = rx.recv(), if queued.len() < 64 => match work {
                    Some(work) => self.admit(work, settled.as_ref(), &mut queued, &mut dead)?,
                    None => return Ok(()),
                },
                _ = timer.tick() => {
                    if gas_read.is_none_or(|at| at.elapsed() >= relayer_gas::READ_EVERY) {
                        gas_read = Some(tokio::time::Instant::now());
                        self.check_relayer_gas().await;
                    }
                    self.watch_strikes(&mut strikes).await;
                    // A strike retired this node's key: none of its checkpoints can post, and the next signer resumes
                    // from the vault's checkpoint, so the worker drops its work, and no conflict stops the frozen node.
                    if self.struck.is_set() {
                        (queued, latest, settled) = (VecDeque::new(), None, None);
                        continue;
                    }
                    let work = queued.front().or(latest.as_ref());
                    let Some(work) = work else { continue };
                    let registered = self.registry.as_ref().map(|registry| registry.lock()
                        .map(|work| work.values().cloned().collect::<Vec<_>>())
                        .map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned")))
                        .transpose()?.unwrap_or_default();
                    let mut known: Vec<&Work> = queued.iter().chain(registered.iter()).collect();
                    if let Some(latest) = latest.as_ref() { known.push(latest); }
                    // Identity belongs to context, not event fields: alert fields key episodes.
                    let span = tracing::info_span!("checkpoint", checkpoint_seq = work.checkpoint.seq,
                        checkpoint_root = %work.checkpoint.root, latest_seq = tracing::field::Empty,
                        finalized_seq = tracing::field::Empty);
                    let page = approval_page(&approvals, approval_cursor)?;
                    let result = self.reconcile_lifecycle(work, &known, &page, &mut uncredited).instrument(span.clone()).await;
                    let mut superseded = None;
                    // One read can be torn, its fields answered from either side of a block the endpoint
                    // is still mining, so only a conflict a fresh observation repeats stops the worker.
                    let (posted, health, lifecycle) = match result {
                        Ok((posted, health, lifecycle)) => {
                            // A retired signer or withheld collateral can reconcile successfully
                            // forever after the vault's exit has started; the exit ends the node
                            // regardless of how reconciliation reports.
                            if self.chain.exit_started().await.unwrap_or(false) {
                                let error = anyhow::anyhow!("the vault's exit has started");
                                span.in_scope(|| error!(alert = "vault_exit_started", "no checkpoint can follow the vault's exit: {error:#}"));
                                return Err(error.context("the vault's exit has started, against the latest checkpoint past its window"));
                            }
                            unconfirmed = false;
                            (posted, (health != Health::Unvalidated).then_some(health), lifecycle)
                        }
                        Err(error) if unconfirmed && error.is::<Conflict>() => {
                            span.in_scope(|| error!(alert = "checkpoint_conflict", "refusing to continue: {error:#}"));
                            return Err(error);
                        }
                        Err(error) if error.is::<Superseded>() => {
                            superseded = error.downcast::<Superseded>().ok().map(|superseded| superseded.0);
                            (None, None, None)
                        }
                        Err(error) if self.chain.exit_started().await.unwrap_or(false) => {
                            span.in_scope(|| error!(alert = "vault_exit_started", "no checkpoint can follow the vault's exit: {error:#}"));
                            return Err(error.context("the vault's exit has started, against the latest checkpoint past its window"));
                        }
                        Err(error) => {
                            unconfirmed |= error.is::<Conflict>();
                            self.episodes.raise("checkpoint_post_failed");
                            span.in_scope(|| warn!(alert = "checkpoint_post_failed", "checkpoint remains queued: {error:#}"));
                            // A failed post must not hide a finalized pause or retired signer.
                            let halt = if error.is::<Conflict>() { Ok(None) } else { self.observe_halt(&page).instrument(span.clone()).await };
                            let halt = halt.unwrap_or_else(|error| {
                                span.in_scope(|| debug!("vault halt observation failed: {error:#}"));
                                None
                            });
                            (None, None, halt)
                        }
                    };
                    if lifecycle.is_some() {
                        approval_cursor = page.last().map(|approval| (approval.account, approval.nonce));
                    }
                    let vault_latest = self.vault_checkpoint().await;
                    let evidence = lifecycle.clone();
                    tx.send(Request::CheckpointStatus { posted, latest: vault_latest, health, lifecycle }).await.map_err(|_| anyhow::anyhow!("sequencer stopped"))?;
                    if let Some(evidence) = &evidence {
                        approval_cursor = self
                            .sweep(evidence, &approvals, approval_cursor, posted, health, &tx)
                            .instrument(span.clone())
                            .await?;
                        self.read_times(evidence, &times, &tx).instrument(span.clone()).await?;
                    }
                    if let Some(posted) = posted {
                        let confirmed = known.iter().find(|work| work.checkpoint.seq == posted).map(|work| (*work).clone());
                        while queued.front().is_some_and(|work| work.checkpoint.seq <= posted) { queued.pop_front(); }
                        if let Some(confirmed) = confirmed { latest = Some(confirmed); }
                        if let Some(registry) = &self.registry {
                            registry.lock().map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?
                                .retain(|seq, _| *seq >= posted);
                        }
                        // The chain the final checkpoint is on is the one posted: the other is dropped, here and as it
                        // arrives (`admit`).
                        settled = latest.as_ref().filter(|work| work.checkpoint.seq == posted)
                            .map(|work| work.checkpoint.clone());
                        if let Some(last) = &settled {
                            self.drop_off_chain(last, &mut queued, &mut dead)?;
                        }
                    }
                    if let Some(superseded) = superseded {
                        self.supersede(&superseded, &mut queued, &mut dead, &tx).instrument(span).await?;
                    }
                }
            }
        }
    }
}

mod reconciliation;
mod supersede;
pub(crate) use supersede::Dead;
mod sweep;
use sweep::approval_page;

#[cfg(test)]
mod emissions_scenario;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
pub(crate) mod scenario;
#[cfg(test)]
pub(crate) mod staking_scenario;
#[cfg(test)]
mod tests;
