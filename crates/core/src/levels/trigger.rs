//! Firing levels: on each price in their market, and when an entry's fill attaches them.
//!
//! A price fires its market's levels in rounds (`LevelRound`): each round takes the accounts whose level the index
//! may reach, in account order, its candidates, and fires each whose closing price reaches its level at its turn. A
//! fill that moves the market's stress level starts the round again, as every closing price has moved. The live path
//! takes a round's candidates at once; a micro-step takes them one a unit, then fires them one a unit, so the round's
//! candidates are those the index gave at the round's start either way.

use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::execution::{Booking, PriceGuard};
use crate::guaranteed_stop::GuaranteedClose;
use crate::levels::{FillCause, LevelKind};
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, OrderId};

#[cfg(test)]
thread_local! {
    /// Test-only, per test thread: whether a price prices every level in its market, ignoring the
    /// level index, so a test can compare the index's fills with pricing them all.
    pub(super) static UNCACHED_LEVELS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A market's levels firing on a price, round by round.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LevelRound {
    pub(crate) market: MarketId,
    /// From `V97`, whether only the guaranteed stops fire.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) guaranteed_only: bool,
    /// The round under way, once the market's trails and stress are brought to the price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) round: Option<Round>,
}

/// One round: the index mid and stress level it began at, its candidates, and how far it has got.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Round {
    pub(crate) mid: Fixed,
    pub(crate) level: usize,
    pub(crate) candidates: Vec<AccountId>,
    /// Whether every candidate is taken.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) built: bool,
    /// The candidates fired or passed over.
    #[serde(default)]
    pub(crate) at: usize,
    /// Whether it waits for a candidate's level to fire.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) firing: bool,
}

/// One position's level firing: the account's whole position in the market closes on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LevelFire {
    pub(crate) account: AccountId,
    pub(crate) market: MarketId,
    /// The level a round found reached; `None` for one checked at the stress level the market's inputs set now,
    /// as after an entry's fill attached it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<LevelKind>,
    /// Once its close is booking: what it fires at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) firing: Option<Firing>,
}

/// A level's close under way: the level, the price it fires at, its order id and a guaranteed stop's close.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Firing {
    pub(crate) kind: LevelKind,
    pub(crate) price: Fixed,
    pub(crate) order_id: OrderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) close: Option<GuaranteedClose>,
}

impl LevelRound {
    /// `market`'s levels firing on its price, or with `guaranteed_only` only its guaranteed stops.
    pub(crate) fn task(market: MarketId, guaranteed_only: bool) -> Task {
        Task::LevelRound(LevelRound { market, guaranteed_only, round: None })
    }
}

impl LevelFire {
    /// The check of `account`'s levels in `market` after an entry's fill attached them, or at its turn in a
    /// reopening (`Engine::check_attached_levels`).
    pub(crate) fn attached(account: AccountId, market: MarketId) -> Task {
        Task::LevelFire(LevelFire { account, market, kind: None, firing: None })
    }
}

impl Engine {
    /// From `V79`, fires each level in `market` the closing price of its position reaches at the live
    /// index, in account order. The market's stress level is first brought to its inputs, as before a
    /// fill, so each level fires on the price its fill pays; a fill that moves the stress level starts
    /// the round again from the first account, as every closing price has moved. Nothing fires while the
    /// market cannot trade.
    #[cfg(test)]
    pub(crate) fn trigger_levels(&mut self, market: MarketId, events: &mut Events) {
        self.run_task(LevelRound::task(market, false), events);
    }

    /// One step of a market's level rounds: the trails and stress brought to the price first; then each round's
    /// candidates taken, all at once in the live path and one a unit in a micro-step; then each candidate fired or
    /// passed over, one a unit, a fill that moves the stress level starting the round again. Nothing fires before
    /// `V79` or while the market cannot trade; from `V97` with `guaranteed_only` only the guaranteed stops fire, as
    /// a price fires them before its resting orders fill, so units such an order buys at a gap price never inherit a
    /// guarantee the price had already reached.
    pub(crate) fn step_level_round(
        &mut self,
        task: &mut LevelRound,
        outcome: Option<Outcome>,
        events: &mut Events,
        stepping: bool,
    ) -> Step {
        let market = task.market;
        let Some(round) = task.round.as_mut() else {
            if self.protocol_version < ProtocolVersion::V79 || self.trigger_mid(market).is_none() {
                return Step::Return(Outcome::Done);
            }
            self.ensure_level_index();
            self.sync_market_trails(market);
            self.observe_trails(market);
            if !self.holds_levels(market) {
                return Step::Return(Outcome::Done);
            }
            let nav = self.house_nav();
            self.refresh_stress(market, nav, events);
            return self.begin_round(task, stepping);
        };
        if round.firing {
            round.firing = false;
            outcome.expect("a level's firing hands back");
            let nav = self.house_nav();
            self.refresh_stress(market, nav, events);
            if self.markets[&market].stress.level != round.level {
                return self.begin_round(task, stepping);
            }
            round.at += 1;
            return Step::Yield;
        }
        if !round.built {
            self.ensure_level_index();
            let next = self
                .level_candidates(market, round.mid)
                .into_iter()
                .find(|account| round.candidates.last().is_none_or(|last| account > last));
            match next {
                Some(account) => {
                    // The candidate's account is read for its level: the unit's proof shows it holds one there.
                    let held = self.accounts.get(&account).is_some_and(|acct| acct.levels.contains_key(&market));
                    assert!(held, "the level index holds only positions with levels");
                    round.candidates.push(account);
                    return Step::Yield;
                }
                None => round.built = true,
            }
        }
        let Some(account) = round.candidates.get(round.at).copied() else { return Step::Return(Outcome::Done) };
        let Some(kind) = self.reached_level(account, market) else {
            round.at += 1;
            return Step::Yield;
        };
        let guaranteed = self.accounts[&account].levels[&market].guaranteed;
        if task.guaranteed_only && !(guaranteed && kind == LevelKind::StopLoss) {
            round.at += 1;
            return Step::Yield;
        }
        round.firing = true;
        Step::Call(Task::LevelFire(LevelFire { account, market, kind: Some(kind), firing: None }))
    }

    /// Begins a round of `task`'s market: brings the level index to the state now and takes the index mid, the
    /// stress level and, in the live path, every candidate; none while the market cannot trade.
    fn begin_round(&mut self, task: &mut LevelRound, stepping: bool) -> Step {
        let market = task.market;
        self.sync_levels();
        self.sync_market_levels(market);
        let Some(mid) = self.trigger_mid(market) else { return Step::Return(Outcome::Done) };
        let level = self.markets[&market].stress.level;
        let candidates = if stepping { Vec::new() } else { self.level_candidates(market, mid) };
        #[cfg(feature = "closeout-oracle")]
        {
            let full = self.level_candidates(market, mid);
            self.oracle_level_round(market, mid, &full);
        }
        task.round = Some(Round { mid, level, candidates, built: !stepping, at: 0, firing: false });
        Step::Yield
    }

    /// From `V112`, brings `market`'s trails and stress level to the live index, as on any price, before a reopening
    /// counts the levels it reaches (`reached_levels`): the index mid, or `None` while the market cannot trade or no
    /// account holds levels in it.
    pub(crate) fn begin_reached_levels(&mut self, market: MarketId, events: &mut Events) -> Option<Fixed> {
        let mid = self.trigger_mid(market)?;
        self.ensure_level_index();
        self.sync_market_trails(market);
        self.observe_trails(market);
        if !self.holds_levels(market) {
            return None;
        }
        let nav = self.house_nav();
        self.refresh_stress(market, nav, events);
        self.sync_levels();
        self.sync_market_levels(market);
        Some(mid)
    }

    /// The levels in `market` the closing price of their position reaches at index mid `mid`, in account order, each
    /// with its place in sequence order (`PositionLevels::sequence`, 0 for levels set before it), for a reopening to
    /// fire among its reduce-only orders.
    pub(crate) fn reached_levels(&mut self, market: MarketId, mid: Fixed) -> Vec<(OrderId, AccountId)> {
        self.ensure_level_index();
        let candidates = self.level_candidates(market, mid).into_iter();
        let reached = candidates.filter(|account| self.reached_level(*account, market).is_some());
        reached.map(|account| (self.accounts[&account].levels[&market].sequence.unwrap_or(0), account)).collect()
    }

    /// `reached_levels` one candidate at a time: the first account after `after` whose level index mid `mid` may
    /// reach, with its place in sequence order when its closing price reaches it.
    pub(crate) fn next_reached_level(
        &mut self,
        market: MarketId,
        mid: Fixed,
        after: Option<AccountId>,
    ) -> Option<(AccountId, Option<OrderId>)> {
        self.ensure_level_index();
        let account =
            self.level_candidates(market, mid).into_iter().find(|account| after.is_none_or(|a| *account > a))?;
        let reached = self.reached_level(account, market).is_some();
        Some((account, reached.then(|| self.accounts[&account].levels[&market].sequence.unwrap_or(0))))
    }

    /// One step of a level's firing: the close of `account`'s whole position in `market` on its level priced and
    /// booked, a stop loss at the closing price that reached it, a take profit at its level or better, and from
    /// `V97` a guaranteed stop at its level whatever the closing price, its premium taken once it has; then, once
    /// booked, its event, premium and fill. The fill removes both levels. A close the price refuses leaves the level
    /// for the next price. A level checked after an entry's fill fires only if its closing price reaches it now.
    pub(crate) fn step_level_fire(
        &mut self,
        task: &mut LevelFire,
        outcome: Option<Outcome>,
        events: &mut Events,
    ) -> Step {
        let (account, market) = (task.account, task.market);
        if let Some(Firing { kind, price, order_id, close }) = task.firing.take() {
            let fill = outcome.expect("a level's booking hands back its fill").booked();
            events.push(Event::PositionLevelTriggered { account, market, level: kind, price, order_id });
            if let Some(close) = close {
                self.charge_guaranteed_stop(account, market, order_id, close, events);
            }
            self.after_fill(fill, FillCause::Level(kind), events);
            return Step::Return(Outcome::Done);
        }
        let kind = match task.kind {
            Some(kind) => kind,
            None => {
                if self.trigger_mid(market).is_none() {
                    return Step::Return(Outcome::Done);
                }
                let nav = self.house_nav();
                self.refresh_stress(market, nav, events);
                let Some(kind) = self.reached_level(account, market) else { return Step::Return(Outcome::Done) };
                kind
            }
        };
        let pos = self.accounts[&account].positions[&market];
        let levels = self.accounts[&account].levels[&market];
        let price = self.level_price(market, &levels, kind).expect("a reached level is set");
        let order_id = self.alloc_order_id();
        let mut exec = Self::closing_exec(account, market, pos, order_id);
        if kind == LevelKind::TakeProfit {
            exec.guard = PriceGuard::Limit(price);
        }
        // From `V97` a guaranteed stop fills at its level, whatever the closing price, and its premium is
        // taken once it has.
        let guaranteed = kind == LevelKind::StopLoss && levels.guaranteed;
        let close = guaranteed
            .then(|| self.guaranteed_close(account, market, price).expect("a reached level has a closing price"));
        if close.is_some() {
            exec.guard = PriceGuard::Guaranteed(price);
        }
        // The close prices as it reached the level: nothing has moved since, and a pure close within
        // its ceiling always prices; a refusal leaves the level for the next price.
        match self.price_checked(&exec, events, |_, _, _| Ok(())) {
            Ok(priced) => {
                task.firing = Some(Firing { kind, price, order_id, close });
                Step::Call(Task::Book(Booking::new(exec, priced)))
            }
            Err(_) => Step::Return(Outcome::Done),
        }
    }

    /// Whether any account holds levels in `market`.
    fn holds_levels(&self, market: MarketId) -> bool {
        #[cfg(test)]
        if UNCACHED_LEVELS.get() {
            return !self.uncached_holders(market).is_empty();
        }
        self.require_decided(market);
        let index = &self.hot_indexes.as_ref().expect("built above").levels;
        // The test reads the account of the market's first holder, so a micro-step's witness, which names every
        // account a step reads, names one (`witness`).
        let first = index.markets.get(&market).and_then(|levels| levels.keys.keys().next());
        first.is_some_and(|account| self.accounts.contains_key(account))
    }

    /// Test-only: the accounts holding levels in `market`, in account order, read from every account
    /// rather than the index.
    #[cfg(test)]
    fn uncached_holders(&self, market: MarketId) -> Vec<AccountId> {
        let holds = |(_, acct): &(&AccountId, &crate::account::Account)| acct.levels.contains_key(&market);
        self.accounts.iter().filter(holds).map(|(account, _)| *account).collect()
    }

    /// The accounts whose level in `market` index mid `mid` may reach, in account order: every holder in
    /// a test's uncached run, which checks the index against pricing them all.
    fn level_candidates(&self, market: MarketId, mid: Fixed) -> Vec<AccountId> {
        #[cfg(test)]
        if UNCACHED_LEVELS.get() {
            return self.uncached_holders(market);
        }
        self.require_decided(market);
        let index = &self.hot_indexes.as_ref().expect("built above").levels;
        let mut accounts = index.markets.get(&market).map(|levels| levels.reached(mid)).unwrap_or_default();
        if self.protocol_version >= ProtocolVersion::V96 {
            accounts.extend(index.trails.reached(market, mid));
            accounts.sort_unstable();
            accounts.dedup();
        }
        accounts
    }
}

#[cfg(test)]
mod decided_tests;
