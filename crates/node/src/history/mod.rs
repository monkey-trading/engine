//! This module stores each account's history and serves it in pages. The history holds the account's events in the
//! verified log, with the rows that each command derives (`derived`).
//!
//! A page lists an account's events newest first, and its `before` and `after` cursors are exclusive. The index
//! takes one of two forms:
//!
//! - The legacy index is one SQLite file (`store`). The node uses it when snapshots are not enabled.
//! - The authenticated index stores history in a Jellyfish Merkle tree (`authenticated`). The node uses it when
//!   snapshots are enabled.
//!
//! # The authenticated index
//!
//! Each complete version of the authenticated index has a head, which identifies an immutable version of the tree.
//! The history owner signs a head only at the points that `runtime` describes, and a signed head can be checked on
//! its own. Each account's events sit at consecutive ranks in dense lists, one list for
//! every kind together and one for each kind. A point proof establishes every event that a page returns,
//! including the lookahead event that shows whether an older page follows. Each update is proved exactly, so it
//! cannot change a value it does not touch.
//!
//! A generation is one store of the authenticated index, built from the log. `reader` says which failed reads mark a
//! generation damaged. A damaged generation's pages are withheld until the history owner (`runtime`) publishes a
//! fresh generation, which it builds from the authenticated log. A supervisor runs the history owner.
//!
//! Readiness checks only the index's fixed metadata, not every SQLite page that nothing has read yet. Damage to a
//! payload that nothing has read is found by the first query that depends on it. That query fails rather than
//! return an incomplete result. A legacy index still runs its full physical integrity scan, and a migration never
//! certifies the legacy index's SQL rows.
//!
//! A paired recovery cache holds a checkpoint's engine, the log catalog's recovery boundary at that checkpoint, and a
//! complete history head at or before it (`snapshot::paired`). A valid restart from such a cache replays and verifies
//! the log from that boundary on, without loading the earlier index or catalog.
//!
//! # The legacy index
//!
//! TODO: Without snapshots, the legacy SQLite index sits on the host's disk. The host can rewrite the file between
//! runs and during one. SQLite reads the file in defensive mode and rejects a schema that this code did not
//! create. That limits what a rewritten file can make SQLite run, but the rows themselves are not checked.
//!
//! The startup check compares one command, the last that the index has indexed. The index is therefore rebuilt after
//! the log is rolled back, truncated or replaced by another log. It is not rebuilt after a log forged to end with
//! the index's last command. A host able to forge the log can rewrite the index anyway. Each event served states its
//! place in the log, where anyone can check it. The authenticated index limits both risks, the forged log and the
//! rewritten index.
//!
//! This module does not hold the history of each market's mark. `marks` holds that cache.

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

/// The name of the legacy index's SQLite file in `history.dir`. SQLite writes its `-wal` and `-shm` files beside it.
pub const INDEX_FILE: &str = "history.sqlite";
/// The number of inputs that can wait between the log feed and the index, 1,024. It bounds the legacy writer's queue
/// of commands and the authenticated owner's input channel. It is also the most inputs that one of the owner's turns
/// receives, and a full turn is how the owner tells that its input runs ahead of it.
const QUEUE: usize = 1024;

/// A request for one page of an account's history: the account, an optional kind filter, the exclusive `before`
/// and `after` cursors, and the page size.
pub struct PageQuery {
    pub account: AccountId,
    pub kind: Option<String>,
    pub before: Option<Offset>,
    pub after: Option<Offset>,
    pub limit: usize,
}

impl PageQuery {
    /// Checks the query for the caller's mistakes. The check runs before any proof, so a bad query cannot cause a
    /// proof error that marks a healthy generation as damaged.
    /// Error cases:
    /// - the page size is outside 1 to 200
    /// - the kind filter is not a known event kind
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
    /// The cursor to pass as `before` for the next, older page. It is `None` when no older event matches.
    pub next: Option<Offset>,
    /// The timestamp, in milliseconds since the epoch, at which the index's history begins. It is the newest indexed
    /// command's timestamp less `history.retention`. The index holds every event from this time on, and none before it.
    /// It is `None` until the index holds a command.
    pub retained_from_ms: Option<Millis>,
}

/// An account event and where it sits in the log.
#[derive(Debug, PartialEq, Serialize)]
pub struct HistoryEvent {
    /// The seq of the command that produced the event, and the event's index among that command's
    /// events, written `<seq>:<index>`.
    pub cursor: Offset,
    /// The command's timestamp, in milliseconds since the epoch, which the sequencer assigned.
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
    /// Whether the index has indexed every command that the log held at startup. Readers wait for it.
    ready: watch::Sender<bool>,
    /// The seq of the last command that the log held at startup, while the index has not yet indexed it.
    ready_at: Option<u64>,
    /// The first command the index has not indexed.
    resume_at: Offset,
}

/// The legacy index, opened but not yet checked against the log that recovery is about to replay. As recovery reads
/// the log, it passes each entry to `observe`, and `finish` then resumes the index or rebuilds it.
pub struct HistoryCheck {
    dir: PathBuf,
    retention_ms: Millis,
    /// The index and the last command it indexed, or why it must be rebuilt.
    opened: anyhow::Result<(Writer, Option<CommandEntry>)>,
    /// Whether the log holds the last command that the index indexed, unchanged. It is `None` until recovery has read
    /// the log as far as that command's seq.
    found: Option<bool>,
    /// Where an index that holds nothing, or that is discarded, starts reading the log. This is the log's start,
    /// unless the log's oldest segments have left the host (`HistoryPlan::fresh_from`).
    fresh_from: Offset,
}

impl History {
    /// Returns the history backed by the authenticated owner, `runtime`. The caller installs it only after the
    /// read-only recovery and the external custody preflight.
    pub(crate) fn authenticated(runtime: runtime::Runtime) -> Self {
        Self { backend: Backend::Authenticated(Box::new(runtime)) }
    }

    /// Records `tip`, the last command in the log at startup. Queries succeed only once the index has indexed that
    /// command.
    pub fn catch_up_to(&mut self, tip: Option<u64>) {
        match &mut self.backend {
            Backend::Legacy(history) => history.catch_up_to(tip),
            Backend::Authenticated(history) => history.catch_up_to(tip),
        }
    }

    /// Returns where the index's feed resumes, which is after the last indexed command. For the authenticated
    /// index, the offset is the entry after that command at the same seq. The feed therefore still delivers the
    /// log's later entries at that seq, such as a checkpoint.
    pub fn resume_at(&self) -> Offset {
        match &self.backend {
            Backend::Legacy(history) => history.resume_at(),
            Backend::Authenticated(history) => history.resume_at(),
        }
    }

    /// Returns a reader of the index. The reader has the same shape for the legacy SQL index and for the
    /// authenticated index, whose immutable versions are verified by proofs.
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

    /// Returns the endpoint through which optional checkpoint captures reach the authenticated owner, in causal
    /// order with the history. Returns `None` for the legacy index, which receives no captures.
    pub(crate) fn sealing(&self) -> Option<crate::snapshot::sealing::Endpoint> {
        match &self.backend {
            Backend::Legacy(_) => None,
            Backend::Authenticated(history) => Some(history.endpoint()),
        }
    }

    /// Returns a handle that stops the authenticated owner at its next check, which falls between two inputs or two
    /// updates. Returns `None` for the legacy index, which has no such handle.
    pub(crate) fn stopper(&self) -> Option<runtime::Stopper> {
        match &self.backend {
            Backend::Legacy(_) => None,
            Backend::Authenticated(history) => Some(history.stopper()),
        }
    }

    /// Runs the history owner and its feed until shutdown. A supervisor runs the owner, which receives each command's
    /// derived rows from `deriver`.
    /// Error cases:
    /// - for the authenticated index, a source read, a proof, a required update, a repair or the workers'
    ///   supervision fails
    /// - for the legacy index, the feed or the writer fails (`LegacyHistory::run`)
    /// - a command's derived rows cannot be found (`Deriver::rows`)
    pub(crate) async fn run(self, feed: Feed, deriver: Deriver) -> anyhow::Result<()> {
        match self.backend {
            Backend::Legacy(history) => (*history).run(feed, deriver).await,
            Backend::Authenticated(history) => (*history).run(feed, deriver).await,
        }
    }
}

impl LegacyHistory {
    /// Records `tip`, the last command in the log that recovery replayed. `HistoryCheck` saw the same pass over the
    /// log. Readers are let in once the index has indexed that command. An index that has already indexed it lets them
    /// in at once.
    pub fn catch_up_to(&mut self, tip: Option<u64>) {
        self.ready_at = tip.filter(|tip| *tip >= self.resume_at.seq);
        if self.ready_at.is_none() {
            self.ready.send_replace(true);
            info!(?tip, "history index holds the log's tip");
        }
    }

    /// Returns where the index resumes, which is the first command it has not indexed.
    pub fn resume_at(&self) -> Offset {
        self.resume_at
    }

    /// Returns a reader of this index.
    pub fn reader(&self) -> Reader {
        self.reader.clone()
    }

    /// Indexes every command that `feed` yields until the sequencer stops. Readers are let in once the index has
    /// indexed the tip that `catch_up_to` recorded.
    ///
    /// A blocking thread does the writing, so neither a slow disk nor a long catch-up holds up the sequencer. The
    /// feed reads from the log on disk any entry that the live channel drops meanwhile.
    /// Error cases:
    /// - the feed fails (see `Feed::next`)
    /// - the writer fails (see `Writer::run`) or panics
    /// - the writer stops while the feed still runs
    pub(crate) async fn run(self, mut feed: Feed, deriver: Deriver) -> anyhow::Result<()> {
        // An aborted task drops this guard, which stops any replay that the writer runs for derived rows.
        let stop = StopOnDrop(Default::default());
        let deriver = deriver.stopped_by(stop.0.clone());
        let (tx, rx) = mpsc::channel(QUEUE);
        let (writer, ready, ready_at) = (self.writer, self.ready, self.ready_at);
        let mut written = spawn_blocking(move || writer.run(rx, deriver, ready, ready_at));
        let forward = async move {
            while let Some(msg) = feed.next().await? {
                // A closed queue means that the writer stopped. The writer's result says why.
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
    /// Opens the legacy index in `cfg.dir`, creating it if it is missing. The index is then checked against the log
    /// that recovery replays next (see `finish`).
    ///
    /// The index is left for `finish` to discard when:
    ///
    /// - its file is damaged;
    /// - it holds another schema;
    /// - its rows were pruned under a retention other than the one `cfg` gives.
    ///
    /// Finish the check before recovery writes to the log.
    /// Error cases:
    /// - the retention is invalid
    /// - no index was on disk, and a new one cannot be opened (see `Writer::open`)
    #[cfg(test)]
    pub fn open(cfg: &HistorySection) -> anyhow::Result<Self> {
        Self::open_with(cfg, true)
    }

    /// Opens the index in the same way as `open`, but checks the file's integrity only when `integrity` is set (see
    /// `Writer::open_with`).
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
        // With no index on disk, there is nothing to discard. A new index that cannot be opened is therefore an
        // error.
        let opened = match opened {
            Err(e) if !found_file => return Err(e),
            opened => opened,
        };
        Ok(Self { dir: cfg.dir.clone(), retention_ms, opened, found: None, fresh_from: Offset::start_of(0) })
    }

    /// Returns this check, in which an index that holds nothing, or that is discarded, reads the log from `from`.
    pub(crate) fn fresh_from(self, from: Offset) -> Self {
        Self { fresh_from: from, ..self }
    }

    /// Records the next entry of the log that recovery reads.
    pub fn observe(&mut self, entry: &LogEntry) {
        if let (LogEntry::Command(command), Ok((_, Some(last)))) = (entry, &self.opened)
            && command.sequenced.seq == last.sequenced.seq
        {
            // The command counts as the same however its seal is spelt, in the same way as the command prefix
            // reads it.
            self.found = Some(crate::log::same_command(command, last));
        }
    }

    /// Returns the history. The index resumes after the last command it indexed when the observed log holds that
    /// command unchanged.
    ///
    /// The index is discarded with a Warning alert, and rebuilt from `fresh_from`, when:
    ///
    /// - `open` found it damaged, of another schema, or pruned under another retention;
    /// - the log does not hold its last command unchanged;
    /// - its last command comes more than one seq before `fresh_from`.
    ///
    /// `fresh_from` is the start of the log, unless the log's oldest segments have left the host. An index that
    /// holds nothing also starts there. A power loss can leave the index ahead of the log. A log that is rolled
    /// back, truncated or replaced does the same. A log forged to end with the index's last command passes (see the
    /// module's TODO).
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
            // The commands in between are past the retention, and the snapshot that holds their rows may have left
            // the host.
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

/// Returns the account that `event` belongs to, or `None` for an event that identifies no account.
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
        Event::RequestRefused { account, .. }
        | Event::ReissueQueued { account, .. }
        | Event::ReissueRefused { account, .. } => Some(*account),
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

/// Writes a legacy index at `path` that holds `command`, with `rows` as the command's derived rows. A test of a
/// read uses it.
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
