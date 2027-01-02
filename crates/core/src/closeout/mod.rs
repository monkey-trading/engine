//! Account close-out and negative balance protection.
//!
//! Margin is shared across an account's positions. When equity falls below the close-out level of
//! the margin requirement, positions that can trade right now are closed, step by step, until the
//! account is back above the level; positions in markets that cannot trade wait until they price
//! again. While the parameters name an offset grid (`V81`, the launch rule), each step closes the least
//! that restores the level, keeping each group together (`portfolio::closeout`). With no grid, and before
//! `V81`, each step closes the position with the lowest unrealised PnL in USD (`Engine::next_closeout`).
//! A loss beyond the account's balance is written off against the house once the account is flat.
//!
//! In protocol version `V107` and later, an account can also hold binary bets, and the bets pay the account's debt
//! before the house takes any loss. Once the account is flat and its balance is negative, a close-out sells its bets
//! back at their quotes before it writes anything off. A micro-step sells back one bet in each unit (`account`). A bet
//! past its cut-off, or with no quote, cannot be sold back. Nothing is written off while the account still holds a
//! bet. A bet past its cut-off therefore pays the debt from its settlement (`binary::settle`).
//!
//! A price update checks the accounts holding its market, one account's close-out a unit of a micro-step, and within
//! it one position or portfolio step a unit (`walk`, `account`). From `V6`, financing and parameter or
//! listing changes check accounts too, only a market inside its trading session can trade, and a
//! market that can trade counts at the index a close-out would fill it at. From `V12`, so does any
//! change to a market's index without a price update, before the next command acts. From `V81`, while
//! the parameters name an offset grid, the requirement is the portfolio requirement.
//!
//! Closing one leg of a hedge can leave an account below its close-out level. A price's check visits only the
//! holders of the price's market, so it may not find that account. In protocol version `V81` and later, while the
//! parameters set an offset grid, one more check therefore runs. Once a command's fills are done, every account that a
//! fill touched is checked, once each, in account order (`walk`). Fills made by a close-out are not counted.

mod account;
pub(crate) use account::{CloseOut, Context};
mod filled;
pub(crate) use filled::{Filled, FilledRoot, FilledRoots, FilledSet};
mod walk;
pub(crate) use walk::{CloseoutWalk, FilledCheck, Site};

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::Position;
use crate::binary::BetSale;
use crate::closeout_index::Valuation;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::fixed::Rounding;
use crate::machine::Progress;
use crate::machine::work::Task;
use crate::portfolio::CloseoutContext;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// The settlement of a flat account's debt under way: its bets sold back, one a unit, then what it still owes written
/// off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BadDebt {
    pub(crate) account: AccountId,
    /// The sale of its bets, once it is found to owe while it holds some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sale: Option<BetSale>,
}

impl BadDebt {
    /// The settlement of `account`'s debt, before anything is looked at.
    pub(crate) fn of(account: AccountId) -> Self {
        Self { account, sale: None }
    }
}

impl Engine {
    /// Whether `debt` is a settlement of `account`'s debt under way as a unit leaves it: `account`'s own, once it holds no
    /// position and its bets' sale has tried a listed binary market (the sale's first unit names the market it tried,
    /// which stays listed while the debt is settled), with no bet at or before that market that a sale back would take
    /// now. Every site that settles a debt a bet a unit holds its debt to this: a close-out's, a binary settlement's
    /// and, from `V117`, a multi-leg order's.
    ///
    /// No rule over the state tells a sale that began owing from one that never did: a sale's proceeds raise the balance
    /// it began below zero and the bets it sold leave the account, so an account that never owed reads as one part-way
    /// through an honest sale whose first bets paid what it owed.
    pub(crate) fn debt_under_way(&self, debt: &BadDebt, account: AccountId) -> bool {
        let Some(acct) = self.accounts.get(&account) else { return false };
        let binary = |market| self.markets.get(&market).is_some_and(|state| state.spec.binary.is_some());
        let Some(after) = debt.sale.and_then(|sale| sale.after).filter(|after| binary(*after)) else { return false };
        // Each market a sale has tried it sold back, unless a sale there would not go through.
        let tried = acct.binaries.range(..=after).all(|(market, _)| !self.sells_back(*market));
        debt.account == account && acct.positions.is_empty() && tried
    }

    /// Checks executable positions after a custody reversal, then settles a flat shortfall.
    pub(crate) fn close_out_after_balance_change(&mut self, account: AccountId, events: &mut Events) {
        if let Some(params) = &self.params {
            let context = Context::Price { level_bps: params.closeout_level_bps };
            self.run_task(Task::CloseOut(CloseOut::new(account, context)), events);
        } else {
            self.settle_bad_debt(account, events);
        }
    }

    /// Writes off a flat account's negative balance against the house, once it holds no bet, and from `V19` records the
    /// write-off in the account's emission period result, and from `V83` counts it towards the account's
    /// reversed deposits (`deposits::write_offs`).
    pub(crate) fn settle_bad_debt(&mut self, account: AccountId, events: &mut Events) {
        let Progress::Done(()) = self.settle_debt(&mut BadDebt::of(account), events, false) else {
            unreachable!("the live path sells every bet back in one call")
        };
    }

    /// `settle_bad_debt` for `debt`'s account, selling its bets back one a unit when `stepping`. From `V107` an
    /// account's bets pay its debt first: they are sold back at the quote, and any the quote cannot sell, past their
    /// cut-off, wait for their settlement, which pays the debt before anything else.
    pub(crate) fn settle_debt(&mut self, debt: &mut BadDebt, events: &mut Events, stepping: bool) -> Progress<()> {
        if debt.sale.is_none() {
            let Some(acct) = self.accounts.get(&debt.account) else { return Progress::Done(()) };
            if acct.positions.is_empty() && acct.balance.is_negative() && !acct.binaries.is_empty() {
                debt.sale = Some(BetSale::default());
            }
        }
        if let Some(sale) = &mut debt.sale
            && let Progress::More = self.sell_back_bets(debt.account, sale, events, stepping)
        {
            return Progress::More;
        }
        let account = debt.account;
        let Some(acct) = self.accounts.get(&account) else { return Progress::Done(()) };
        if acct.positions.is_empty() && acct.binaries.is_empty() && acct.balance.is_negative() {
            let amount = -acct.balance;
            self.accounts.get_mut(&account).expect("found above").balance = Fixed::ZERO;
            self.house_cash -= amount;
            self.record_period_result(account, Fixed::ZERO, amount);
            self.count_write_off(account, amount);
            events.push(Event::BadDebt { account, amount });
        }
        Progress::Done(())
    }

    /// Whether a close-out of `account` at `level_bps` would close anything now, under the rules in
    /// force: `next_closeout`, or from `V81`, while a grid applies, `next_portfolio_step`.
    #[cfg_attr(not(feature = "closeout-oracle"), allow(dead_code))]
    pub(crate) fn closes_out(&self, account: AccountId, level_bps: i64) -> bool {
        match self.portfolio_rules() {
            Some(_) => self.next_portfolio_step(account, CloseoutContext::Price { level_bps }).is_some(),
            None => self.next_closeout(account, level_bps).is_some(),
        }
    }

    /// The position to close next, with the account's equity and margin, or `None` when the
    /// account is at or above the close-out level or nothing it holds can trade now. Positions
    /// count at their last marks; from `V6`, one in a market that can trade counts at the index it
    /// would fill at, so the account is judged and ranked at the prices it is closed at. The rule
    /// before `V81`, and from it while no grid applies.
    pub(crate) fn next_closeout(
        &self,
        account: AccountId,
        level_bps: i64,
    ) -> Option<(MarketId, Position, Fixed, Fixed)> {
        let acct = self.accounts.get(&account)?;
        let at_index = self.protocol_version >= ProtocolVersion::V6;
        // The index each held market could fill at now, for those that can trade.
        let tradeable = || -> BTreeMap<MarketId, (Fixed, Option<Fixed>)> {
            acct.positions.keys().filter_map(|id| self.tradeable_index(*id).map(|index| (*id, index))).collect()
        };
        let (indexes, (equity, margin)) = if at_index {
            let indexes = tradeable();
            // The close-out index values accounts by the same `Valuation`, so the two cannot drift.
            let valued = self.equity_and_margin_at(acct, |market_id, market, pos| {
                Valuation::at(market, indexes.get(&market_id).copied()).price_for(pos)
            });
            (Some(indexes), valued)
        } else {
            (None, self.equity_and_margin(acct, None))
        };
        if margin.is_zero() || equity >= margin.mul_bps_rounded(level_bps, self.charge_rounding()) {
            return None;
        }
        let indexes = indexes.unwrap_or_else(tradeable);
        acct.positions
            .iter()
            .filter_map(|(market_id, pos)| {
                let (index, live_fx) = *indexes.get(market_id)?;
                let market = &self.markets[market_id];
                let (price, fx) = if at_index { (index, live_fx) } else { (market.mark?, market.fx_mark) };
                let pnl = market.spec.quote_currency().to_usd(
                    pos.unrealised(price, self.protocol_version),
                    fx,
                    Rounding::Down,
                );
                Some((pnl, *market_id, *pos))
            })
            .min_by_key(|(upnl, market_id, _)| (*upnl, *market_id))
            .map(|(_, market_id, pos)| (market_id, pos, equity, margin))
    }

    /// The index a fill in `market_id` would take now, with the FX index it would convert at, or
    /// `None` unless the market is open with a valid index and an FX price when it is quoted in
    /// another currency than USD. From `V6`, the market must also be inside its session now, as its
    /// open flag changes only when its session is refreshed, and a close-out can run before that.
    pub(crate) fn tradeable_index(&self, market_id: MarketId) -> Option<(Fixed, Option<Fixed>)> {
        let in_session =
            self.protocol_version < ProtocolVersion::V6 || self.markets[&market_id].spec.schedule().is_open(self.now);
        if !in_session {
            return None;
        }
        let mid = self.live_index(market_id)?.mid;
        Some((mid, self.live_fx(market_id).ok()?))
    }
}
