//! The leaf of the engine's remaining state.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::Serialize;

use crate::Fixed;
use crate::access::AccessPolicy;
use crate::auth::{ClientAuth, Operator};
use crate::awards::AwardCap;
use crate::binary::BinaryBook;
use crate::carry::{CarryProgress, CarrySource};
use crate::corporate::SnapshotSplit;
use crate::deposits::CustodyCheckpoint;
use crate::election::OperatorElection;
use crate::emissions::Emissions;
use crate::engine::Engine;
use crate::governance::Governance;
use crate::house_loss::HouseLoss;
use crate::inputs::InputCounters;
use crate::merkle::state::is_zero;
use crate::merkle::state::rest::{
    BinaryBookRest, CeilingRest, ElectionRest, FaultsRest, GovernanceRest, Keyed, OperatorBoundsRest, ParamsRest, Part,
    StakingRest, TurnsRest,
};
use crate::merkle::{CountsWalk, Lodging, LodgingCursor, RelayoutCursor, SetCounts};
use crate::notice::Notice;
use crate::operator_bounds::OperatorBounds;
use crate::operator_faults::OperatorFaults;
use crate::options::OptionSurface;
use crate::pre_open::RollbackRecord;
use crate::protocol::ProtocolVersion;
use crate::staking::Staking;
use crate::sub_accounts::SubAccountFactory;
use crate::turns::DailyTurns;
use crate::types::{MarketId, Millis, OrderId};

/// The engine fields no leaf of their own holds.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(super) struct Globals<'a> {
    /// In protocol version `V123` and later, the parameters leave out the binary terms and the offset grid.
    params: Option<ParamsRest<'a>>,
    house_cash: Fixed,
    benchmarks: &'a BTreeMap<String, i64>,
    global_stress_floor: usize,
    next_order_id: OrderId,
    next_rollover: Option<Millis>,
    last_seq: Option<u64>,
    now: Millis,
    protocol_version: ProtocolVersion,
    client_auth: &'a Option<ClientAuth>,
    operator: &'a Option<Operator>,
    global_reduce_only: bool,
    markout_base: u64,
    /// In protocol version `V123` and later, each benchmark's rates encode as `null`.
    #[serde(skip_serializing_if = "Keyed::is_empty")]
    benchmark_history: Keyed<'a, String, BTreeMap<NaiveDate, Fixed>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    emissions: &'a Option<Emissions>,
    #[serde(skip_serializing_if = "Fixed::is_zero")]
    unfinalised_house_deposits: Fixed,
    #[serde(skip_serializing_if = "Option::is_none")]
    custody_checkpoint: Option<CustodyCheckpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    withdrawal_cash: Option<Fixed>,
    #[serde(skip_serializing_if = "is_zero")]
    withdrawal_next_ticket: u64,
    /// From `V25`; omitted until staking is initialised, so earlier roots stand. From `V114` without the time in
    /// office.
    #[serde(skip_serializing_if = "Part::is_empty")]
    staking: Part<'a, Option<Staking>, Option<StakingRest<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    access_policy: &'a Option<AccessPolicy>,
    /// From `V114` without each market's pending listing notice, launch bands and proposed listing.
    #[serde(skip_serializing_if = "Part::is_empty")]
    operator_bounds: Part<'a, OperatorBounds, OperatorBoundsRest<'a>>,
    /// From `V37`; omitted until the registry's first mirrored event, so earlier roots stand. From `V114` without
    /// the waiting elections.
    #[serde(skip_serializing_if = "Part::is_empty")]
    operator_election: Part<'a, OperatorElection, ElectionRest<'a>>,
    /// From `V51`; omitted until the schedule's first mirrored event, so earlier roots stand. From `V114` without the
    /// rotation sets, turn assignments and refused turns.
    #[serde(skip_serializing_if = "Part::is_empty")]
    daily_turns: Part<'a, DailyTurns, TurnsRest<'a>>,
    /// From `V56`; omitted until the vote contract is recorded, so earlier roots stand. From `V114` without the
    /// pending changes.
    #[serde(skip_serializing_if = "Part::is_empty")]
    governance: Part<'a, Governance, GovernanceRest<'a>>,
    /// From `V40`; omitted until the registry is installed, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    close_spread_ceilings: &'a Option<BTreeMap<MarketId, i64>>,
    /// From `V40`; omitted while no adoption waits out its notice, so earlier roots stand. In protocol version `V123`
    /// and later, it leaves out the listing it binds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_ceiling: Option<CeilingRest<'a>>,
    #[serde(skip_serializing_if = "HouseLoss::is_default")]
    house_loss: &'a HouseLoss,
    /// From `V70`; omitted until the fault proof contract is recorded, so earlier roots stand. From `V114` without
    /// the penalised members.
    #[serde(skip_serializing_if = "Part::is_empty")]
    operator_faults: Part<'a, OperatorFaults, FaultsRest<'a>>,
    /// From `V78`; omitted until a notice is set, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: &'a Option<Notice>,
    /// From `V89`; omitted until a vote moves the award cap, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    award_cap: &'a Option<AwardCap>,
    /// From `V90`; omitted but in a carried genesis, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    carried_from: &'a Option<CarrySource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    carry: &'a Option<CarryProgress>,
    /// From `V94`; omitted until a factory is recorded, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    sub_account_factory: &'a Option<SubAccountFactory>,
    /// From `V104`; omitted until a surface is set, so earlier roots stand. In protocol version `V123` and later, each
    /// underlying's surfaces encode as `null`.
    #[serde(skip_serializing_if = "Keyed::is_empty")]
    options: Keyed<'a, MarketId, BTreeMap<Millis, OptionSurface>>,
    /// From `V107`; omitted until binaries hold state, so earlier roots stand. From `V114` without the frozen models.
    #[serde(skip_serializing_if = "Part::is_empty")]
    binaries: Part<'a, BinaryBook, BinaryBookRest<'a>>,
    /// From `V112`; omitted until a log resumes from a rollback, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    rollback: &'a Option<RollbackRecord>,
    /// From `V112`; omitted until the version brings the sessions up, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    sessions_at: &'a Option<Millis>,
    /// From `V114`, while its activation moves entries into leaves of their own, the last it has moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    relayout: Option<RelayoutCursor>,
    /// From `V116`'s activation until its last unit; omitted otherwise, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    counts_walk: &'a Option<CountsWalk>,
    /// From `V116`; omitted before it, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    sets: Option<SetCounts>,
    /// From `V118`'s activation until its walk ends; omitted otherwise, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_split: &'a Option<SnapshotSplit>,
    /// From `V121`; omitted until the counters are recorded, so earlier roots stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    input_counters: &'a Option<InputCounters>,
    /// The progress of the activation of `V123` while it moves parts into leaves of their own.
    #[serde(skip_serializing_if = "Option::is_none")]
    lodging: &'a Option<LodgingCursor>,
    /// Whether the log records `RequireDepositReceipts`. It is omitted until the log records it, so earlier roots
    /// stand.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deposit_receipts_required: bool,
}

/// The shape of the remaining-state leaf, for the bounds test.
#[cfg(all(test, feature = "bounds"))]
pub(crate) fn globals_schema() -> schemars::Schema {
    schemars::schema_for!(Globals<'static>)
}

impl Engine {
    /// The remaining-state leaf as the JSON its value hashes.
    pub(crate) fn globals_json(&self) -> String {
        // Engine state is maps, lists, strings and integers, all of which serde_json encodes.
        serde_json::to_string(&self.globals()).expect("engine state serialises")
    }

    /// The fields the remaining-state leaf holds.
    pub(super) fn globals(&self) -> Globals<'_> {
        // Every field is named, so a field added to `Engine` fails to compile until a leaf holds it.
        let Engine {
            // The views below hold these. In protocol version `V123` and later, the views leave out the parts with leaves
            // of their own.
            params: _,
            markets: _,
            accounts: _,
            house_cash,
            benchmarks,
            credited_refs: _,
            deposits: _,
            deposit_transactions: _,
            legacy_deposits: _,
            custody_checkpoint,
            unfinalised_house_deposits,
            reversed_deposits: _,
            global_stress_floor,
            next_order_id,
            next_rollover,
            markouts: _,
            last_seq,
            now,
            protocol_version,
            client_auth,
            request_nonces: _,
            // Each account's request buckets have a leaf of their own (`merkle::request_bucket_key`). The shared
            // budgets have one leaf (`merkle::request_budgets_key`).
            request_buckets: _,
            request_budgets: _,
            operator,
            global_reduce_only,
            markout_base,
            benchmark_history,
            emissions,
            period_results: _,
            entitlements: _,
            emission_ledgers: _,
            withdrawal_cash,
            withdrawal_queue: _,
            withdrawal_next_ticket,
            withdrawal_approvals: _,
            corporate_actions: _,
            corporate_refs: _,
            // Each captured holding has a leaf of its own (`merkle::corporate_holding_key`).
            corporate_holdings: _,
            snapshot_split,
            // The parts below hold these, from `V114` but for the collections in leaves of their own.
            staking: _,
            staking_refs: _,
            staked: _,
            distributions: _,
            access_policy,
            operator_bounds: _,
            operator_election: _,
            daily_turns: _,
            governance: _,
            operator_faults: _,
            notice,
            options,
            binaries: _,
            // Each award has a leaf of its own (`merkle::award_key`).
            awards: _,
            award_cap,
            // The notes' market leaf and each holding's and redemption's leaves hold them (`merkle::notes`).
            notes: _,
            carried_from,
            carry,
            sub_account_factory,
            // Each sub-account has a leaf of its own (`merkle::sub_account_key`).
            sub_accounts: _,
            rollback,
            sessions_at,
            relayout,
            counts_walk,
            input_counters,
            lodging,
            deposit_receipts_required,
            close_spread_ceilings,
            pending_ceiling: _,
            session_keys: _,
            toxicity_scores: _,
            markout_spreads: _,
            house_loss,
            volumes: _,
            eligibility: _,
            held_deposits: _,
            pending_deposits: _,
            // The custody indexes' leaves hold them (`merkle::custody`).
            custody_indexes: _,
            changed: _,
            tree: _,
            command_ms: _,
            hot_indexes: _,
            closeout_index: _,
            // These hold the parts in the tree at the last root and the flags that reads of the parts set. Neither is
            // state.
            lodged_held: _,
            lodged_probes: _,
            // Derived output, which no state holds.
            derived: _,
            fill_times: _,
            markouts_seq: _,
            filled_accounts: _,
            admin_walks: _,
            migration: _,
            deferred_repayment: _,
            terms_stale: _,
            // The machine's horizon and what its guard keeps, which no state holds.
            horizon: _,
            restore_states: _,
            emission_weights: _,
            markouts_left: _,
            trace_units: _,
        } = self;
        // Each part holds the entries of its collections `V114`'s activation has still to move (`merkle::relayout`).
        let operator_election = self.election_part();
        let daily_turns = self.turns_part();
        let operator_faults = self.faults_part();
        let staking = self.staking_part();
        let binaries = self.binaries_part();
        let operator_bounds = self.bounds_part();
        let governance = self.governance_part();
        Globals {
            params: self.params_rest(),
            house_cash: *house_cash,
            benchmarks,
            global_stress_floor: *global_stress_floor,
            next_order_id: *next_order_id,
            next_rollover: *next_rollover,
            last_seq: *last_seq,
            now: *now,
            protocol_version: *protocol_version,
            client_auth,
            operator,
            global_reduce_only: *global_reduce_only,
            markout_base: *markout_base,
            benchmark_history: self.keyed(benchmark_history, |name| Lodging::History(name.clone())),
            emissions,
            unfinalised_house_deposits: *unfinalised_house_deposits,
            custody_checkpoint: *custody_checkpoint,
            withdrawal_cash: *withdrawal_cash,
            withdrawal_next_ticket: *withdrawal_next_ticket,
            staking,
            access_policy,
            operator_bounds,
            operator_election,
            daily_turns,
            governance,
            close_spread_ceilings,
            pending_ceiling: self.ceiling_rest(),
            house_loss,
            operator_faults,
            notice,
            award_cap,
            carried_from,
            carry,
            sub_account_factory,
            options: self.keyed(options.lodged(), |market| Lodging::Surfaces(*market)),
            binaries,
            rollback,
            sessions_at,
            relayout: *relayout,
            counts_walk,
            sets: (*protocol_version >= ProtocolVersion::V116).then(|| self.set_counts()),
            snapshot_split,
            input_counters,
            lodging,
            deposit_receipts_required: *deposit_receipts_required,
        }
    }
}
