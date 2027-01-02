//! The premium of a guaranteed stop and what it holds back from free margin.

use std::collections::BTreeMap;

use crate::Fixed;
use crate::account::Account;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::types::{AccountId, MarketId};

impl Engine {
    /// The premium, in USD rounded up, of a guaranteed stop at `level` on `qty` units of `market`: the
    /// stop's rate (the spec's, or the one it was set at) on the position's notional at the level, converted at the market's FX mark. Zero in a
    /// market that names no guaranteed-stop spec.
    /// `rate_tenth_bps` is the rate the stop was set at, where it names one in place of the spec's.
    pub(crate) fn guaranteed_premium(
        &self,
        market: MarketId,
        qty: Fixed,
        level: Fixed,
        rate_tenth_bps: Option<i64>,
    ) -> Fixed {
        let state = &self.markets[&market];
        let Some(spec) = state.spec.guaranteed_stop() else { return Fixed::ZERO };
        let notional = state.usd_at_mark(qty.abs().mul_rounded(level, Rounding::Up), Rounding::Up);
        notional.mul_tenth_bps_rounded(rate_tenth_bps.unwrap_or(spec.premium_tenth_bps), Rounding::Up)
    }

    /// The premium each of `acct`'s guaranteed stops would charge now on its position, by market, in USD.
    pub fn guaranteed_premiums(&self, acct: &Account) -> BTreeMap<MarketId, Fixed> {
        acct.levels
            .iter()
            .filter(|(_, levels)| levels.guaranteed)
            .filter_map(|(market, levels)| {
                let pos = acct.positions.get(market)?;
                Some((*market, self.guaranteed_premium(*market, pos.qty, levels.stop_loss?, levels.premium_tenth_bps)))
            })
            .collect()
    }

    /// What `acct`'s guaranteed stops hold back from its free margin: the premium each would charge on its
    /// position as it stands, in USD. It joins the initial requirement (`Engine::equity_and_initial_requirement_at`),
    /// not the close-out level.
    pub(crate) fn guaranteed_reserve(&self, acct: &Account) -> Fixed {
        let premiums = self.guaranteed_premiums(acct).values().fold(Fixed::ZERO, |total, premium| total + *premium);
        premiums + self.knock_out_margin(acct)
    }

    /// `account`'s guaranteed stop in `market`'s contribution to the market's guaranteed notional: its
    /// position's units times its level, in the quote currency, zero without a guaranteed stop.
    pub(crate) fn guaranteed_contribution(&self, account: AccountId, market: MarketId) -> Fixed {
        let Some(acct) = self.accounts.get(&account) else { return Fixed::ZERO };
        match (acct.levels.get(&market), acct.positions.get(&market)) {
            (Some(levels), Some(pos)) if levels.guaranteed => {
                levels.stop_loss.map_or(Fixed::ZERO, |level| pos.qty.abs().mul_rounded(level, Rounding::Up))
            }
            _ => Fixed::ZERO,
        }
    }
}
