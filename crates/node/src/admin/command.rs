//! The admin command each `engine admin` action sends, built from its arguments and the TOML files
//! they name, checked as the node would check them before anything is signed.

use std::path::Path;

use anyhow::{Context, anyhow, bail};
use engine_core::command::AdminCommand;
use engine_core::corporate::CorporateAction;
use engine_core::emissions::EmissionSchedule;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
use engine_core::notice::check_notice_text;
use engine_core::operator_bounds::{ParamsNotice, StressSettings};
use engine_core::params::ProtocolParams;
use engine_core::portfolio::PortfolioGrid;
use engine_core::protocol::ProtocolVersion;
use engine_core::spread_tier::check_spread_tiers;

use crate::admin::{AdminAction, input, pq_file};

impl AdminAction {
    /// The admin command this action sends.
    /// Error cases:
    /// - a spec, grid or parameters file cannot be read, does not parse, or fails validation
    /// - notice text `check_notice_text` refuses
    pub(super) fn command(self) -> anyhow::Result<AdminCommand> {
        Ok(match self {
            AdminAction::ScheduleCorporateAction { file } => {
                let action: CorporateAction = input::read_toml(&file)?;
                action.validate().map_err(anyhow::Error::msg)?;
                AdminCommand::ScheduleCorporateAction(action)
            }
            AdminAction::UpsertMarket { file } => AdminCommand::UpsertMarket(read_spec(&file)?),
            AdminAction::RelistMarkets { files } => AdminCommand::RelistMarkets {
                specs: files.iter().map(|file| read_spec(file)).collect::<Result<_, _>>()?,
            },
            AdminAction::SetParams { file } => AdminCommand::SetParams(read_params(&file)?),
            AdminAction::SetBenchmarkRate { benchmark, annual_bps } => {
                AdminCommand::SetBenchmarkRate { benchmark, annual_bps }
            }
            AdminAction::SyncBenchmarks { .. } | AdminAction::SyncBinaryVol { .. } => {
                bail!("publisher sync is asynchronous")
            }
            AdminAction::DeliverSecrets(_)
            | AdminAction::SecretsStatus(_)
            | AdminAction::SignAdmission(_)
            | AdminAction::SignRegistration(_)
            | AdminAction::SignTakeOver(_)
            | AdminAction::PqKeygen { .. } => {
                bail!("secrets, admissions, registrations, take-overs and keys take no admin command")
            }
            AdminAction::SetNotice { text } => {
                check_notice_text(&text).map_err(anyhow::Error::msg)?;
                AdminCommand::SetNotice { text }
            }
            AdminAction::ClearNotice => AdminCommand::ClearNotice,
            AdminAction::SetOptionSurface(args) => AdminCommand::SetOptionSurface(args.into()),
            AdminAction::SetBinaryVol(args) => AdminCommand::SetBinaryVol(args.into()),
            AdminAction::SetStressFloor { level, market } => AdminCommand::SetStressFloor { market, level },
            AdminAction::SetReduceOnly { reduce_only, market } => AdminCommand::SetReduceOnly { market, reduce_only },
            AdminAction::AnnounceParams {
                profit_fee_bps,
                closeout_level_bps,
                stress_from,
                score_tiers_from,
                profit_fee_curve_from,
                volume_tiers_from,
                rollover_from,
                corporate_bounds_from,
                portfolio_grid,
                series,
                pre_open_from,
                effective_at,
            } => {
                let stress = stress_from.map(|file| read_params(&file).map(|params| StressSettings::of(&params)));
                let tiers = score_tiers_from.map(|file| read_params(&file).map(|params| params.toxicity.score_tiers));
                let curve = profit_fee_curve_from.map(|file| read_params(&file).map(|params| params.profit_fee_curve));
                let volume_tiers = volume_tiers_from.map(|file| read_params(&file).map(|params| params.volume_tiers));
                let rollover = rollover_from.map(|file| read_params(&file).map(|params| params.rollover));
                let bounds = corporate_bounds_from.map(|file| read_params(&file).map(|params| params.corporate_bounds));
                let grid = portfolio_grid.map(|file| read_grid(&file));
                let options = series.options_from.map(|file| {
                    read_params(&file)?.options.with_context(|| format!("{} names no [options]", file.display()))
                });
                let binaries = series.binaries_from.map(|file| {
                    read_params(&file)?
                        .binaries
                        .into_inner()
                        .with_context(|| format!("{} names no [binaries]", file.display()))
                });
                let pre_open = pre_open_from.map(|file| {
                    read_params(&file)?.pre_open.with_context(|| format!("{} names no [pre_open]", file.display()))
                });
                AdminCommand::AnnounceParams(ParamsNotice {
                    profit_fee_bps,
                    closeout_level_bps,
                    stress: stress.transpose()?,
                    score_tiers: tiers.transpose()?,
                    profit_fee_curve: curve.transpose()?,
                    volume_tiers: volume_tiers.transpose()?,
                    rollover: rollover.transpose()?,
                    corporate_bounds: bounds.transpose()?,
                    portfolio_grid: grid.transpose()?,
                    options: options.transpose()?,
                    binaries: binaries.transpose()?.map(Box::new),
                    pre_open: pre_open.transpose()?,
                    effective_at: effective_at.timestamp_millis(),
                })
            }
            AdminAction::AnnounceMarkup { market, markup_bps, effective_at } => {
                AdminCommand::AnnounceMarkup { market, markup_bps, effective_at: effective_at.timestamp_millis() }
            }
            AdminAction::AnnounceListing {
                market,
                spreads_from,
                margins_from,
                markup_bps,
                weekend_margin_bps,
                price_rules_from,
                min_level_distance_bps,
                contracts_from,
                guaranteed_stop_from,
                sources_from,
                effective_at,
            } => {
                let notice = ListingNotice {
                    spread_tiers: spreads_from
                        .map(|file| read_spec(&file).map(|spec| spec.spread_tiers))
                        .transpose()?,
                    margin_tiers: margins_from
                        .map(|file| read_spec(&file).map(|spec| spec.margin_tiers))
                        .transpose()?,
                    markup_bps,
                    weekend_margin_bps,
                    price_rules: price_rules_from
                        .map(|file| read_spec(&file).map(|spec| spec.price_rules))
                        .transpose()?,
                    min_level_distance_bps,
                    contracts: contracts_from.map(|file| read_spec(&file).map(|spec| spec.contracts)).transpose()?,
                    effective_at: effective_at.timestamp_millis(),
                    guaranteed_stop: guaranteed_stop_from
                        .map(|file| {
                            read_spec(&file)?
                                .guaranteed_stop
                                .ok_or_else(|| anyhow!("{} names no guaranteed_stop", file.display()))
                        })
                        .transpose()?,
                    sources: sources_from.map(|file| read_spec(&file).map(|spec| spec.sources)).transpose()?,
                };
                AdminCommand::AnnounceListing { market, notice }
            }
            AdminAction::RotateOperator { address, new_pq_key_file, .. } => {
                let pq_key_id = new_pq_key_file.map(|file| pq_file::read_public_key(&file)).transpose()?;
                AdminCommand::RotateOperator { address, pq_key_id: pq_key_id.map(|key| key.key_id()) }
            }
            AdminAction::InitEmissions { start, period_budget } => {
                AdminCommand::InitEmissions(EmissionSchedule { start_ms: start.timestamp_millis(), period_budget })
            }
            AdminAction::InitStaking { start, liquidity_floor, epoch_ms, cooldown_ms, secrets_file: _ } => {
                AdminCommand::InitStaking(engine_core::staking::StakingConfig {
                    liquidity_floor,
                    epoch_ms,
                    start_ms: start.timestamp_millis(),
                    cooldown_ms,
                })
            }
            AdminAction::AdoptCloseSpreadCeiling { market, max_close_spread_bps, effective_at, listing } => {
                AdminCommand::AdoptCloseSpreadCeiling {
                    market,
                    max_close_spread_bps,
                    effective_at: effective_at.timestamp_millis(),
                    listing: listing.map(|file| read_spec(&file)).transpose()?,
                }
            }
        })
    }
}

/// The market spec in `file`, checked as the node, which runs the latest version, would list it.
/// Error cases:
/// - a file that cannot be read or parsed
/// - a spec that fails `MarketSpec::check_bounds`, `MarketSpec::validate` or `check_spread_tiers`
fn read_spec(file: &Path) -> anyhow::Result<MarketSpec> {
    let spec: MarketSpec = input::read_toml(file)?;
    spec.check_bounds()
        .and_then(|()| spec.validate())
        .and_then(|()| check_spread_tiers(&spec.spread_tiers, spec.asset_class, ProtocolVersion::LATEST))
        .map_err(anyhow::Error::msg)
        .with_context(|| file.display().to_string())?;
    Ok(spec)
}

/// The offset grid in `file`, a TOML file holding `groups = [...]`, checked for structure.
/// Error cases:
/// - a file that cannot be read or parsed
/// - a grid that fails `PortfolioGrid::validate`
fn read_grid(file: &Path) -> anyhow::Result<PortfolioGrid> {
    let grid: PortfolioGrid = input::read_toml(file)?;
    grid.validate().map_err(anyhow::Error::msg).with_context(|| file.display().to_string())?;
    Ok(grid)
}

/// The parameters in `file`, checked as the node, which runs the latest version, would apply them.
/// Error cases:
/// - a file that cannot be read or parsed
/// - parameters that fail `check_bounds`, `validate_for`, `check_closing_spread` or `check_notional_weighting`
fn read_params(file: &Path) -> anyhow::Result<ProtocolParams> {
    let params: ProtocolParams = input::read_toml(file)?;
    params
        .check_bounds()
        .and_then(|()| params.validate_for(ProtocolVersion::LATEST))
        .and_then(|()| params.check_closing_spread())
        .and_then(|()| params.check_notional_weighting())
        .map_err(anyhow::Error::msg)
        .with_context(|| file.display().to_string())?;
    Ok(params)
}

#[cfg(test)]
#[path = "level_tests.rs"]
mod level_tests;

#[cfg(test)]
#[path = "contracts_tests.rs"]
mod contracts_tests;

#[cfg(test)]
#[path = "portfolio_tests.rs"]
mod portfolio_tests;
