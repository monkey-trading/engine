//! The engine state machine: `apply(sequenced command) -> events`.
//!
//! Single-threaded and deterministic. Time comes only from the sequencer's stamp. This file holds the state; `apply`
//! runs a command's phases in `machine/`; house NAV and the exposure caps set from it live in `house.rs`; per-market state
//! lives in `market.rs`, the engine's constructor and read accessors in `reads.rs`, venue prices and marks in `marks.rs`, funds in
//! `funds.rs`, the rollover's financing in `financing/`, admin in `admin/`, stress levels in `stress.rs`, client
//! request auth in `auth.rs`, session-key registrations and revocations in `session_keys.rs`, orders and pricing in
//! `execution/`, close-outs in `closeout.rs`, markouts in `markouts.rs`, reserved FIFO withdrawals in `withdrawal.rs`,
//! MONKEY staking and USDC distributions in `staking.rs`, and the elected operator key in `election.rs`, and an
//! account's equity and margin in `margin.rs`.

use std::collections::{BTreeMap, BTreeSet};

mod alone;
mod house;
mod margin;
mod reads;
mod sequence;
pub use margin::MarginStanding;
pub use sequence::SequenceError;
mod market;
pub use market::MarketState;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::{AccessDeposit, AccessPolicy, EligibilityClass, HeldDeposit};
use crate::account::Account;
use crate::admin::activation::Migration;
use crate::auth::{ClientAuth, Operator};
use crate::awards::{Award, AwardCap};
use crate::benchmark::BenchmarkHistory;
use crate::binary::BinaryBook;
use crate::carry::{CarryProgress, CarrySource};
use crate::close_spread::PendingCeiling;
use crate::corporate::{CorporateEntitlement, SnapshotSplit};
use crate::deposits::{CustodyCheckpoint, LegacyDeposit, RecordedDeposit, Repayment, ReversedDeposits};
use crate::election::OperatorElection;
use crate::emissions::{EmissionLedger, Emissions, PeriodResult, TokenUnits};
use crate::governance::Governance;
use crate::house_loss::HouseLoss;
pub(crate) use crate::markouts::Markout;
use crate::merkle::state::{Changed, Tree, is_zero};
use crate::notes::SeniorNotes;
use crate::notice::Notice;
use crate::operator_bounds::OperatorBounds;
use crate::operator_faults::OperatorFaults;
use crate::options::Surfaces;
use crate::params::ProtocolParams;
use crate::pre_open::RollbackRecord;
use crate::protocol::ProtocolVersion;
use crate::request_limits::{RequestBuckets, RequestBudgets};
use crate::session_keys::AccountSessionKeys;
use crate::staking::{Staking, UsdcUnits};
pub use crate::stress::{MoveBucket, StressState};
use crate::sub_accounts::{SubAccount, SubAccountFactory};
use crate::toxicity::{MarkoutSpread, ToxicityScore};
use crate::tracked::{TrackedMap, TrackedQueue, TrackedSet};
use crate::turns::DailyTurns;
use crate::types::{AccountId, MarketId, Millis, OrderId};
use crate::volume_tier::AccountVolume;
use crate::withdrawal::{QueuedWithdrawal, WithdrawalApproval};

#[derive(Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct Engine {
    pub(crate) params: Option<ProtocolParams>,
    pub(crate) markets: TrackedMap<MarketId, MarketState>,
    pub(crate) accounts: TrackedMap<AccountId, Account>,
    /// House cash. NAV is this minus clients' unrealised PnL.
    pub(crate) house_cash: Fixed,
    /// Annual benchmark rates in bps, keyed by name ("SOFR", ...).
    pub(crate) benchmarks: BTreeMap<String, i64>,
    /// Custody references already credited (deposits and house capital), so none applies twice.
    pub(crate) credited_refs: TrackedSet<String>,
    /// Staking mirror references already credited, a namespace of their own: the accounting's
    /// credited-reference scan counts `credited_refs` as vault deposits and house capital, and a
    /// staking mirror moves no USDC, so its references must not enter that count.
    #[serde(default, skip_serializing_if = "TrackedSet::is_empty")]
    pub(crate) staking_refs: TrackedSet<String>,
    pub(crate) global_stress_floor: usize,
    pub(crate) next_order_id: OrderId,
    pub(crate) next_rollover: Option<Millis>,
    pub(crate) markouts: TrackedQueue<Markout>,
    pub(crate) last_seq: Option<u64>,
    pub(crate) now: Millis,
    // The fields below are left out of the encoding while they hold their defaults, so a log that
    // never activates a protocol version keeps the roots it was written with.
    /// The rules in force.
    #[serde(default, skip_serializing_if = "ProtocolVersion::is_v2")]
    pub(crate) protocol_version: ProtocolVersion,
    /// How client requests are authorised from `V3`; recorded once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) client_auth: Option<ClientAuth>,
    /// Each signer's next request nonce, the accounts' and the operator's; a signer missing here
    /// is at 0.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) request_nonces: TrackedMap<AccountId, u64>,
    /// Each credited account's request buckets, in protocol version `V126` and later (`request_limits`). An account
    /// missing here has every bucket full.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) request_buckets: TrackedMap<AccountId, RequestBuckets>,
    /// The budgets that every account shares, in protocol version `V126` and later (`request_limits`). It is `None`
    /// until a budget is spent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) request_budgets: Option<RequestBudgets>,
    /// Who signs admin commands from `V8`; recorded once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) operator: Option<Operator>,
    /// Every market is reduce-only, whatever its own flag says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) global_reduce_only: bool,
    /// The state tree's index for the front markout: 0 before `V9`, then one more per markout.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) markout_base: u64,
    /// Dated annual rates from V18; omitted while empty to preserve older roots.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) benchmark_history: BenchmarkHistory,
    /// MONKEY emissions from `V19`, once the operator's signed initialisation records the schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) emissions: Option<Emissions>,
    /// Each account's realised trading result in the open emission period, until it is finalised.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) period_results: TrackedMap<AccountId, PeriodResult>,
    /// Each account's cumulative MONKEY entitlement.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) entitlements: TrackedMap<AccountId, TokenUnits>,
    /// Pending instructions, failed splits among them, and before `V118` the quantities each captured.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) corporate_actions: TrackedMap<String, CorporateEntitlement>,
    /// Accepted corporate identities, retained after completion to reject redelivery.
    #[serde(default, skip_serializing_if = "TrackedSet::is_empty")]
    pub(crate) corporate_refs: TrackedSet<String>,
    /// From `V118`, each holder's quantity at a pending corporate action's capture, by the action's id and the account
    /// (`corporate::holdings`).
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty", with = "crate::corporate::holdings_encoding")]
    #[cfg_attr(feature = "bounds", schemars(with = "BTreeMap<String, BTreeMap<AccountId, Fixed>>"))]
    pub(crate) corporate_holdings: TrackedMap<(String, AccountId), Fixed>,
    /// From `V118`'s activation until it has split every snapshot captured before it into its holders' leaves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snapshot_split: Option<SnapshotSplit>,
    /// From `V32`, each account's emission ledger: the loss weight it earned that no write-off has
    /// been charged against, and the write-off debt later loss weight pays down.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) emission_ledgers: TrackedMap<AccountId, EmissionLedger>,
    /// Finalised custody scan progress is sequenced, never recovered from a host cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) custody_checkpoint: Option<CustodyCheckpoint>,
    /// Exact receipts and their lifecycle; each has its own state-tree leaf.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) deposits: TrackedMap<String, RecordedDeposit>,
    /// The latest receipt for each transaction-local deposit, for constant-time duplicate checks.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) deposit_transactions: TrackedMap<String, String>,
    /// Legacy EVM principal awaiting an exact canonical receipt, already credited in old rules.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) legacy_deposits: TrackedMap<String, LegacyDeposit>,
    /// House principal awaiting Ethereum finality.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub(crate) unfinalised_house_deposits: Fixed,
    /// From `V83`, each account's deposits whose principal a reversal took, and what the house has written
    /// off against it since, until those deposits are credited again (`deposits::write_offs`).
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) reversed_deposits: TrackedMap<AccountId, ReversedDeposits>,
    /// Unapproved physical payout capacity from V22; initialized once from conserved cash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) withdrawal_cash: Option<Fixed>,
    /// FIFO reservations keyed by the sequence that requested them.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) withdrawal_queue: TrackedMap<u64, QueuedWithdrawal>,
    /// The next contiguous enqueue ticket; completed requests never reuse their ticket.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) withdrawal_next_ticket: u64,
    /// Immutable payouts keyed by their account/nonce approval leaf key.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) withdrawal_approvals: TrackedMap<B256, WithdrawalApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) staking: Option<Staking>,
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) staked: TrackedMap<AccountId, TokenUnits>,
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) distributions: TrackedMap<AccountId, UsdcUnits>,
    /// From `V35`, the launch rates, the pending rate notice and operator rotation, and the
    /// rotations so far.
    #[serde(default, skip_serializing_if = "OperatorBounds::is_default")]
    pub(crate) operator_bounds: OperatorBounds,
    /// From `V37`, the mirrored operator registry: whether rotation is on, and the last election;
    /// from `V47`, the candidate seated; from `V48`, the last operator the timelock installed.
    #[serde(default, skip_serializing_if = "OperatorElection::is_default")]
    pub(crate) operator_election: OperatorElection,
    /// From `V51`, the mirrored schedule: the rotation sets kept, the turns waiting to apply, the turn
    /// in effect, and whether its member has taken it.
    #[serde(default, skip_serializing_if = "DailyTurns::is_default")]
    pub(crate) daily_turns: DailyTurns,
    /// From `V56`, the vote contract, the passed changes waiting out their notice, the restrictions in
    /// force, and the baseline of each field one holds.
    #[serde(default, skip_serializing_if = "Governance::is_default")]
    pub(crate) governance: Governance,
    /// From `V70`, the fault proof contract, its penalty, and each penalised member's haircut.
    #[serde(default, skip_serializing_if = "OperatorFaults::is_default")]
    pub(crate) operator_faults: OperatorFaults,
    /// From `V78`, the operator's status notice, absent until one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notice: Option<Notice>,
    /// From `V104`, the volatility surface of each option expiry (`options`).
    #[serde(default, skip_serializing_if = "Surfaces::is_default")]
    pub(crate) options: Surfaces,
    /// From `V107`, the binaries' volatility levels, settlement windows and ladders (`binary`).
    #[serde(default, skip_serializing_if = "BinaryBook::is_default")]
    pub(crate) binaries: BinaryBook,
    /// From `V89`, every award a vote approved, by id in the order approved, with what the closes have paid
    /// of it (`awards`).
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) awards: TrackedMap<u64, Award>,
    /// From `V89`, the cap a vote set on what one close pays awards, absent while the launch cap is in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) award_cap: Option<AwardCap>,
    /// From `V95`, the senior notes, absent until initialised (`notes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notes: Option<SeniorNotes>,
    /// From `V90`, the checkpoint a carried genesis took this log's MONKEY and awards from (`carry`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) carried_from: Option<CarrySource>,
    /// From `V90`, a carried genesis between its first and last parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) carry: Option<CarryProgress>,
    /// From `V40`, the most each market's closing slice may pay, in bps of the index: adopted once
    /// (genesis, or one signed install) and changed only by a signed adoption, so `UpsertMarket`
    /// can neither replace nor raise an entry. Absent until installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) close_spread_ceilings: Option<BTreeMap<MarketId, i64>>,
    /// From `V40`, a ceiling adoption waiting out its seven-day notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_ceiling: Option<PendingCeiling>,
    /// From `V41`, each account's session keys: their expiry and revocation, keyed by the account
    /// and, within it, the key; a key's next request nonce lives in `request_nonces` under its
    /// address; `total` counts the keys an account has introduced, bounding them under `V41`, and from
    /// `V42` its `budget` does.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) session_keys: TrackedMap<AccountId, AccountSessionKeys>,
    /// From `V54`, each scored account's toxicity score (`toxicity`).
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) toxicity_scores: TrackedMap<AccountId, ToxicityScore>,
    /// From `V54`, each market's index changes over the trailing hour, which set its markout spread.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) markout_spreads: TrackedMap<MarketId, MarkoutSpread>,
    /// From `V59`, each account's counted volume and the notional waiting to count (`volume_tier`).
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) volumes: TrackedMap<AccountId, AccountVolume>,
    /// From `V62`, the house's trading result over the trailing day and the level its loss sets.
    #[serde(default, skip_serializing_if = "HouseLoss::is_default")]
    pub(crate) house_loss: HouseLoss,
    /// From `V94`, the factory sub-account addresses derive from, recorded once (`sub_accounts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sub_account_factory: Option<SubAccountFactory>,
    /// From `V94`, each sub-account's owner and index, by the sub-account's address (`sub_accounts`).
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) sub_accounts: TrackedMap<AccountId, SubAccount>,
    /// From `V112`, the last rollback the log resumed from (`pre_open`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rollback: Option<RollbackRecord>,
    /// From `V112`, the sequenced time every market's session was last brought up to (`refresh_all_sessions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sessions_at: Option<Millis>,
    /// From `V114`'s activation until its last unit, the last entry of the collections that move into leaves of their
    /// own it has moved (`merkle::relayout`); `None` once every one has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) relayout: Option<crate::merkle::RelayoutCursor>,
    /// From `V116`'s activation until its last unit, how far it has written the accounts' count leaves
    /// (`merkle::counts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) counts_walk: Option<crate::merkle::CountsWalk>,
    /// From `V121`, each counted source's count and running hash of the events the log has consumed (`inputs`), absent
    /// until `InitInputCounters` records them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) input_counters: Option<crate::inputs::InputCounters>,
    /// The progress of the activation of `V123`, which moves parts of the remaining state into leaves of their own
    /// (`merkle::lodging`). It is `None` once every part has moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lodging: Option<crate::merkle::LodgingCursor>,
    /// Whether the log records `RequireDepositReceipts`, which the node sends under vault custody. Such a log accepts
    /// deposits only as custody receipts (`deposits::receipts_required`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) deposit_receipts_required: bool,

    /// The screening source and freshness bound, recorded once from `V24`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) access_policy: Option<AccessPolicy>,
    /// Each account's recorded eligibility declaration.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) eligibility: TrackedMap<AccountId, EligibilityClass>,
    /// Deposits held uncredited for good, by chain reference.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) held_deposits: TrackedMap<String, HeldDeposit>,
    /// Deposits awaiting a declaration, a classification or a working source, by chain reference.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) pending_deposits: TrackedMap<String, AccessDeposit>,
    /// From `V119`, the custody indexes a command reads, committed in leaves of their own (`custody_indexes`); boxed,
    /// as the engine is held on small stacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) custody_indexes: Option<Box<crate::custody_indexes::CustodyIndexes>>,
    // Not state and not encoded; an engine rebuilt without them hashes every leaf at its first root.
    /// Markouts, positions, and resting orders changed since the last state root.
    #[serde(skip)]
    pub(crate) changed: Changed,
    /// Derived account and trigger indexes; rebuilt once after deserialization.
    #[serde(skip)]
    pub(crate) hot_indexes: Option<crate::hot_indexes::HotIndexes>,
    /// The accounts a close-out check must close out; built at recovery, at an activation, or first used.
    #[serde(skip)]
    pub(crate) closeout_index: crate::closeout_index::CloseoutIndex,
    /// From `V81`, the accounts a fill but a close-out's touched in the command being applied, which the
    /// command checks for close-out once its fills are done (`Engine::check_filled_accounts`), and those the check
    /// under way walks. A command run unit by unit commits them in its continuation by their trees' roots
    /// (`closeout::filled`), and a micro-step's witness gives the parts of the trees the unit reads.
    #[serde(skip)]
    pub(crate) filled_accounts: crate::closeout::Filled,
    /// The activation under way in the command being applied, whose steps the phase it applies in runs
    /// (`admin::activation`).
    #[serde(skip)]
    pub(crate) migration: Option<Migration>,
    /// From `V83`, the repayment a credit just started, which its command does last: its dispatch walks it
    /// (`Engine::custody_tail`), so between units it is the continuation's.
    #[serde(skip)]
    pub(crate) deferred_repayment: Option<Repayment>,
    /// From `V119`, whether the command changed a receipt or the frontier, so its dispatch refreshes the exit terms at
    /// its end (`Engine::refresh_terms`): between units it is the continuation's.
    #[serde(skip)]
    pub(crate) terms_stale: bool,
    /// The state tree as of the last root under `V9`, or what remains of it once a node has taken it.
    #[serde(skip)]
    pub(crate) tree: Tree,
    /// The stamp of the command being applied. `now` rewinds to a boundary during corporate catch-up; this does not.
    #[serde(skip)]
    pub(crate) command_ms: Millis,
    /// The last command's derived output, which the log does not carry (`Engine::take_derived`).
    #[serde(skip)]
    pub(crate) derived: crate::derived::DerivedOutput,
    /// The time each `Event::Fill` of the last command was booked at, in the events' order, which the log does not
    /// carry (`Engine::fill_times`).
    #[serde(skip)]
    pub(crate) fill_times: Vec<Millis>,
    #[serde(skip)]
    pub(crate) markouts_seq: Option<u64>,
    /// While an admin command's action applies, the walks it has set off, which its command runs once the action is
    /// done (`Engine::admin_dispatch`).
    #[serde(skip)]
    pub(crate) admin_walks: Option<Vec<crate::admin::walks::Walk>>,
    /// The horizon the engine runs commands to: the release's, or a test's (`machine::horizon`).
    #[serde(skip)]
    pub(crate) horizon: crate::machine::Horizon,
    /// In a micro-stepped command under the horizon guard, the state at its restore points where the bound kept it.
    #[serde(skip)]
    pub(crate) restore_states: crate::machine::RestoreStates,
    /// While a MONKEY period closes, the weights it has weighed by their place, which the continuation commits by its
    /// accumulator's frontier (`EmissionClose::weights`) and a micro-step's witness gives the one a unit reads.
    #[serde(skip)]
    pub(crate) emission_weights: crate::emissions::Weighed,
    /// The pending markouts of each account a micro-step's witness gives in part that it leaves out, which the
    /// account's count leaf counts: a read of the account's markouts ends the step (`witness::entries`). Empty but in
    /// a step.
    #[serde(skip)]
    pub(crate) markouts_left: BTreeMap<AccountId, u32>,
    /// The units the last command `apply` ran took, when it counted them (`Engine::trace_units`).
    #[serde(skip)]
    pub(crate) trace_units: Option<u64>,
    /// The parts with leaves of their own that the tree held at the last root (`merkle::lodged`). A root removes the
    /// leaf of each such part that the state no longer holds. With no tree, a root builds the tree afresh.
    #[serde(skip)]
    pub(crate) lodged_held: BTreeSet<crate::merkle::Lodging>,
    /// Each part with a leaf of its own and the flag that a read of it sets, while a unit's reads are recorded.
    #[serde(skip)]
    pub(crate) lodged_probes: Vec<(crate::merkle::Lodging, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
}
