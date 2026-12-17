//! The engine state machine: `apply(sequenced command) -> events`.
//!
//! Single-threaded and deterministic. Time comes only from the sequencer's stamp. This file holds the state, dispatch,
//! time, sessions, and USD valuation; house NAV and the exposure caps set from it live in `house.rs`; per-market state
//! lives in `market.rs`, the engine's constructor and read accessors in `reads.rs`, venue prices and marks in `marks.rs`, funds in
//! `funds.rs`, the rollover's financing in `financing/`, admin in `admin/`, stress levels in `stress.rs`, client
//! request auth in `auth.rs`, session-key registrations and revocations in `session_keys.rs`, orders and pricing in
//! `execution/`, close-outs in `closeout.rs`, markouts in `markouts.rs`, reserved FIFO withdrawals in `withdrawal.rs`,
//! MONKEY staking and USDC distributions in `staking.rs`, and the elected operator key in `election.rs`, and an
//! account's equity and margin in `margin.rs`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
use crate::access::{AccessDeposit, AccessPolicy, CreditScreening, EligibilityClass, HeldDeposit};
use crate::account::Account;
use crate::admin::{admin_event, push_admin_event};
use crate::auth::{ClientAuth, Operator};
use crate::awards::{Award, AwardCap};
use crate::benchmark::BenchmarkHistory;
use crate::binary::BinaryBook;
use crate::carry::{CarryProgress, CarrySource};
use crate::close_spread::PendingCeiling;
use crate::command::{Command, Sequenced};
use crate::corporate::CorporateEntitlement;
use crate::deposits::{CustodyCheckpoint, LegacyDeposit, RecordedDeposit, ReversedDeposits};
use crate::election::OperatorElection;
use crate::emissions::{EmissionLedger, Emissions, PeriodResult, TokenUnits};
use crate::event::Event;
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
use crate::session_keys::AccountSessionKeys;
use crate::staking::{Staking, UsdcUnits};
pub use crate::stress::{MoveBucket, StressState};
use crate::sub_accounts::{SubAccount, SubAccountFactory};
use crate::toxicity::{MarkoutSpread, ToxicityScore};
use crate::tracked::{TrackedMap, TrackedSet};
use crate::turns::DailyTurns;
use crate::types::{AccountId, MAX_STAMP_MS, MarketId, Millis, OrderId};
use crate::volume_tier::AccountVolume;
use crate::withdrawal::{QueuedWithdrawal, WithdrawalApproval};

#[derive(Debug, Default, Serialize, Deserialize)]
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
    pub(crate) markouts: VecDeque<Markout>,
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
    /// Pending instructions, including captured previous-close quantities and failed instructions.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) corporate_actions: TrackedMap<String, CorporateEntitlement>,
    /// Accepted corporate identities, retained after completion to reject redelivery.
    #[serde(default, skip_serializing_if = "TrackedSet::is_empty")]
    pub(crate) corporate_refs: TrackedSet<String>,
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
    /// command checks for close-out once its fills are done (`Engine::check_filled_accounts`).
    #[serde(skip)]
    pub(crate) filled_accounts: BTreeSet<AccountId>,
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
}

impl Engine {
    /// Applies one sequenced command and returns the events it produced. A refused command is an
    /// event, not an error; an error means the sequencer broke its own contract.
    /// Error cases:
    /// - `seq` is not exactly one more than the last applied (or 0 for the first)
    /// - `ts` is earlier than the last applied
    /// - `ts` is later than the end of 9999, the latest stamp the engine accepts
    pub fn apply(&mut self, sequenced: &Sequenced) -> Result<Vec<Event>, SequenceError> {
        let expected = self.last_seq.map_or(0, |n| n + 1);
        if sequenced.seq != expected {
            return Err(SequenceError::Gap { expected, got: sequenced.seq });
        }
        if sequenced.ts < self.now {
            return Err(SequenceError::TimeReversed { last: self.now, got: sequenced.ts });
        }
        if sequenced.ts > MAX_STAMP_MS {
            return Err(SequenceError::StampOutOfRange { seq: sequenced.seq, got: sequenced.ts });
        }
        debug_assert!(self.filled_accounts.is_empty(), "each command checks the accounts its fills touched");
        self.ensure_hot_indexes();
        self.derived = crate::derived::DerivedOutput::default();
        self.fill_times.clear();
        self.last_seq = Some(sequenced.seq);
        let last_now = self.now;
        self.now = sequenced.ts;
        self.command_ms = sequenced.ts;
        // From `V50` the time since the last command was served under the office it left, before
        // this command's handover moves it.
        self.accrue_time_in_office(last_now);
        let mut events = Vec::new();
        // From `V35` a rotation whose notice has run hands over before the command is authorised.
        self.apply_due_rotation(sequenced.ts, &mut events);
        // From `V51` a turn whose time has come hands over after any rotation, before authorisation.
        self.apply_due_turn(sequenced.ts, &mut events);
        // From `V47` the candidate seated moves with the key, before any distribution closes.
        self.settle_operator_candidate();
        // From `V40` a ceiling adoption whose notice has run applies before the command acts.
        self.apply_due_ceiling(sequenced.ts);
        // From `V54` each market's index is sampled at the grid points since the last command.
        self.sample_markout_spreads(last_now);
        self.count_binary_windows(last_now);

        // From `V21`, a quote held across a closure could never count under the hours rules, so it
        // drops before anything this command does: catch-up at an intermediate boundary, a close-out
        // check, or an early outcome for a rejected batch or activation must never act on it.
        if self.protocol_version >= ProtocolVersion::V21 {
            self.drop_quotes_across_closures(last_now);
        }
        // From `V19`, a period the sequenced time has passed is final before anything this command
        // does, so every effect of the command, market processing and rollovers included, belongs to
        // the next period.
        self.finalise_emissions(&mut events);
        // From `V95` the notes accrue to each epoch's end passed and take any terms due, before any close (`notes`); from `V100` a
        // command past more epochs than the bound accrues its share and closes nothing, and is deferred below.
        let notes_behind = self.settle_notes(&mut events);
        let staking_activation = sequenced.cmd.changes_staking_reserves(self.protocol_version);
        if !staking_activation && !notes_behind {
            self.finalise_staking(&mut events);
        }
        // From `V51` a turn taken, and from `V112` a resumption after a rollback, apply alone (`alone`).
        if self.apply_alone(&sequenced.cmd, &mut events) {
            return Ok(events);
        }
        let corporate = self.protocol_version >= ProtocolVersion::V23;
        let mut corporate_margin = false;
        let mut early_outcome = None;
        if corporate {
            let activation = sequenced.cmd.is_activation() || staking_activation;
            // Install authenticated dated history before catch-up, without letting today's
            // incoming quote price any earlier rollover or corporate boundary.
            if sequenced.cmd.is_benchmark_batch() || activation {
                let result = match &sequenced.cmd {
                    Command::Admin(cmd) => self.unsigned_admin(cmd, &mut events),
                    Command::SignedAdmin(req) => self.signed_admin(req, &mut events),
                    Command::ApplyProposal(voted) => self.apply_proposal(voted, &mut events),
                    _ => unreachable!("benchmark batches and activations are admin commands"),
                };
                if staking_activation && result.is_ok() {
                    self.finalise_staking(&mut events);
                }
                early_outcome = Some(admin_event(result));
            }
            // An activation, like a rejected benchmark batch, leaves every missed rollover and due
            // corporate boundary to the next admitted command, which the node holds until the
            // dated snapshot is in.
            if activation || matches!(early_outcome, Some(Event::AdminRejected { .. })) {
                self.check_filled_accounts(None, &mut events);
                events.extend(early_outcome);
                return Ok(events);
            }
            if notes_behind {
                return Ok(self.defer_notes_catch_up(events, early_outcome));
            }
            // From `V33` a gap of more than `MAX_CATCH_UP_BOUNDARIES` boundaries defers the command,
            // reporting the outcome of a benchmark batch already applied above. The boundaries it walked
            // may have filled triggered orders and levels, whose accounts it checks first.
            let Some(margin) = self.run_corporate_timeline(last_now, sequenced.ts, &mut events) else {
                self.check_filled_accounts(None, &mut events);
                events.extend(early_outcome);
                return Ok(events);
            };
            corporate_margin = margin;
        }
        // From `V12`, a price command's quotes are stored first, then every market is brought to the
        // sequenced time, so no fill or check, a rollover's included, acts on an index the market
        // does not have at that time, or before it is processed.
        let v12 = self.protocol_version >= ProtocolVersion::V12;
        if v12 {
            let priced = match &sequenced.cmd {
                Command::Prices { market, quotes } => self.store_family_quotes(*market, quotes, &mut events),
                _ => Vec::new(),
            };
            self.advance_markets(&priced, &mut events);
        }
        if corporate {
            if corporate_margin {
                self.check_all_closeouts(&mut events);
            }
            if self.next_rollover == Some(self.now) {
                self.run_one_rollover(&mut events);
            }
        }
        let benchmark_batch = self.protocol_version >= ProtocolVersion::V18 && sequenced.cmd.is_benchmark_batch();
        let activating_dated_rates = sequenced.cmd.is_dated_rate_activation();
        if !corporate && !benchmark_batch && !activating_dated_rates {
            self.run_rollovers(&mut events);
        }
        if self.access_dispatch(&sequenced.cmd, &mut events) {
            // The access-screened commands and the V24 raw-funding wraps are handled.
        } else {
            match &sequenced.cmd {
                _ if early_outcome.is_some() => events.extend(early_outcome),
                // From `V12` the quotes are stored and processed above.
                Command::Prices { .. } if v12 => {}
                Command::Prices { market, quotes } => self.on_prices(*market, quotes, &mut events),
                Command::Tick => self.refresh_all_sessions(&mut events),
                Command::Deposit { account, amount, chain_ref } => {
                    self.deposit(*account, *amount, chain_ref, &mut events)
                }
                Command::CustodyFinalised(checkpoint) => self.advance_custody_checkpoint(*checkpoint, &mut events),
                Command::CustodyDeposit(update) => self.update_deposit(update, CreditScreening::default(), &mut events),
                Command::CustodyReorganisation { moves } => self.reorganise_deposits(moves, &mut events),
                Command::Withdraw { account, amount, auth } => {
                    self.withdraw(*account, *amount, auth.as_ref(), None, &mut events)
                }
                Command::HouseCapital { amount, chain_ref } => self.house_capital(*amount, chain_ref, &mut events),
                Command::PlaceOrder(req) => self.place_order(req, None, &mut events),
                Command::CancelOrder { account, order_id, auth } => {
                    self.cancel_order(*account, *order_id, auth.as_ref(), &mut events)
                }
                Command::CancelAll { account, auth } => self.cancel_all(*account, auth.as_ref(), &mut events),
                Command::Admin(cmd) => push_admin_event(self.unsigned_admin(cmd, &mut events), &mut events),
                Command::SignedAdmin(req) => push_admin_event(self.signed_admin(req, &mut events), &mut events),
                Command::ApplyProposal(voted) => push_admin_event(self.apply_proposal(voted, &mut events), &mut events),
                Command::PassProposal(passed) => self.pass_proposal(passed, &mut events),
                Command::ProveFault(fault) => self.prove_fault(fault, &mut events),
                Command::Stake { account, amount, block, chain_ref } => {
                    self.stake(*account, *amount, *block, chain_ref, &mut events)
                }
                Command::StakingProgress { block, block_hash, block_time, named_turn } => {
                    self.staking_progress(*block, *block_hash, *block_time, *named_turn, &mut events)
                }
                Command::Unstake { account, amount, block, chain_ref } => {
                    self.unstake(*account, *amount, *block, chain_ref, &mut events)
                }
                Command::Slash(slash) => self.slash_stake(slash, &mut events),
                Command::SwitchRotation { enabled, election_cancelled, block, chain_ref } => {
                    self.switch_rotation(*enabled, *election_cancelled, *block, chain_ref, &mut events)
                }
                Command::ElectOperator(election) => self.elect_operator(election, &mut events),
                Command::InstallOperator(installation) => {
                    self.install_operator(installation, &mut events);
                    self.note_turns_drawn(&events);
                }
                Command::AdoptRotationSet(adoption) => self.adopt_rotation_set(adoption, &mut events),
                Command::AssignTurn(assignment) => {
                    self.assign_turn(assignment, &mut events);
                    self.note_turns_drawn(&events);
                }
                Command::TurnTaken { turn, release } => self.take_turn(*turn, *release, &mut events),
                Command::RegisterSessionKey { account, session_key, expires_at, auth } => {
                    self.register_session_key(*account, *session_key, *expires_at, auth.as_ref(), &mut events)
                }
                Command::RevokeSessionKey { account, session_key, auth } => {
                    self.revoke_session_key(*account, *session_key, auth.as_ref(), &mut events)
                }
                // The access variants always dispatch to `access_dispatch` first.
                _ => unreachable!("access command dispatched above"),
            }
        }
        if !corporate && benchmark_batch && events.contains(&Event::AdminApplied) {
            self.run_rollovers(&mut events);
        }
        self.check_filled_accounts(Some(&sequenced.cmd), &mut events);
        self.refresh_all_stress(&sequenced.cmd, &mut events);
        // After the command, so a price arriving at the horizon is the one marked against.
        self.process_markouts();
        if self.protocol_version >= ProtocolVersion::V22 {
            self.process_withdrawal_queue(&mut events);
        }
        self.process_notes(&mut events);
        // From `V107` the binaries past their expiry settle, from `V109` in `Tick`s only, then the next ladders list.
        self.settle_binaries(&sequenced.cmd, &mut events);
        self.list_binaries(&mut events);
        Ok(events)
    }
}
