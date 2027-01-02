//! An account's equity, margin requirement and, from `V64`, initial requirement at marks; from `V84`,
//! while a grid applies, the initial requirement is the portfolio requirement at initial bands.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::Fixed;
use crate::account::{Account, Position};
use crate::engine::{Engine, MarketState};
use crate::fixed::Rounding;
use crate::portfolio::{Basis, at_mark};
use crate::types::{AccountId, MarketId};
use crate::volume_tier::TierMargin;

/// An account's initial and maintenance requirements, withdrawable cash and maximum leverage in each
/// market, as the account read gives them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct MarginStanding {
    /// What a fill that adds risk, and a withdrawal, must leave equity at or above, at marks now:
    /// from `V64` each margin band charged at least the account's tier's floor, from `V106` less its tier's
    /// discount, and from `V60` each
    /// position in a market whose weekend margin applies now at least that, band by band; from `V84`,
    /// while a grid applies, the portfolio requirement on those bands, with no credit for a group while
    /// a member the account holds cannot trade.
    pub initial_margin: Fixed,
    /// The equity below which a price move closes the account out, at marks now: the requirement at
    /// the market's bands, from `V81` the portfolio requirement while a grid applies, at the close-out
    /// level. A weekend gap's start closes out below what `Engine::weekend_requirements` gives instead.
    pub maintenance_margin: Fixed,
    /// The cash a withdrawal may take now (`Engine::withdrawable`).
    pub withdrawable: Fixed,
    /// The most leverage a position opened now can take or approach in each listed market but a binary strike or an option series, its margin
    /// bands charged as `initial_margin` charges them (`MarketSpec::max_leverage`).
    pub max_leverage: BTreeMap<MarketId, Fixed>,
}

impl Engine {
    /// (equity, margin requirement) in USD at current marks, optionally overriding one market's mark
    /// and FX index.
    pub fn equity_and_margin(
        &self,
        acct: &Account,
        mark_override: Option<(MarketId, Fixed, Option<Fixed>)>,
    ) -> (Fixed, Fixed) {
        self.equity_and_initial_margin(acct, TierMargin::NONE, mark_override)
    }

    /// The margin requirement of `acct` at current marks with each band charging the rate a tier's margin
    /// discount of `discount_bps` leaves it (`TierMargin`), as its initial requirement reads it, without any
    /// weekend margin or portfolio credit: `equity_and_margin` for an account whose tier takes none.
    pub fn margin_at_discount(&self, acct: &Account, discount_bps: i64) -> Fixed {
        let tier_margin = TierMargin { discount_bps, ..TierMargin::NONE };
        self.equity_and_initial_margin(acct, tier_margin, None).1
    }

    /// (equity, initial requirement) in USD at current marks, optionally overriding one market's mark
    /// and FX index: each margin band charges the rate `tier_margin`, the margin of the account's tier,
    /// sets (`Engine::tier_margin`). With none, the margin requirement.
    pub(crate) fn equity_and_initial_margin(
        &self,
        acct: &Account,
        tier_margin: TierMargin,
        mark_override: Option<(MarketId, Fixed, Option<Fixed>)>,
    ) -> (Fixed, Fixed) {
        self.equity_and_requirement_at(acct, tier_margin, |market_id, market, pos| match mark_override {
            Some((id, mid, fx)) if id == market_id => (mid, fx),
            _ => (market.mark.unwrap_or(pos.entry), market.fx_mark),
        })
    }

    /// (equity, margin requirement) in USD with each position valued at the price and FX index
    /// `price_of(market id, market, position)` gives: PnL converts rounded down and notional rounded
    /// up. From `V10` the requirement rounds up, from each position's notional to each band's charge.
    pub(crate) fn equity_and_margin_at(
        &self,
        acct: &Account,
        price_of: impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>),
    ) -> (Fixed, Fixed) {
        self.equity_and_requirement_at(acct, TierMargin::NONE, price_of)
    }

    /// `equity_and_margin_at` with each margin band charging the rate `tier_margin` sets.
    pub(crate) fn equity_and_requirement_at(
        &self,
        acct: &Account,
        tier_margin: TierMargin,
        price_of: impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>),
    ) -> (Fixed, Fixed) {
        let charge = self.charge_rounding();
        acct.positions
            .iter()
            .filter_map(|(market_id, pos)| self.markets.get(market_id).map(|market| (*market_id, pos, market)))
            .fold((acct.balance, Fixed::ZERO), |(equity, margin), (market_id, pos, market)| {
                let (price, fx) = price_of(market_id, market, pos);
                let usd = |amount, rounding| market.spec.quote_currency().to_usd(amount, fx, rounding);
                let notional = usd(pos.qty.abs().mul_rounded(price, charge), Rounding::Up);
                let pnl = usd(pos.unrealised(price, self.protocol_version), Rounding::Down);
                (
                    equity + pnl,
                    margin + market.spec.floored_margin_for(notional, market.spec.tier_margin_for(tier_margin), charge),
                )
            })
    }

    /// (equity, initial requirement) of `acct`, `account`'s, at marks now
    /// (`Engine::equity_and_initial_requirement_at`).
    pub(crate) fn equity_and_initial_margin_now(&self, account: AccountId, acct: &Account) -> (Fixed, Fixed) {
        self.equity_and_initial_requirement_at(acct, self.tier_margin(account), at_mark)
    }

    /// (equity, initial requirement) of `acct` with each position valued at the price and FX index
    /// `price_of` gives: each margin band charged as `tier_margin`, its tier's floor and discount, sets, and from `V60`
    /// each position in a market whose weekend margin applies now at least that too; from `V84`, while a
    /// grid applies, the portfolio requirement on those bands (`Basis::Initial`); from `V97` the premiums of
    /// its guaranteed stops added (`Engine::guaranteed_reserve`).
    pub(crate) fn equity_and_initial_requirement_at(
        &self,
        acct: &Account,
        tier_margin: TierMargin,
        price_of: impl Fn(MarketId, &MarketState, &Position) -> (Fixed, Option<Fixed>) + Copy,
    ) -> (Fixed, Fixed) {
        let reserve = self.guaranteed_reserve(acct);
        if let Some(grid) = self.initial_portfolio_rules() {
            let basis = Basis::Initial { tier_margin, weekend: true, shut_credited: false };
            let (equity, required) = self.equity_and_portfolio_requirement(acct, grid, basis, &[], price_of);
            return (equity, required + reserve);
        }
        let (equity, initial) = self.equity_and_requirement_at(acct, tier_margin, price_of);
        (equity, initial + self.weekend_margin_extra(acct, self.now, tier_margin, price_of) + reserve)
    }

    /// `account`'s initial and maintenance requirements, the cash it may withdraw, and the most
    /// leverage it opens at in each listed market but a binary strike or an option series, at marks now; `None` for an account never credited.
    pub fn margin_standing(&self, account: AccountId) -> Option<MarginStanding> {
        let acct = self.accounts.get(&account)?;
        let (_, initial_margin) = self.equity_and_initial_margin_now(account, acct);
        let (_, margin) = self.equity_and_closeout_requirement(acct);
        let maintenance_margin = match &self.params {
            Some(params) => margin.mul_bps_rounded(params.closeout_level_bps, self.charge_rounding()),
            None => margin,
        };
        let tier_margin = self.tier_margin(account);
        // A binary strike, like any market with a derived mark, takes no leverage.
        let max_leverage = self
            .markets
            .iter()
            .filter(|(_, market)| !market.spec.derived_mark())
            .map(|(id, market)| {
                let weekend =
                    if market.weekend_margin_applies(self.now) { market.spec.weekend_margin_bps() } else { 0 };
                let reach = self.knock_out_max_leverage(*id, market, tier_margin.floor_bps);
                (*id, reach.unwrap_or_else(|| market.spec.max_leverage(tier_margin.over(weekend))))
            })
            .collect();
        Some(MarginStanding {
            initial_margin,
            maintenance_margin,
            withdrawable: self.withdrawable(account),
            max_leverage,
        })
    }
}
