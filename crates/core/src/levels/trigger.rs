//! Firing levels: on each price in their market, and when an entry's fill attaches them.

use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::execution::PriceGuard;
use crate::levels::{FillCause, LevelKind};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, OrderId};

#[cfg(test)]
thread_local! {
    /// Test-only, per test thread: whether a price prices every level in its market, ignoring the
    /// level index, so a test can compare the index's fills with pricing them all.
    pub(super) static UNCACHED_LEVELS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Engine {
    /// From `V79`, fires each level in `market` the closing price of its position reaches at the live
    /// index, in account order. The market's stress level is first brought to its inputs, as before a
    /// fill, so each level fires on the price its fill pays; a fill that moves the stress level starts
    /// the round again from the first account, as every closing price has moved. Nothing fires while the
    /// market cannot trade.
    pub(crate) fn trigger_levels(&mut self, market: MarketId, events: &mut Events) {
        self.trigger_levels_of(market, false, events);
    }

    /// `trigger_levels`, or from `V97` with `guaranteed_only` only the guaranteed stops: a price fires them
    /// before its resting orders fill, so units such an order buys at a gap price never inherit a guarantee
    /// the price had already reached.
    pub(crate) fn trigger_levels_of(&mut self, market: MarketId, guaranteed_only: bool, events: &mut Events) {
        if self.protocol_version < ProtocolVersion::V79 || self.trigger_mid(market).is_none() {
            return;
        }
        self.ensure_hot_indexes();
        self.sync_market_trails(market);
        self.observe_trails(market);
        if !self.holds_levels(market) {
            return;
        }
        let nav = self.house_nav();
        self.refresh_stress(market, nav, events);
        'round: loop {
            self.sync_levels();
            self.sync_market_levels(market);
            let Some(mid) = self.trigger_mid(market) else { return };
            let level = self.markets[&market].stress.level;
            for account in self.level_candidates(market, mid) {
                let Some(kind) = self.reached_level(account, market) else { continue };
                let guaranteed = self.accounts[&account].levels[&market].guaranteed;
                if guaranteed_only && !(guaranteed && kind == LevelKind::StopLoss) {
                    continue;
                }
                self.fire_level(account, market, kind, events);
                let nav = self.house_nav();
                self.refresh_stress(market, nav, events);
                if self.markets[&market].stress.level != level {
                    continue 'round;
                }
            }
            return;
        }
    }

    /// From `V112`, the levels in `market` the closing price of their position reaches at the live index, each with
    /// its place in sequence order (`PositionLevels::sequence`, 0 for levels set before it), for a reopening to fire
    /// among its reduce-only orders (`Engine::reopen`). The market's trails follow the index first, as on any price.
    pub(crate) fn reached_levels(&mut self, market: MarketId, events: &mut Events) -> Vec<(OrderId, AccountId)> {
        let Some(mid) = self.trigger_mid(market) else { return Vec::new() };
        self.ensure_hot_indexes();
        self.sync_market_trails(market);
        self.observe_trails(market);
        if !self.holds_levels(market) {
            return Vec::new();
        }
        let nav = self.house_nav();
        self.refresh_stress(market, nav, events);
        self.sync_levels();
        self.sync_market_levels(market);
        let reached = self
            .level_candidates(market, mid)
            .into_iter()
            .filter(|account| self.reached_level(*account, market).is_some());
        reached.map(|account| (self.accounts[&account].levels[&market].sequence.unwrap_or(0), account)).collect()
    }

    /// From `V79`, fires a level of `account`'s position in `market` its closing price reaches now, after
    /// an entry's fill attached them or at its turn in a reopening, at the stress level the market's inputs set now.
    pub(crate) fn check_attached_levels(&mut self, account: AccountId, market: MarketId, events: &mut Events) {
        if self.trigger_mid(market).is_none() {
            return;
        }
        let nav = self.house_nav();
        self.refresh_stress(market, nav, events);
        if let Some(kind) = self.reached_level(account, market) {
            self.fire_level(account, market, kind, events);
        }
    }

    /// Closes `account`'s whole position in `market` on its `kind` level: a stop loss at the closing price
    /// that reached it, a take profit at its level or better. The fill removes both levels.
    fn fire_level(&mut self, account: AccountId, market: MarketId, kind: LevelKind, events: &mut Events) {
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
        let guaranteed = kind == LevelKind::StopLoss && self.accounts[&account].levels[&market].guaranteed;
        let close = guaranteed
            .then(|| self.guaranteed_close(account, market, price).expect("a reached level has a closing price"));
        if close.is_some() {
            exec.guard = PriceGuard::Guaranteed(price);
        }
        // The close prices as it reached the level: nothing has moved since, and a pure close within
        // its ceiling always prices; a refusal leaves the level for the next price.
        if let Ok(fill) = self.execute(exec, events) {
            events.push(Event::PositionLevelTriggered { account, market, level: kind, price, order_id });
            if let Some(close) = close {
                self.charge_guaranteed_stop(account, market, order_id, close, events);
            }
            self.after_fill(fill, FillCause::Level(kind), events);
        }
    }

    /// Whether any account holds levels in `market`.
    fn holds_levels(&self, market: MarketId) -> bool {
        #[cfg(test)]
        if UNCACHED_LEVELS.get() {
            return !self.uncached_holders(market).is_empty();
        }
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
    fn level_candidates(&self, market: MarketId, mid: crate::Fixed) -> Vec<AccountId> {
        #[cfg(test)]
        if UNCACHED_LEVELS.get() {
            return self.uncached_holders(market);
        }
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
