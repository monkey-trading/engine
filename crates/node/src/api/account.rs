//! `GET /v1/accounts/{address}`: one account's balance, equity, margin, initial and maintenance
//! requirements, withdrawable cash and maximum leverage in each market, positions, orders, toxicity,
//! each position's close-out and close fee, from `V59` its volume tier, from `V60` the weekend
//! margin each position needs, from `V79` each position's take profit and stop loss, from `V97` the premium each
//! guaranteed stop would charge, from `V103` its knock-outs' levels, premiums and margin, with a bear knock-out's
//! position as its holder sees it (`trader_view`), under a grid in force its portfolio requirement, from `V94` its owner, for a
//! sub-account, or its sub-accounts, and from `V95` its senior notes, and from `V107` its binary options; and its mirrored
//! MONKEY stake, which from `V110` a slash lowers. `GET /v1/accounts/{address}/stake` gives that stake for any address,
//! credited or not.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use engine_core::account::{Position, RestingOrder};
use engine_core::emissions::TokenUnits;
use engine_core::knock_out::KnockOutStanding;
use engine_core::levels::PositionLevels;
use engine_core::portfolio::PortfolioStanding;
use engine_core::sub_accounts::SubAccount;
use engine_core::types::{AccountId, MarketId, OrderId};
use engine_core::{Engine, Fixed};
use serde::Serialize;
use tracing::Span;
use tracing::field::display;

use crate::api::binaries;
use crate::api::notes::{self, HoldingView};
use crate::api::trader_view::Bears;
use crate::api::{ApiError, ApiResult, ApiState};

#[derive(Serialize)]
pub(crate) struct AccountView {
    balance: Fixed,
    #[serde(skip_serializing_if = "Fixed::is_zero")]
    unfinalised_deposits: Fixed,
    equity: Fixed,
    margin: Fixed,
    /// The initial requirement, from `V64` at the account's tier's margin floor, the maintenance
    /// requirement a close-out reads, the withdrawable cash and each market's maximum leverage.
    #[serde(flatten)]
    standing: engine_core::engine::MarginStanding,
    positions: BTreeMap<MarketId, Position>,
    orders: BTreeMap<OrderId, RestingOrder>,
    /// The `V11` score in whole bps, before `V54`; zero from it.
    toxicity_bps: i64,
    /// From `V54`, the toxicity score, its decayed fills, its tier and the spread the tier adds; from `V98` a
    /// sub-account's are its owner's.
    #[serde(skip_serializing_if = "Option::is_none")]
    toxicity: Option<engine_core::toxicity::ToxicityStanding>,
    /// Where each position's market must reach for the account to fall below its close-out level.
    closeouts: Vec<crate::stats::PositionCloseout>,
    /// From `V55`, what closing each position pays now: its open time, the fee rate and when it falls.
    close_fees: BTreeMap<MarketId, engine_core::holding_fee::CloseFee>,
    /// From `V59`, the volume tier, the counted and pending volume, the progress towards each tier and
    /// each market's best-price bound; from `V98` the owner's, counted across all its accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    volume: Option<engine_core::volume_tier::VolumeStanding>,
    /// From `V60`, for each position in a market with a weekend margin, when it applies and the
    /// margin requirement the account must meet when its weekend gap starts, at its marks now.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    weekend_margins: BTreeMap<MarketId, engine_core::weekend::WeekendRequirement>,
    /// From `V79`, each position's take profit and stop loss, by market, each left out while unset; from
    /// `V96` its trailing stop's bps and the stop it stands at now.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    levels: BTreeMap<MarketId, LevelsView>,
    /// From `V97`, the premium each guaranteed stop would charge now on its position, by market, in USD: what
    /// `initial_margin` and `withdrawable` hold back for them, in all.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    guaranteed_stops: BTreeMap<MarketId, Fixed>,
    /// From `V103`, each knock-out position's level, the premium held on it and what it can lose, by market, in USD;
    /// `initial_margin` and `withdrawable` hold that back.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    knock_outs: BTreeMap<MarketId, KnockOutStanding>,
    /// From `V81`, while the parameters name a grid, the portfolio requirement at the market's bands and
    /// at initial bands, the close-out level's share of it, and each offset group's part. The
    /// maintenance requirement and the close-outs read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    portfolio_margin: Option<PortfolioStanding>,
    /// From `V94`, for a sub-account, its owner and index.
    #[serde(skip_serializing_if = "Option::is_none")]
    sub_account_of: Option<SubAccount>,
    /// From `V94`, the sub-accounts the account owns, by index.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sub_accounts: Vec<SubAccountEntry>,
    /// From `V95`, the account's senior notes: its claim, what it is worth now and any part a queued redemption
    /// names. They are not margin collateral, so `equity` leaves them out.
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<HoldingView>,
    /// From `V25`, the account's MONKEY stake as the engine mirrors it, in base units: its stake and pending unstake in
    /// the staking contract until an unstake completes, less, from `V110`, what slashes took. Left out while zero.
    #[serde(skip_serializing_if = "unstaked")]
    staked: TokenUnits,
    /// From `V107`, the account's binary options by strike market: yes or no, its contracts, what it paid for each,
    /// what selling back pays now and what it pays if it wins. Binary contracts are not margin and not positions.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    binaries: BTreeMap<MarketId, binaries::HoldingView>,
}

/// An address's mirrored MONKEY stake, in base units: its stake and pending unstake in the staking contract until an
/// unstake completes, less, from `V110`, what slashes took.
#[derive(Serialize)]
pub(crate) struct StakeView {
    account: AccountId,
    staked: TokenUnits,
}

/// One of an owner's sub-accounts.
#[derive(Serialize)]
pub(crate) struct SubAccountEntry {
    index: u8,
    account: AccountId,
}

/// A position's levels as the account read gives them: a trailing stop as its bps and where it stands.
#[derive(Serialize)]
struct LevelsView {
    #[serde(skip_serializing_if = "Option::is_none")]
    take_profit: Option<Fixed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_loss: Option<Fixed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trail_bps: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailing_stop: Option<Fixed>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    guaranteed_stop: bool,
}

impl LevelsView {
    fn of(e: &Engine, id: AccountId, market: MarketId, levels: &PositionLevels) -> Self {
        LevelsView {
            take_profit: levels.take_profit,
            stop_loss: levels.stop_loss,
            trail_bps: levels.trail.map(|trail| trail.bps),
            trailing_stop: e.trailing_stop(id, market),
            guaranteed_stop: levels.guaranteed,
        }
    }
}

/// One account's balance, equity, margin, initial and maintenance requirements, withdrawable cash,
/// maximum leverage in each market, positions, orders, each position's close-out and close fee, its
/// volume tier, the weekend margin each position needs, each position's levels, and, from `V81` while
/// the parameters name a grid, its portfolio requirement.
/// Error cases:
/// - the address is malformed
/// - the account has never been credited
/// - the sequencer has stopped
pub(super) async fn account(State(s): State<ApiState>, Path(address): Path<String>) -> ApiResult<AccountView> {
    let id: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(id));
    let view = s.read(move |e| account_view(e, id)).await?;
    Ok(Json(view.ok_or(ApiError::NotFound)?))
}

/// `GET /v1/accounts/{address}/stake`: an address's MONKEY stake as the engine mirrors it, whether or not it was ever
/// credited, so a staker that never deposited reads its stake, and a slash of it, as the account read gives a trader
/// its `staked`; zero for an address that stakes nothing.
/// Error cases:
/// - the address does not parse
/// - the sequencer has stopped
pub(super) async fn stake(State(s): State<ApiState>, Path(address): Path<String>) -> ApiResult<StakeView> {
    let account: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(account));
    let staked = s.read(move |e| e.staked(account)).await?;
    Ok(Json(StakeView { account, staked }))
}

/// `account`'s read from `e`, or `None` for an account never credited.
pub(crate) fn account_view(e: &Engine, id: AccountId) -> Option<AccountView> {
    let acct = e.accounts().get(&id)?;
    let (equity, margin) = e.equity_and_margin(acct, None);
    let rules = e.portfolio_rules();
    let requirement = if rules.is_some() { e.equity_and_closeout_requirement(acct).1 } else { margin };
    let standing = crate::stats::AccountStanding { equity, requirement, per_position: margin };
    let closeouts = crate::stats::account_closeouts(e, acct, standing);
    // The engine refuses any listing or parameters the grid does not fit, so the read always fits.
    let bears = Bears::of(e);
    let portfolio_margin = rules.and_then(|grid| e.portfolio_standing(id, grid).ok().flatten());
    Some(AccountView {
        balance: acct.balance,
        unfinalised_deposits: acct.unfinalised_deposits,
        equity,
        margin,
        standing: e.margin_standing(id)?,
        positions: acct
            .positions
            .iter()
            .map(|(market, held)| (*market, Position { qty: bears.qty(*market, held.qty), ..*held }))
            .collect(),
        orders: acct.orders.whole().clone(),
        toxicity_bps: acct.toxicity_bps,
        toxicity: e.toxicity_standing(id),
        closeouts,
        close_fees: e.close_fees(id),
        volume: e.volume_standing(id),
        weekend_margins: e.weekend_requirements(id),
        levels: acct.levels.iter().map(|(market, levels)| (*market, LevelsView::of(e, id, *market, levels))).collect(),
        guaranteed_stops: e.guaranteed_premiums(acct),
        knock_outs: e.knock_out_standing(id),
        portfolio_margin,
        sub_account_of: e.sub_account(id),
        sub_accounts: e
            .sub_accounts_of(id)
            .into_iter()
            .map(|(index, account)| SubAccountEntry { index, account })
            .collect(),
        notes: notes::holding(e, id),
        staked: e.staked(id),
        binaries: binaries::holdings(e, id),
    })
}

/// Whether `staked` is no stake, which the account read leaves out.
fn unstaked(staked: &TokenUnits) -> bool {
    staked.0 == 0
}
