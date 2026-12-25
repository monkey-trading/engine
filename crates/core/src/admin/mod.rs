//! Operator commands.
//!
//! Every admin action is a sequenced command, so the public log shows each parameter change, each
//! listing, and each stress override. From `V8` the operator signs its commands (listings,
//! parameters, benchmark rates, stress floors, and reduce-only) once anything is credited, and the
//! log carries each signature; from `V19` the emission schedule applies only signed, credited or
//! not. Client auth, the operator, and protocol activation stay commands only the node sequences.
//! The operator can raise a market's stress level but never push it below what the automatic
//! triggers set, and from `V8` neither a reduce-only mode nor a spread stops a trade that reduces
//! or closes a position in an open market with a price. From `V56`, while rotation is on, only a
//! passed vote applies the governed commands (`governance`).

use crate::admin::walks::Walk;
use crate::auth::auth_failure;
use crate::closeout::Site;
use crate::command::{AdminCommand, AdminRequest, Command};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::params::DEFAULT_MAX_RESTING_ORDERS;
use crate::protocol::ProtocolVersion;

pub(crate) mod activation;
mod listing;
mod quote_currency;
pub(crate) mod walks;

impl Engine {
    /// Applies an operator command. From `V6`, new parameters check every account for close-out, as
    /// the close-out level may rise, and a listing checks every account holding the market, as its
    /// margin table may rise. From `V7`, a listing of a market others convert at also marks it and
    /// them as a price update does. Activating `V13` turns the absolute divergence triggers in force
    /// into shares of the widest listed bound; a market already listed with a zero bound reaches a
    /// share above zero only once relisted with a positive one. From `V16`, parameters that set a
    /// smaller toxicity memory clamp every account's toxicity history to it in the phase after the
    /// dispatch (`Engine::clamp_toxicity_history`), so the next markout already weighs no more history
    /// than the memory.
    /// Error cases:
    /// - `SetParams` with parameters that fail `ProtocolParams::validate_for` the version in force,
    ///   from `V8` that fail `ProtocolParams::check_closing_spread`, from `V11` that fail
    ///   `ProtocolParams::check_notional_weighting`, from `V13` with a divergence share a listed
    ///   market can never reach, or with a resting-order cap other than the default before `V14`
    /// - `UpsertMarket` with a spec that fails `MarketSpec::validate` or `check_quote_currency`, with
    ///   dated closures or special sessions before `V4`, from `V13` with a bound no divergence share
    ///   in force can be reached at, from `V14`, once any benchmark has a rate, that lists a
    ///   market, or moves one, onto a benchmark with none, with futures contracts before `V21`, or
    ///   that `MarketState::relisted` refuses for a listed market
    /// - `SetBenchmarkRate` outside ±10000 bps a year, or from `V46` a rate the cap refuses, or from `V114` a name
    ///   past `MAX_BENCHMARK_NAMES` kept
    /// - `SetStressFloor` before parameters are set, at a level that does not exist, for an unknown
    ///   market, or from `V46` above level 1
    /// - `SetReduceOnly` for an unknown market, or for every market before `V8`
    /// - `SetClientAuth` once client auth is recorded
    /// - `SetOperator` once the operator is recorded
    /// - `ActivateProtocol`, as the steps of its migration report it (`activation`), for a version no newer than the
    ///   one in force, for `V3` or later before client auth is recorded, or for `V8` or later before the operator is
    ///   recorded or while the parameters as it leaves them fail `Engine::check_activation_closing_spread`, or for
    ///   `V11` or later while they fail `ProtocolParams::check_notional_weighting`
    /// - `SetToxicityNotional` before parameters are set, over parameters that already weigh markouts
    ///   by notional, or with weighting that fails `NotionalWeighting::validate`
    /// - `InitEmissions` before `V19`, once emissions are initialised, or with a schedule that starts
    ///   before the sequenced time or has a budget out of range
    /// - `ScheduleCorporateAction` with any error case of `Engine::schedule_corporate_action`
    /// - `UpsertMarket` changing the calendar, asset class, quote currency or symbol of a market
    ///   with a pending corporate action
    /// - `InitStaking` before `V25`, once staking is initialised, or with a config that fails its
    ///   checks at the sequenced time (see `StakingConfig::validate`)
    /// - from `V35`, `SetParams` that changes the profit fee or the close-out level outside ±50% of
    ///   its launch value, or without a notice whose time has come (see
    ///   `Engine::check_rate_changes`); `UpsertMarket` whose price rules leave a market with open
    ///   positions unpriced and not reduce-only (see `Engine::check_priceable`)
    /// - `AnnounceParams` and `RotateOperator` with any error case of `Engine::announce_params` and
    ///   `Engine::rotate_operator`
    /// - from `V49`, `SetParams` that changes the stress parameters without a notice whose time has
    ///   come, and from `V55` the profit fee below its launch value or the profit fee curve outside
    ///   its bound or without such a notice, and from `V59` the volume tier table likewise (see
    ///   `Engine::check_rate_changes`); `UpsertMarket` that changes a listed market's markup, or from
    ///   `V52` its bands, without one, or from `V59` bands outside a tier's bound (`Engine::check_listing_change`); a markup or
    ///   listing notice with any error case of `Engine::announce_markup` or `Engine::announce_listing`
    /// - from `V40`, `SetCloseSpreadCeilings` and `AdoptCloseSpreadCeiling` with any error case of
    ///   `Engine::install_close_spread_ceilings` and `Engine::adopt_close_spread_ceiling`;
    ///   `UpsertMarket` of a market the ceiling registry has no entry for, or changing the
    ///   `asset_class` or `quote_currency` of a market with one; `ActivateProtocol` carrying a
    ///   version past `V40` while a listed market has no adopted ceiling, or to `V52` over a low one (see
    ///   `Engine::check_close_spread_activation`), or to `V59` over a listing a volume tier's bound refuses
    ///   (`Engine::check_volume_tier_activation`); from `V54`, a markout floor `Engine::check_markout_floor` refuses
    /// - from `V56`, `SetGovernance` with any error case of `Engine::set_governance`; `SetParams` that
    ///   removes a stress level a restriction holds a floor at (see `Engine::check_restricted_levels`)
    /// - from `V60`, `UpsertMarket` with a weekend margin `Engine::check_weekend_listing` refuses; and
    ///   changing a listed market's weekend margin without a notice or a vote (`Engine::check_listing_change`)
    /// - from `V70`, `SetFaultProof` with any error case of `Engine::set_fault_proof`
    /// - from `V76`, `SetParams` changing the rollover time or the corporate bounds outside their bounds
    ///   (`Engine::check_rollover_change`, `Engine::check_corporate_bounds_change`), and `UpsertMarket`
    ///   loosening a listed market's price rules without a notice or past its launch rules
    /// - from `V104`, `SetOptionSurface` with any error case of `Engine::set_option_surface`, and `UpsertMarket` or
    ///   `RelistMarkets` with any error case of `Engine::check_option_listing`
    /// - from `V107`, `SetBinaryVol` with any error case of `Engine::set_binary_vol`
    /// - `SetNotice` and `ClearNotice` with any error case of `Engine::set_notice` and `Engine::clear_notice`
    /// - `ApproveAward`, `SetAwardCap` and `SetNoteTerms`, which only a passed vote applies (`Engine::apply_proposal`)
    /// - from `V95`, `InitNotes` under a vote, or with any error case of `Engine::init_notes`
    /// - from `V90`, `CarryState` with any error case of `Engine::carry_state`
    /// - from `V94`, `SetSubAccountFactory` with any error case of `Engine::set_sub_account_factory`
    /// - from `V79`, `UpsertMarket` naming no minimum level distance, or moving one past its bounds
    /// - `SetParams` naming a portfolio grid that does not fit the markets listed, and `UpsertMarket` that
    ///   would leave a group's listed members on different asset classes or schedules, or one quoted outside
    ///   USD (`PortfolioGrid::check_listings`); from `V81`, `SetParams` changing the grid outside its launch
    ///   bounds or without a notice (`Engine::check_grid_change`); `RelistMarkets` with any error case of
    ///   `Engine::relist_markets`
    /// - from `V82`, `UpsertMarket` or `RelistMarkets` whose calendar shuts a listed market within seven
    ///   days at an instant its calendar in force has it open, outside a vote (`Engine::check_listing_change`)
    /// - from `V87`, `UpsertMarket` or `RelistMarkets` tightening a listed market's price rules, or changing
    ///   a futures market's contracts from its front on other than by adding after the last, without a
    ///   notice or a vote (`Engine::check_listing_change`)
    /// - from `V113`, `UpsertMarket` listing a new market when `MAX_LISTED_MARKETS` markets that are not binary
    ///   strikes are listed (`Engine::check_listing`)
    /// - from `V114`, any command carrying a collection or string past its cap (`AdminCommand::check_bounds`)
    ///
    /// A `voted` command is a passed vote's, whose seven days' notice replaces the parameter, markup
    /// and ceiling notices. From `V56` new parameters and listings set the baseline, and the values in
    /// force stay the stricter of it and the restrictions (`governance`).
    pub(crate) fn admin(&mut self, cmd: &AdminCommand, voted: bool, events: &mut Events) -> Result<(), String> {
        if self.protocol_version >= ProtocolVersion::V114 {
            cmd.check_bounds()?;
        }
        match cmd {
            AdminCommand::ScheduleCorporateAction(action) => self.schedule_corporate_action(action, voted, events)?,
            AdminCommand::SetAccessPolicy(policy) => {
                if policy.max_age_ms <= 0 || policy.source == crate::types::AccountId([0; 20]) {
                    return Err("access policy needs a nonzero source and positive freshness bound".into());
                }
                if self.access_policy.is_some() {
                    return Err("the access policy is already recorded".into());
                }
                self.access_policy = Some(policy.clone());
            }
            AdminCommand::SetParams(params) => {
                params.validate_for(self.protocol_version)?;
                if self.protocol_version >= ProtocolVersion::V8 {
                    params.check_closing_spread()?;
                }
                if self.protocol_version >= ProtocolVersion::V11 {
                    params.check_notional_weighting()?;
                }
                if self.protocol_version >= ProtocolVersion::V13 {
                    self.markets.values().try_for_each(|market| params.check_divergence_reachable(&market.spec))?;
                }
                if params.max_resting_orders != DEFAULT_MAX_RESTING_ORDERS
                    && self.protocol_version < ProtocolVersion::V14
                {
                    return Err(format!("a resting-order cap needs protocol {:?}", ProtocolVersion::V14));
                }
                let bounded = self.protocol_version >= ProtocolVersion::V35;
                if bounded {
                    self.check_rate_changes(params, voted)?;
                }
                self.check_restricted_levels(params)?;
                self.check_grid_listings(&params.portfolio_grid)?;
                self.check_guaranteed_caps_fit(params)?;
                let before = self.baseline_params().filter(|_| bounded);
                self.next_rollover = Some(self.rescheduled_rollover(&params.rollover));
                self.params = Some(params.clone());
                self.rebase(None);
                if bounded {
                    self.settle_rate_changes(before.as_ref(), params);
                }
                self.restress_all(events);
                let advance = (self.protocol_version >= ProtocolVersion::V12).then(|| Walk::Advance(Vec::new()));
                let check = (self.protocol_version >= ProtocolVersion::V6).then_some(Walk::Closeouts(Site::All));
                self.walks(advance.into_iter().chain(check).collect(), events);
            }
            AdminCommand::UpsertMarket(spec) => self.upsert_market(spec, voted, events)?,
            AdminCommand::RelistMarkets { specs } => self.relist_markets(specs, voted, events)?,
            AdminCommand::SetBenchmarkRate { benchmark, annual_bps } => {
                self.set_benchmark_rate(benchmark, *annual_bps)?
            }
            AdminCommand::SetBenchmarkRates(batch) => self.set_benchmark_rates(batch)?,
            AdminCommand::SetStressFloor { market, level } => {
                let levels = self.params.as_ref().ok_or("protocol params not set")?.stress_levels.len();
                if *level >= levels {
                    return Err(format!("stress level {level} does not exist"));
                }
                self.set_stress_floor(*market, *level)?;
                self.restress_all(events);
            }
            AdminCommand::SetReduceOnly { market: Some(id), reduce_only } => {
                self.markets.get_mut(id).ok_or("unknown market")?.reduce_only = *reduce_only;
            }
            AdminCommand::SetReduceOnly { market: None, reduce_only } => {
                if self.protocol_version < ProtocolVersion::V8 {
                    return Err("reduce-only for every market needs protocol V8".into());
                }
                self.global_reduce_only = *reduce_only;
            }
            AdminCommand::SetClientAuth(auth) => {
                if self.client_auth.is_some() {
                    return Err("client auth is already recorded".into());
                }
                self.client_auth = Some(auth.clone());
            }
            AdminCommand::SetToxicityNotional(weighting) => {
                let params = self.params.as_mut().ok_or("protocol params not set")?;
                if params.toxicity.notional.is_some() {
                    return Err("the parameters in force already weigh markouts by notional".into());
                }
                weighting.validate()?;
                params.toxicity.notional = Some(*weighting);
            }
            AdminCommand::SetOperator(operator) => {
                if self.operator.is_some() {
                    return Err("the operator is already recorded".into());
                }
                if operator.pq_key_id == Some(crate::eip712::B256::ZERO) {
                    return Err(crate::operator_bounds::ZERO_ID.into());
                }
                self.operator = Some(*operator);
            }
            AdminCommand::SetOperatorPqKey { address, pq_key_id } => self.set_operator_pq_key(*address, *pq_key_id)?,
            // Its checks and migrations run as the steps of a migration, which the phase the command applies in runs
            // to its outcome, one walk's member a unit in a micro-step (`activation`).
            AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. } => {
                self.start_activation(*version);
            }
            AdminCommand::InitEmissions(schedule) => self.init_emissions(schedule)?,
            AdminCommand::InitStaking(config) => self.init_staking(config)?,
            AdminCommand::AnnounceParams(notice) => self.announce_params(notice)?,
            AdminCommand::AnnounceMarkup { market, markup_bps, effective_at } => {
                self.announce_markup(*market, *markup_bps, *effective_at)?
            }
            AdminCommand::AnnounceListing { market, notice } => self.announce_listing(*market, notice)?,
            AdminCommand::RotateOperator { address, pq_key_id } => self.rotate_operator(*address, *pq_key_id)?,
            AdminCommand::SetCloseSpreadCeilings { ceilings } => self.install_close_spread_ceilings(ceilings)?,
            AdminCommand::AdoptCloseSpreadCeiling { market, max_close_spread_bps, effective_at, listing } => {
                self.adopt_close_spread_ceiling(*market, *max_close_spread_bps, *effective_at, listing.as_ref(), voted)?
            }
            AdminCommand::SetGovernance(config) => self.set_governance(config)?,
            AdminCommand::SetFaultProof(config) => self.set_fault_proof(config)?,
            AdminCommand::SetOptionSurface(change) => self.set_option_surface(change)?,
            AdminCommand::SetBinaryVol(change) => self.set_binary_vol(change)?,
            AdminCommand::SetNotice { text } => self.set_notice(text)?,
            AdminCommand::ClearNotice => self.clear_notice()?,
            AdminCommand::CarryState(part) => self.carry_state(part, voted, events)?,
            AdminCommand::SetSubAccountFactory(factory) => self.set_sub_account_factory(factory)?,
            // A passed vote applies these through `Engine::apply_proposal` alone, so every other path is refused.
            AdminCommand::ApproveAward(_) | AdminCommand::SetAwardCap(_) => {
                return Err("only a passed vote approves an award or moves the award cap".into());
            }
            AdminCommand::SetNoteTerms(_) => return Err("only a passed vote sets the senior notes' terms".into()),
            AdminCommand::InitNotes(_) if voted => {
                return Err("only the node starts the senior notes, in genesis".into());
            }
            AdminCommand::InitNotes(terms) => self.init_notes(terms, events)?,
        }
        Ok(())
    }

    /// Applies an admin command the node sequences unsigned: client auth, the operator, toxicity
    /// notional weighting, and protocol activation at any time, and genesis, which credits its house
    /// capital last.
    /// Error cases:
    /// - a corporate instruction, which only the signed operator channel accepts
    /// - from `V8`, an operator command once any deposit or house capital is credited
    /// - the emission schedule, which only the operator's signature initialises
    /// - a parameter, markup or listing notice or an operator rotation, which only the operator's signature
    ///   records
    /// - from `V56`, while rotation is on, a command only a vote applies (see
    ///   `Engine::refused_outside_vote`)
    /// - any error case of `admin`
    pub(crate) fn unsigned_admin(&mut self, cmd: &AdminCommand, events: &mut Events) -> Result<(), String> {
        if self.refused_outside_vote(cmd) {
            return Err("while rotation is on, only a passed vote applies this command".into());
        }
        if matches!(cmd, AdminCommand::ScheduleCorporateAction(_)) {
            return Err("corporate instructions require the signed operator channel".into());
        }
        if self.protocol_version >= ProtocolVersion::V8
            && cmd.is_operator_command()
            && (!self.credited_refs.is_empty() || !self.deposits.is_empty())
        {
            return Err("from protocol V8 the operator signs this command once funds are credited".into());
        }
        if matches!(cmd, AdminCommand::InitEmissions(_)) {
            return Err("the operator signs the emission schedule".into());
        }
        if matches!(
            cmd,
            AdminCommand::AnnounceParams(_)
                | AdminCommand::AnnounceMarkup { .. }
                | AdminCommand::AnnounceListing { .. }
                | AdminCommand::RotateOperator { .. }
        ) {
            return Err("the operator signs a parameter notice or a rotation".into());
        }
        self.admin(cmd, false, events)
    }

    /// Applies an admin command the operator signed. A command whose signature and nonce pass uses
    /// the nonce even if it is then refused, so it cannot be replayed from the log.
    /// Error cases:
    /// - before `V8`; the nonce is not used
    /// - a signature that is not the recorded operator's over this command, a nonce other than the
    ///   operator's next, or an expiry passed or too far ahead (see `Engine::authorise_admin`)
    /// - a command only the node sequences: `SetClientAuth`, `SetOperator`, `SetToxicityNotional`, or
    ///   `ActivateProtocol`
    /// - from `V56`, while rotation is on, a command only a vote applies (see
    ///   `Engine::refused_outside_vote`)
    /// - any error case of `admin`
    pub(crate) fn signed_admin(&mut self, req: &AdminRequest, events: &mut Events) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V8 {
            return Err("signed admin commands need protocol V8".into());
        }
        self.authorise_admin(&req.command, &req.auth).map_err(|reject| auth_failure(&reject))?;
        if !req.command.is_operator_command() {
            return Err("the operator may not send this command".into());
        }
        if self.refused_outside_vote(&req.command) {
            return Err("while rotation is on, only a passed vote changes this".into());
        }
        self.admin(&req.command, false, events)
    }

    /// Applies the admin command `cmd` carries: unsigned as the node sequences it, signed by the operator, or as a
    /// passed vote applies it.
    /// Error cases:
    /// - any error case of `unsigned_admin`, `signed_admin` or `apply_proposal`
    pub(crate) fn sequenced_admin(&mut self, cmd: &Command, events: &mut Events) -> Result<(), String> {
        match cmd {
            Command::Admin(cmd) => self.unsigned_admin(cmd, events),
            Command::SignedAdmin(req) => self.signed_admin(req, events),
            Command::ApplyProposal(voted) => self.apply_proposal(voted, events),
            _ => unreachable!("only an admin command, signed or voted, applies as one"),
        }
    }
}

/// The outcome of an admin command: `AdminApplied`, or `AdminRejected` for its refusal.
pub(crate) fn admin_event(result: Result<(), String>) -> Event {
    match result {
        Ok(()) => Event::AdminApplied,
        Err(reason) => Event::AdminRejected { reason },
    }
}
