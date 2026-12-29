//! From `V114`, the caps on what a listing, the parameters and every other admin command carry, checked when the
//! command applies and when a vote carrying it is mirrored, before anything reads it, so no refusal echoes it.

use std::collections::BTreeSet;

use crate::awards::MAX_ADVISORY_CHARS;
use crate::benchmark::MAX_BENCHMARK_RATES;
use crate::binary::{BinaryExpiry, BinaryParams, MAX_UNDERLYINGS};
use crate::bounds::{
    MAX_BENCHMARK_NAME_BYTES, MAX_BENCHMARK_NAMES, MAX_BINARY_EXPIRIES, MAX_CLOSED_DATES, MAX_CONTRACT_CODE_BYTES,
    MAX_CORPORATE_ID_BYTES, MAX_DATED_CLOSURES, MAX_FUTURES_CONTRACTS, MAX_GRID_GROUPS, MAX_GROUP_MEMBERS,
    MAX_GROUP_NAME_BYTES, MAX_HOUR_FACTORS, MAX_MARGIN_BANDS, MAX_QUOTE_SOURCES, MAX_REFERENCE_BYTES,
    MAX_SOURCE_NAME_BYTES, MAX_SPECIAL_SESSIONS, MAX_SPREAD_BANDS, MAX_STRESS_LEVELS, MAX_STRIKE_STEPS,
    MAX_SYMBOL_BYTES, MAX_TAIL_BANDS, MAX_TAIL_FLOORS, MAX_TOXICITY_TIERS, MAX_VOL_RATIOS, MAX_WEEKLY_WINDOWS,
    check_bytes, check_count,
};
use crate::command::AdminCommand;
use crate::engine::Engine;
use crate::futures::FuturesContract;
use crate::holding_fee::MAX_CURVE_POINTS;
use crate::listing_bounds::ListingNotice;
use crate::market::{ListedSource, MAX_LISTED_MARKETS, MarketSpec};
use crate::notes::MAX_BOOSTS;
use crate::notice::MAX_NOTICE_CHARS;
use crate::operator_bounds::ParamsNotice;
use crate::params::ProtocolParams;
use crate::portfolio::PortfolioGrid;
use crate::protocol::ProtocolVersion;
use crate::session::Schedule;
use crate::volume_tier::MAX_VOLUME_TIERS;

impl AdminCommand {
    /// Checks every collection and string the command carries is within its cap, naming the cap and echoing none of
    /// what it carries.
    /// Error cases:
    /// - a listing `MarketSpec::check_bounds` refuses, in a listing, relisting, ceiling adoption or listing notice
    /// - parameters `ProtocolParams::check_bounds` refuses, set or announced
    /// - more listings or ceilings than `MAX_LISTED_MARKETS`
    /// - a benchmark name over `MAX_BENCHMARK_NAME_BYTES`, or a batch naming more than `MAX_BENCHMARK_NAMES` checked
    /// - a corporate action id over `MAX_CORPORATE_ID_BYTES`, or a legacy deposit's reference over
    ///   `MAX_REFERENCE_BYTES`
    /// - a batch of more rates than `MAX_BENCHMARK_RATES`, an award's advisory id over `MAX_ADVISORY_CHARS` bytes, the
    ///   senior notes' terms with more tier boosts than `MAX_BOOSTS`, or a notice over `MAX_NOTICE_CHARS` characters'
    ///   bytes
    pub(crate) fn check_bounds(&self) -> Result<(), String> {
        match self {
            AdminCommand::UpsertMarket(spec) => spec.check_bounds(),
            AdminCommand::RelistMarkets { specs } => {
                check_count("listings", specs.len(), MAX_LISTED_MARKETS)?;
                specs.iter().try_for_each(MarketSpec::check_bounds)
            }
            AdminCommand::AdoptCloseSpreadCeiling { listing, .. } => {
                listing.as_ref().map_or(Ok(()), MarketSpec::check_bounds)
            }
            AdminCommand::AnnounceListing { notice, .. } => notice.check_bounds(),
            AdminCommand::SetCloseSpreadCeilings { ceilings } => {
                check_count("close-spread ceilings", ceilings.len(), MAX_LISTED_MARKETS)
            }
            AdminCommand::SetParams(params) => params.check_bounds(),
            AdminCommand::AnnounceParams(notice) => notice.check_bounds(),
            AdminCommand::SetBenchmarkRate { benchmark, .. } => {
                check_bytes("a benchmark's name", benchmark, MAX_BENCHMARK_NAME_BYTES)
            }
            AdminCommand::SetBenchmarkRates(batch) => {
                check_count("checked benchmarks", batch.checked.len(), MAX_BENCHMARK_NAMES)?;
                check_count("benchmark rates in a batch", batch.rates.len(), MAX_BENCHMARK_RATES)?;
                let names = batch.checked.iter().chain(batch.rates.iter().map(|rate| &rate.benchmark));
                names.into_iter().try_for_each(|name| check_bytes("a benchmark's name", name, MAX_BENCHMARK_NAME_BYTES))
            }
            AdminCommand::ScheduleCorporateAction(action) => {
                check_bytes("a corporate action's id", &action.id, MAX_CORPORATE_ID_BYTES)
            }
            AdminCommand::ActivateCustodyFinality { legacy_deposits, .. } => legacy_deposits
                .iter()
                .try_for_each(|deposit| check_bytes("a custody reference", &deposit.chain_ref, MAX_REFERENCE_BYTES)),
            AdminCommand::ApproveAward(approval) => {
                check_bytes("an award's advisory id", &approval.advisory, MAX_ADVISORY_CHARS)
            }
            AdminCommand::InitNotes(terms) | AdminCommand::SetNoteTerms(terms) => {
                check_count("tier boosts", terms.tier_boosts_bps.len(), MAX_BOOSTS)
            }
            AdminCommand::SetNotice { text } => check_bytes("the notice", text, 4 * MAX_NOTICE_CHARS),
            _ => Ok(()),
        }
    }
}

impl Engine {
    /// From `V114`, checks the benchmark names the engine keeps, its rates' and its dated histories', stay within
    /// `MAX_BENCHMARK_NAMES` once `names` are added.
    /// Error cases:
    /// - from `V114`, more names kept than `MAX_BENCHMARK_NAMES`
    pub(crate) fn check_benchmark_names<'a>(&self, names: impl IntoIterator<Item = &'a String>) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V114 {
            return Ok(());
        }
        let kept: BTreeSet<&String> = self.benchmarks.keys().chain(self.benchmark_history.keys()).collect();
        let added: BTreeSet<&String> = names.into_iter().filter(|name| !kept.contains(name)).collect();
        check_count("benchmark names kept", kept.len() + added.len(), MAX_BENCHMARK_NAMES)
    }
}

impl MarketSpec {
    /// Checks every collection and string the listing carries is within its cap.
    /// Error cases:
    /// - a symbol, a futures contract's code or a financing benchmark's name over its cap
    /// - more weekly windows, closed dates, dated closures or special sessions in the calendar than their caps
    /// - more margin or spread bands, or futures contracts, than their caps
    /// - a binary whose expiry names more strike steps than `MAX_STRIKE_STEPS`
    /// - sources `check_sources` refuses
    pub fn check_bounds(&self) -> Result<(), String> {
        check_bytes("the symbol", &self.symbol, MAX_SYMBOL_BYTES)?;
        if let Schedule::Weekly { windows, closed_dates, closures, special_sessions, .. } = &self.schedule {
            check_count("weekly windows", windows.len(), MAX_WEEKLY_WINDOWS)?;
            check_count("closed dates", closed_dates.len(), MAX_CLOSED_DATES)?;
            check_count("dated closures", closures.len(), MAX_DATED_CLOSURES)?;
            check_count("special sessions", special_sessions.len(), MAX_SPECIAL_SESSIONS)?;
        }
        check_count("margin bands", self.margin_tiers.len(), MAX_MARGIN_BANDS)?;
        check_count("spread bands", self.spread_tiers.len(), MAX_SPREAD_BANDS)?;
        check_contracts(&self.contracts)?;
        check_bytes("the financing benchmark's name", &self.financing.benchmark, MAX_BENCHMARK_NAME_BYTES)?;
        check_sources(&self.sources)?;
        self.binary.as_ref().map_or(Ok(()), |binary| check_expiry(&binary.terms))
    }
}

impl ListingNotice {
    /// Checks every collection the notice carries is within its cap.
    /// Error cases:
    /// - more margin or spread bands, or futures contracts, than their caps, or a contract's code over its cap
    /// - sources `check_sources` refuses
    pub fn check_bounds(&self) -> Result<(), String> {
        check_count("margin bands", self.margin_tiers.as_ref().map_or(0, Vec::len), MAX_MARGIN_BANDS)?;
        check_count("spread bands", self.spread_tiers.as_ref().map_or(0, Vec::len), MAX_SPREAD_BANDS)?;
        self.contracts.as_deref().map_or(Ok(()), check_contracts)?;
        self.sources.as_deref().map_or(Ok(()), check_sources)
    }
}

impl ProtocolParams {
    /// Checks every collection and string the parameters carry is within its cap, those `ProtocolParams::validate`
    /// also holds to included, so a vote stores none past its cap.
    /// Error cases:
    /// - more stress levels, volume tiers, profit fee curve points, or toxicity tiers or score tiers, than their caps
    /// - a portfolio grid `check_grid` refuses, or binary parameters `check_binaries` refuses
    pub fn check_bounds(&self) -> Result<(), String> {
        check_count("stress levels", self.stress_levels.len(), MAX_STRESS_LEVELS)?;
        check_count("volume tiers", self.volume_tiers.len(), MAX_VOLUME_TIERS)?;
        check_count("profit fee curve points", self.profit_fee_curve.len(), MAX_CURVE_POINTS)?;
        check_count("toxicity tiers", self.toxicity.tiers.len(), MAX_TOXICITY_TIERS)?;
        check_count("toxicity score tiers", self.toxicity.score_tiers.len(), MAX_TOXICITY_TIERS)?;
        check_grid(&self.portfolio_grid)?;
        self.binaries.as_ref().map_or(Ok(()), check_binaries)
    }
}

impl ParamsNotice {
    /// Checks every collection and string the notice carries is within its cap.
    /// Error cases:
    /// - more stress levels, volume tiers, profit fee curve points or score tiers than their caps
    /// - a portfolio grid `check_grid` refuses, or binary parameters `check_binaries` refuses
    pub fn check_bounds(&self) -> Result<(), String> {
        let levels = self.stress.as_ref().map_or(0, |stress| stress.levels.len());
        check_count("stress levels", levels, MAX_STRESS_LEVELS)?;
        check_count("volume tiers", self.volume_tiers.as_ref().map_or(0, Vec::len), MAX_VOLUME_TIERS)?;
        let points = self.profit_fee_curve.as_ref().map_or(0, Vec::len);
        check_count("profit fee curve points", points, MAX_CURVE_POINTS)?;
        check_count("toxicity score tiers", self.score_tiers.as_ref().map_or(0, Vec::len), MAX_TOXICITY_TIERS)?;
        self.portfolio_grid.as_ref().map_or(Ok(()), check_grid)?;
        self.binaries.as_deref().map_or(Ok(()), check_binaries)
    }
}

/// Checks a listing's futures contracts against their caps.
/// Error cases:
/// - more contracts than `MAX_FUTURES_CONTRACTS`, or a contract's code over `MAX_CONTRACT_CODE_BYTES`
fn check_contracts(contracts: &[FuturesContract]) -> Result<(), String> {
    check_count("futures contracts", contracts.len(), MAX_FUTURES_CONTRACTS)?;
    let code = |contract: &FuturesContract| {
        check_bytes("a futures contract's code", &contract.contract, MAX_CONTRACT_CODE_BYTES)
    };
    contracts.iter().try_for_each(code)
}

/// Checks a listing's sources against their caps.
/// Error cases:
/// - more sources than `MAX_QUOTE_SOURCES`, or a source's name over `MAX_SOURCE_NAME_BYTES` or product over
///   `MAX_SYMBOL_BYTES`
/// - a source mapping more contracts than `MAX_FUTURES_CONTRACTS`, a contract's code over `MAX_CONTRACT_CODE_BYTES` or
///   its symbol over `MAX_SYMBOL_BYTES`
fn check_sources(sources: &[ListedSource]) -> Result<(), String> {
    check_count("sources", sources.len(), MAX_QUOTE_SOURCES)?;
    sources.iter().try_for_each(|source| {
        check_bytes("a source's name", &source.name, MAX_SOURCE_NAME_BYTES)?;
        check_bytes("a source's product", &source.product, MAX_SYMBOL_BYTES)?;
        check_count("contracts a source maps", source.contracts.len(), MAX_FUTURES_CONTRACTS)?;
        source.contracts.iter().try_for_each(|(contract, symbol)| {
            check_bytes("a futures contract's code", contract, MAX_CONTRACT_CODE_BYTES)?;
            check_bytes("a source's symbol for a contract", symbol, MAX_SYMBOL_BYTES)
        })
    })
}

/// Checks the portfolio grid against its caps.
/// Error cases:
/// - more offset groups than `MAX_GRID_GROUPS`, a group with more members than `MAX_GROUP_MEMBERS`, or a group's name
///   over `MAX_GROUP_NAME_BYTES`
fn check_grid(grid: &PortfolioGrid) -> Result<(), String> {
    check_count("offset groups", grid.groups.len(), MAX_GRID_GROUPS)?;
    grid.groups.iter().try_for_each(|group| {
        check_bytes("an offset group's name", &group.name, MAX_GROUP_NAME_BYTES)?;
        check_count("members of an offset group", group.members.len(), MAX_GROUP_MEMBERS)
    })
}

/// Checks binary parameters against their caps.
/// Error cases:
/// - more underlyings than `MAX_UNDERLYINGS`
/// - an underlying naming more expiries, tail floors, volatility ratios or hourly factors than their caps, or a tail
///   floor more rows on a side than `MAX_TAIL_BANDS`
/// - an expiry `check_expiry` refuses
fn check_binaries(binaries: &BinaryParams) -> Result<(), String> {
    check_count("binary underlyings", binaries.underlyings.len(), MAX_UNDERLYINGS)?;
    binaries.underlyings.iter().try_for_each(|underlying| {
        check_count("binary expiries", underlying.expiries.len(), MAX_BINARY_EXPIRIES)?;
        check_count("hourly volatility factors", underlying.hour_factor_bps.len(), MAX_HOUR_FACTORS)?;
        check_count("tail floors", underlying.tail_floors.len(), MAX_TAIL_FLOORS)?;
        check_count("volatility ratios", underlying.vol_ratio_by_life_bps.len(), MAX_VOL_RATIOS)?;
        underlying.tail_floors.iter().try_for_each(|floor| {
            check_count("tail floor rows above the index", floor.up_bps.len(), MAX_TAIL_BANDS)?;
            check_count("tail floor rows below the index", floor.down_bps.len(), MAX_TAIL_BANDS)
        })?;
        underlying.expiries.iter().try_for_each(check_expiry)
    })
}

/// Checks a binary expiry's terms against their caps.
/// Error cases:
/// - more strike steps than `MAX_STRIKE_STEPS`
fn check_expiry(expiry: &BinaryExpiry) -> Result<(), String> {
    check_count("strike steps", expiry.strike_steps_tenths.len(), MAX_STRIKE_STEPS)
}
