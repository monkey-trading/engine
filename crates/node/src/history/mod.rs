//! Account history derived from verified log events, served newest first with exclusive cursors.
//! With snapshots enabled, independently signed complete heads authenticate immutable JMT versions.
//! Dense account/kind ordinals and point proofs establish every returned row and lookahead; exact
//! update proofs protect untouched siblings. A bad dependent read withholds the generation until
//! the supervised owner rebuilds a fresh one from the authenticated log.
//!
//! Authenticated readiness checks fixed metadata, not every unread SQLite page. Unread payload
//! damage is diagnosed by the first dependent query, which fails before incomplete success. A
//! legacy index retains its full physical integrity scan; migration never certifies its SQL rows.
//! A valid paired restart verifies the real suffix without hydrating the historical index/catalog.
//!
//! TODO: without snapshots, the legacy SQLite index sits on host disk, which the host can rewrite
//! between runs and during one. SQLite reads it in defensive mode and refuses a schema this code did
//! not create, which bounds what a rewritten file can make it run, but the rows themselves are
//! unchecked. The startup check compares one command, the last the index has taken, so it rebuilds
//! after a log rolled back, truncated, or replaced by another, but not after one forged to end with
//! that same command; a host able to forge the log can rewrite the index anyway. Each event served
//! names its place in the log, where anyone can check it; the authenticated index above bounds both.

mod preflight;
pub(crate) use preflight::HistoryPlan;
pub(crate) mod authenticated;
pub(crate) mod binaries;
pub(crate) mod derived;
mod reader;
mod store;
pub use reader::Reader;
#[cfg(test)]
pub(crate) use reader::transient;
mod kinds;
pub use kinds::KINDS;
pub mod marks;
pub(crate) mod rebuild;
pub(crate) mod runtime;
pub(crate) mod startup;

use std::path::PathBuf;

use anyhow::{Context, anyhow, bail, ensure};
use engine_core::event::Event;
use engine_core::types::{AccountId, Millis};
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::task::spawn_blocking;
use tracing::{info, warn};

use crate::api::Feed;
use crate::config::HistorySection;
use crate::history::derived::{Deriver, StopOnDrop};
use crate::history::store::{Writer, discard};
use crate::log::{CommandEntry, LogEntry, Offset};
use crate::sequencer::StreamBody;

/// The SQLite file of the index, in `history.dir`; SQLite keeps its `-wal` and `-shm` files beside it.
pub const INDEX_FILE: &str = "history.sqlite";
/// Commands queued between the log feed and the index writer.
const QUEUE: usize = 1024;

/// One page's account, filter, exclusive bounds, and size.
pub struct PageQuery {
    pub account: AccountId,
    pub kind: Option<String>,
    pub before: Option<Offset>,
    pub after: Option<Offset>,
    pub limit: usize,
}

impl PageQuery {
    /// Rejects caller mistakes before a proof error can mark a healthy generation as damaged.
    /// Error cases:
    /// - page size or event-kind filter is outside the existing API contract
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!((1..=200).contains(&self.limit), "history page limit must be 1..=200");
        anyhow::ensure!(self.kind.as_deref().is_none_or(|kind| KINDS.contains(&kind)), "unknown history event kind");
        Ok(())
    }
}

/// A page of an account's events, newest first.
#[derive(Debug, PartialEq, Serialize)]
pub struct Page {
    pub events: Vec<HistoryEvent>,
    /// The `before` for the next, older page; `None` when no older event matches.
    pub next: Option<Offset>,
    /// Where the index's history begins: it holds every event from this time on, the time of the newest
    /// command it holds less `history.retention`, and none before it. `None` until it holds a command.
    pub retained_from_ms: Option<Millis>,
}

/// An account event and where it sits in the log.
#[derive(Debug, PartialEq, Serialize)]
pub struct HistoryEvent {
    /// The seq of the command that produced the event, and the event's index among that command's
    /// events, written `<seq>:<index>`.
    pub cursor: Offset,
    /// The command's sequenced time.
    pub ts: Millis,
    #[serde(flatten)]
    pub event: Event,
}

/// The index, checked against the log and ready to catch up.
pub struct History {
    backend: Backend,
}

enum Backend {
    Legacy(Box<LegacyHistory>),
    Authenticated(Box<runtime::Runtime>),
}

struct LegacyHistory {
    writer: Writer,
    reader: Reader,
    /// Set once the index has taken every command the log held at startup; readers wait for it.
    ready: watch::Sender<bool>,
    /// The last command the log held at startup, while the index has yet to take it.
    ready_at: Option<u64>,
    /// The first command the index has not taken.
    resume_at: Offset,
}

/// The index, opened but not yet checked against the log recovery is about to replay: that read
/// hands `observe` each entry as it goes, and `finish` then resumes the index or rebuilds it.
pub struct HistoryCheck {
    dir: PathBuf,
    retention_ms: Millis,
    /// The index and the last command it took, or why it must be rebuilt.
    opened: anyhow::Result<(Writer, Option<CommandEntry>)>,
    /// Whether the log held the last command the index took, unchanged, once its seq was read.
    found: Option<bool>,
    /// Where an index that holds nothing, or is discarded, starts taking the log: the log's start, unless its
    /// oldest segments left the host (`HistoryPlan::fresh_from`).
    fresh_from: Offset,
}

impl History {
    /// Installs the authenticated owner after read-only recovery and external custody preflight.
    pub(crate) fn authenticated(runtime: runtime::Runtime) -> Self {
        Self { backend: Backend::Authenticated(Box::new(runtime)) }
    }

    /// Sets the actual startup command tip that must be indexed before successful queries.
    pub fn catch_up_to(&mut self, tip: Option<u64>) {
        match &mut self.backend {
            Backend::Legacy(history) => history.catch_up_to(tip),
            Backend::Authenticated(history) => history.catch_up_to(tip),
        }
    }

    /// Starts after the indexed command while preserving authenticated physical fences.
    pub fn resume_at(&self) -> Offset {
        match &self.backend {
            Backend::Legacy(history) => history.resume_at(),
            Backend::Authenticated(history) => history.resume_at(),
        }
    }

    /// The same API reader shape serves legacy SQL or proof-verified immutable history.
    pub fn reader(&self) -> Reader {
        match &self.backend {
            Backend::Legacy(history) => history.reader(),
            Backend::Authenticated(history) => history.reader(),
        }
    }

    #[cfg(test)]
    fn is_ready(&self) -> bool {
        match &self.backend {
            Backend::Legacy(history) => *history.ready.borrow(),
            Backend::Authenticated(history) => history.is_ready(),
        }
    }

    /// Connects optional causal checkpoint capture only for the authenticated storage owner.
    pub(crate) fn sealing(&self) -> Option<crate::snapshot::sealing::Endpoint> {
        match &self.backend {
            Backend::Legacy(_) => None,
            Backend::Authenticated(history) => Some(history.endpoint()),
        }
    }

    /// A handle that stops the authenticated owner at a turn boundary; the legacy index has none.
    pub(crate) fn stopper(&self) -> Option<runtime::Stopper> {
        match &self.backend {
            Backend::Legacy(_) => None,
            Backend::Authenticated(history) => Some(history.stopper()),
        }
    }

    /// Runs the supervised history owner and its feed until shutdown, each command's derived rows
    /// from `deriver`.
    /// Error cases:
    /// - authenticated source IO, proof, required update, repair or worker supervision fails
    /// - a command's derived rows cannot be found (`Deriver::rows`)
    pub(crate) async fn run(self, feed: Feed, deriver: Deriver) -> anyhow::Result<()> {
        match self.backend {
            Backend::Legacy(history) => (*history).run(feed, deriver).await,
            Backend::Authenticated(history) => (*history).run(feed, deriver).await,
        }
    }
}

impl LegacyHistory {
    /// Records `tip`, the last command in the log recovery replayed, the same read `HistoryCheck`
    /// saw: readers are let in once the index has taken it, or now when it already has.
    pub fn catch_up_to(&mut self, tip: Option<u64>) {
        self.ready_at = tip.filter(|tip| *tip >= self.resume_at.seq);
        if self.ready_at.is_none() {
            self.ready.send_replace(true);
            info!(?tip, "history index holds the log's tip");
        }
    }

    /// Where the index resumes: the first command it has not taken.
    pub fn resume_at(&self) -> Offset {
        self.resume_at
    }

    /// A reader of this index.
    pub fn reader(&self) -> Reader {
        self.reader.clone()
    }

    /// Takes every command `feed` yields into the index until the sequencer stops, letting readers
    /// in once it has taken the tip `catch_up_to` recorded. A blocking thread writes, so neither a
    /// slow disk nor a long catch-up reaches the sequencer: whatever the live channel drops
    /// meanwhile, the feed reads from the log on disk.
    /// Error cases:
    /// - the feed fails (see `Feed::next`)
    /// - the writer fails (see `Writer::run`) or panics
    pub(crate) async fn run(self, mut feed: Feed, deriver: Deriver) -> anyhow::Result<()> {
        // An aborted task drops this, which stops a replay the writer runs for derived rows.
        let stop = StopOnDrop(Default::default());
        let deriver = deriver.stopped_by(stop.0.clone());
        let (tx, rx) = mpsc::channel(QUEUE);
        let (writer, ready, ready_at) = (self.writer, self.ready, self.ready_at);
        let mut written = spawn_blocking(move || writer.run(rx, deriver, ready, ready_at));
        let forward = async move {
            while let Some(msg) = feed.next().await? {
                // A closed queue means the writer stopped; its result says why.
                if matches!(msg.body, StreamBody::Command(_)) && tx.send(msg).await.is_err() {
                    break;
                }
            }
            anyhow::Ok(())
        };
        tokio::select! {
            forwarded = forward => forwarded?,
            stopped = &mut written => {
                stopped.context("history writer panicked")??;
                bail!("history writer stopped");
            }
        }
        let written = written.await.context("history writer panicked")?;
        drop(stop);
        written
    }
}

impl HistoryCheck {
    /// Opens the index in `cfg.dir`, creating it if missing, to be checked against the log recovery
    /// replays next (see `finish`). An index whose file is damaged or holds another schema, or
    /// whose rows were pruned under another retention than `cfg` gives, is left for `finish` to
    /// discard. Finish the check before recovery writes to the log.
    /// Error cases:
    /// - the retention is invalid
    /// - no index was on disk and a new one cannot be opened (see `Writer::open`)
    #[cfg(test)]
    pub fn open(cfg: &HistorySection) -> anyhow::Result<Self> {
        Self::open_with(cfg, true)
    }

    /// `open`, checking the file's integrity only with `integrity` (see `Writer::open_with`).
    /// Error cases:
    /// - as for `open`
    pub(crate) fn open_with(cfg: &HistorySection, integrity: bool) -> anyhow::Result<Self> {
        let path = cfg.dir.join(INDEX_FILE);
        let retention_ms = cfg.retention_ms().context("history.retention")?;
        let found_file = path.exists();
        let opened = Writer::open_with(&path, retention_ms, integrity).and_then(|(writer, progress)| match progress {
            Some(progress) if progress.retention_ms != retention_ms => Err(anyhow!(
                "its events were pruned under a retention of {} ms, not the {retention_ms} ms history.retention gives",
                progress.retention_ms
            )),
            progress => Ok((writer, progress.map(|progress| progress.command))),
        });
        // With no index on disk there is nothing to discard: a new one that cannot be opened fails.
        let opened = match opened {
            Err(e) if !found_file => return Err(e),
            opened => opened,
        };
        Ok(Self { dir: cfg.dir.clone(), retention_ms, opened, found: None, fresh_from: Offset::start_of(0) })
    }

    /// This check, an index that holds nothing, or is discarded, taking the log from `from`.
    pub(crate) fn fresh_from(self, from: Offset) -> Self {
        Self { fresh_from: from, ..self }
    }

    /// Notes the next entry of the log recovery reads.
    pub fn observe(&mut self, entry: &LogEntry) {
        if let (LogEntry::Command(command), Ok((_, Some(last)))) = (entry, &self.opened)
            && command.sequenced.seq == last.sequenced.seq
        {
            // The same command however its seal is spelt, as the command prefix reads it.
            self.found = Some(crate::log::same_command(command, last));
        }
    }

    /// The index, resumed after the last command it took when the log observed holds that command
    /// unchanged. An index `open` found damaged, of another schema, or pruned under another
    /// retention, or whose last command the log does not hold unchanged, is discarded with a
    /// Warning alert and rebuilt from `fresh_from`, the start of the log unless its oldest segments left the host,
    /// as an index that holds nothing starts; so is one that ends before `fresh_from`. A power loss can leave the index
    /// ahead of the log, and a log rolled back, truncated, or replaced does the same; a log forged to end
    /// with that same command passes (see the module's TODO).
    /// Error cases:
    /// - a discarded index cannot be removed or replaced (see `Writer::open`)
    pub fn finish(self) -> anyhow::Result<History> {
        let path = self.dir.join(INDEX_FILE);
        let (found, fresh_from) = (self.found, self.fresh_from);
        let resumed = self.opened.and_then(|(writer, last)| {
            let Some(last) = last else {
                return Ok((writer, fresh_from));
            };
            let seq = last.sequenced.seq;
            // The commands between are past the retention, and their rows' snapshot may have left the host.
            ensure!(
                seq.saturating_add(1) >= fresh_from.seq,
                "the index ends at seq {seq}, before seq {}, where an index re-derives from the log on the host",
                fresh_from.seq
            );
            match found {
                None => bail!("the log ends before seq {seq}, the last command the index took"),
                Some(false) => bail!("the log holds another command at seq {seq}, the last command the index took"),
                Some(true) => Ok((writer, Offset::start_of(seq + 1))),
            }
        });
        let (writer, resume_at) = match resumed {
            Ok(resumed) => resumed,
            Err(reason) => {
                warn!(
                    alert = "history_index_discarded",
                    dir = %self.dir.display(),
                    "rebuilding the history index from the log: {reason:#}"
                );
                discard(&path)?;
                (Writer::open(&path, self.retention_ms)?.0, fresh_from)
            }
        };
        info!(dir = %self.dir.display(), from = %resume_at, "history index opened");
        let (ready, ready_rx) = watch::channel(false);
        Ok(History {
            backend: Backend::Legacy(Box::new(LegacyHistory {
                writer,
                reader: Reader::new(path, ready_rx),
                ready,
                ready_at: None,
                resume_at,
            })),
        })
    }
}

/// The account an event belongs to, or `None` for an event that names no account.
pub fn account_of(event: &Event) -> Option<AccountId> {
    match event {
        Event::DepositHeld { account, .. } | Event::DepositPending { account, .. } => *account,
        Event::EligibilityAttested { account, .. }
        | Event::EligibilityRejected { account, .. }
        | Event::Deposited { account, .. }
        | Event::DepositRejected { account, .. }
        | Event::WithdrawalApproved { account, .. }
        | Event::WithdrawalQueued { account, .. }
        | Event::WithdrawalQueueUpdated { account, .. }
        | Event::WithdrawalRejected { account, .. }
        | Event::OrderAccepted { account, .. }
        | Event::OrderRejected { account, .. }
        | Event::MultiOrderAccepted { account, .. }
        | Event::MultiOrderRejected { account, .. }
        | Event::OrderCancelled { account, .. }
        | Event::CloseOut { account, .. }
        | Event::BadDebt { account, .. }
        | Event::WriteOffRepaid { account, .. }
        | Event::CorporateDividend { account, .. }
        | Event::CorporateCashInLieu { account, .. }
        | Event::Financing { account, .. }
        | Event::EmissionAllocated { account, .. }
        | Event::Staked { account, .. }
        | Event::Unstaked { account, .. }
        | Event::Slashed { account, .. }
        | Event::StakingRejected { account, .. }
        | Event::DistributionAllocated { account, .. }
        | Event::OperatorShareAllocated { account, .. }
        | Event::OperatorShareWithheld { account, .. }
        | Event::SessionKeyRegistered { account, .. }
        | Event::SessionKeyRevoked { account, .. }
        | Event::SessionKeyRejected { account, .. }
        | Event::PositionLevelsSet { account, .. }
        | Event::PositionLevelTriggered { account, .. }
        | Event::PositionLevelsRemoved { account, .. } => Some(*account),
        Event::CustodyDepositChanged { receipt, .. } | Event::CustodyDepositRejected { receipt, .. } => {
            match receipt.beneficiary {
                engine_core::deposits::DepositBeneficiary::Trader { account } => Some(account),
                engine_core::deposits::DepositBeneficiary::House => None,
            }
        }
        Event::Fill(fill) => Some(fill.account),
        Event::GuaranteedStopFilled(fill) => Some(fill.account),
        Event::BinaryFilled(fill) => Some(fill.account),
        Event::BinaryPayout(payout) => Some(payout.account),
        Event::AwardApproved(approved) => Some(approved.account),
        Event::AwardPaid(paid) => Some(paid.account),
        Event::SubAccountOpened(opened) => Some(opened.account),
        Event::SubAccountRejected(rejected) => Some(rejected.account),
        Event::FundsTransferred(transferred) => Some(transferred.account),
        Event::FundsReceived(received) => Some(received.account),
        Event::TransferRejected(rejected) => Some(rejected.account),
        Event::NotesSubscribed(subscribed) => Some(subscribed.account),
        Event::NotesRedemptionQueued(queued) => Some(queued.account),
        Event::NotesRedeemed(redeemed) => Some(redeemed.account),
        Event::NotesRejected { account, .. } => Some(*account),
        Event::RequestRefused { account, .. } => Some(*account),
        Event::HouseCapitalMoved { .. }
        | Event::CorporateActionScheduled { .. }
        | Event::CorporateEntitlementsCaptured { .. }
        | Event::CorporateSplit { .. }
        | Event::CorporateActionApplied { .. }
        | Event::CorporateActionFailed { .. }
        | Event::FinancingApplied { .. }
        | Event::BenchmarkRateMissing { .. }
        | Event::BenchmarkRateObserved { .. }
        | Event::BenchmarkRateUndated { .. }
        | Event::MarketOpened { .. }
        | Event::MarketClosed { .. }
        | Event::MarketPreOpen { .. }
        | Event::MarketReopened { .. }
        | Event::MarketRolled { .. }
        | Event::StressChanged { .. }
        | Event::HouseLossChanged { .. }
        | Event::PricesRejected { .. }
        | Event::AdminApplied
        | Event::AdminRejected { .. }
        | Event::InputRefused { .. }
        | Event::TraceHorizonRefused { .. }
        | Event::MirroredInputRefused { .. }
        | Event::EmissionPeriodClosed { .. }
        | Event::EmissionPeriodsCancelled { .. }
        | Event::DistributionEpochClosed { .. }
        | Event::DistributionEpochsSkipped { .. }
        | Event::RotationSwitched { .. }
        | Event::OperatorElected { .. }
        | Event::OperatorInstalled { .. }
        | Event::ElectionRejected { .. }
        | Event::ElectionRefused { .. }
        | Event::InstallationRefused { .. }
        | Event::RotationSetAdopted { .. }
        | Event::TurnAssigned { .. }
        | Event::TurnRefused { .. }
        | Event::TurnTaken { .. }
        | Event::TurnTakenRejected { .. }
        | Event::RolledBack(_)
        | Event::RollbackRefused { .. }
        | Event::ProposalScheduled { .. }
        | Event::RestrictionApplied { .. }
        | Event::ProposalRefused { .. }
        | Event::RestrictionLapsed { .. }
        | Event::OperatorFaultProven { .. }
        | Event::OperatorFaultRefused { .. }
        | Event::StateCarried(_)
        | Event::BinaryListed(_)
        | Event::BinarySettled(_)
        | Event::NotesAccrued(_)
        | Event::NoteTermsSet(_)
        | Event::CatchUpDeferred { .. } => None,
    }
}

/// A legacy index at `path` holding `command`, with `rows` as the rows it derived, for a read's test.
#[cfg(test)]
pub(crate) fn index_with_rows(
    path: &std::path::Path,
    retention_ms: Millis,
    command: &CommandEntry,
    rows: engine_core::DerivedOutput,
) {
    let mut writer = Writer::open(path, retention_ms).expect("an index").0;
    writer.write_derived(&[(command, Some(std::sync::Arc::new(rows)))]).expect("written");
}

#[cfg(test)]
mod tests;
