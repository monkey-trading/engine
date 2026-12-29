//! The rollover's financing charge from `V18`: each market's terms read at the rollover, each position charged
//! at them, and each account's balance written once. From `V80` the rollover logs one
//! `Event::FinancingApplied` in place of an `Event::Financing` per position, with the root over each
//! account's charges (`commitment`); the per-position rows are the command's derived output
//! (`Engine::take_derived`, `DerivedOutput::financing`), at the same amounts, in the same order. The rollover runs
//! as a walk, one account a unit, the tree's root built from its frontier (`walk`).

use std::collections::BTreeMap;

mod commitment;
mod walk;
pub use commitment::{
    Charge, ChargesTree, FinancingProof, FinancingRow, charges_of, leaf_hash, node_hash, proof, root_of,
};
pub(crate) use commitment::{frontier_root, push_leaf};
pub(crate) use walk::{RolloverStage, RolloverWalk};

use chrono::NaiveDate;

use crate::Fixed;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::operator_bounds::rollover::financing_over;
use crate::params::MAX_RATE_BPS;
use crate::types::{AccountId, MarketId, Millis};

/// What a market charges a day at the rollover: its mark and its benchmark's annual rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Terms {
    mark: Fixed,
    rate: Fixed,
}

impl Engine {
    /// One account's financing at the rollover at `at`, over `span` of a day, from `V18`: on each open position, in
    /// market order, longs pay benchmark + markup, shorts receive benchmark - markup, the markup less the account's
    /// tier's discount from `V68`, at the rate dated for the rollover, each at the terms `terms_of` gives its market.
    /// A market with no terms charges nothing, and a zero charge is not recorded.
    pub(crate) fn account_charges(
        &self,
        account: AccountId,
        at: Millis,
        span: Millis,
        terms_of: impl Fn(MarketId) -> Option<Terms>,
    ) -> Vec<Charge> {
        let Some(acct) = self.accounts.get(&account) else { return Vec::new() };
        let discount_bps = self.financing_discount_bps(account, at);
        acct.positions
            .iter()
            .filter_map(|(market_id, pos)| {
                let terms = terms_of(*market_id)?;
                let market = self.markets.get(market_id)?;
                let financing = market.spec.financing();
                let markup = discounted_markup(Fixed::from_bps(financing.markup_bps), discount_bps);
                let annual_rate = if pos.qty.is_positive() { terms.rate + markup } else { markup - terms.rate };
                let rounding = if annual_rate >= Fixed::ZERO { Rounding::Up } else { Rounding::Down };
                let notional = pos.qty.abs().mul_rounded(terms.mark, rounding);
                let amount =
                    notional.mul_rounded(annual_rate, Rounding::Up).div_int_rounded(financing.day_basis, Rounding::Up);
                let amount = financing_over(market.usd_at_mark(amount, Rounding::Up), span);
                (!amount.is_zero()).then_some(Charge { market: *market_id, amount })
            })
            .collect()
    }

    /// Each market's terms at the rollover dated `date` (`market_terms`).
    pub(crate) fn financing_terms(&self, date: NaiveDate) -> BTreeMap<MarketId, Terms> {
        self.markets.keys().filter_map(|id| Some((*id, self.market_terms(*id, date)?))).collect()
    }

    /// `market`'s terms at the rollover dated `date`: its mark and the rate dated for that day, or the benchmark's
    /// undated rate; none for a market a failed split blocks, or with no mark or rate.
    pub(crate) fn market_terms(&self, market: MarketId, date: NaiveDate) -> Option<Terms> {
        let market = self.markets.get(&market).filter(|market| !market.corporate_action_blocked)?;
        let mark = market.mark?;
        let benchmark = &market.spec.financing().benchmark;
        let rate = self
            .dated_benchmark(benchmark, date)
            .map(|(_, rate)| rate)
            .or_else(|| self.benchmarks.get(benchmark).map(|bps| Fixed::from_bps(*bps)))?;
        Some(Terms { mark, rate })
    }
}

/// `markup` less `discount_bps` of it, rounded up in the house's favour. A negative markup is left as
/// listed, so a discount never makes an account pay more.
pub(crate) fn discounted_markup(markup: Fixed, discount_bps: i64) -> Fixed {
    markup.min(markup.mul_bps_rounded(MAX_RATE_BPS - discount_bps, Rounding::Up))
}

#[cfg(test)]
mod tests;
