//! Settling binaries: counting the index through each settlement window, and at expiry paying or voiding every
//! strike of the expiry and taking its markets out of the state.
//!
//! The bet settles at the time-weighted mean of the underlying's index mid over its window, each interval between
//! two commands weighted by the index the underlying held through it. A strike pays its yes side when the mean is at
//! or above it and its no side otherwise. A window in which the index was missing for more than a sixth of its length
//! (5 of 30 minutes), or for all of it, voids every strike of the expiry: each holder is refunded what it paid.
//! Each strike logs one `BinarySettled` with its holders' count, what they were paid and the root over their
//! payouts (`payouts`); each holder's payout is a row of the command's derived output (`Engine::take_derived`).

use std::collections::{BTreeMap, BTreeSet};

use super::ExpiryKind;
use super::order::collateral;
use super::payouts::root_of;
use super::{BinaryPayoutRow, BinarySettled, BinaryUnderlying};
use crate::Fixed;
use crate::engine::Engine;
use crate::event::Event;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Millis};

/// An underlying's expiry of one kind: what settles together.
type Due = (MarketId, Millis, ExpiryKind);

impl Engine {
    /// The index mid `underlying` held when the last command left it and the time its quotes stop pricing it: when
    /// fewer than `min_sources` of them are still fresh. `None` while it has no index.
    fn binary_index(&self, underlying: MarketId) -> Option<(Fixed, Millis)> {
        let market = self.markets.get(&underlying)?;
        let mid = market.processed_index?.mid;
        let rules = &market.spec.price_rules;
        let mut expiries: Vec<Millis> = market.quotes.values().map(|quote| quote.ts + rules.max_age_ms).collect();
        expiries.sort_unstable_by(|a, b| b.cmp(a));
        let valid_until = expiries.get(rules.min_sources.saturating_sub(1)).copied().unwrap_or(self.now);
        Some((mid, valid_until))
    }

    /// From `V107`, counts each settlement window forward to the sequenced time, or to its expiry, with the index its
    /// underlying held through the interval, which is the state the last command left: nothing changes between two
    /// commands, but its quotes age, and the interval after they stop pricing it counts as missing. Called before the
    /// command acts.
    pub(crate) fn count_binary_windows(&mut self) {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return;
        }
        let now = self.now;
        let indices: BTreeMap<MarketId, Option<(Fixed, Millis)>> =
            self.binaries.windows.keys().map(|underlying| (*underlying, self.binary_index(*underlying))).collect();
        for (underlying, windows) in &mut self.binaries.windows {
            for (expiry, kinds) in windows.iter_mut() {
                for window in kinds.values_mut() {
                    window.count(now.min(*expiry), indices[underlying]);
                }
            }
        }
    }

    /// The expiries at or before the sequenced time that still hold markets, by underlying, time and kind, with their markets.
    fn due_binaries(&self) -> BTreeMap<Due, Vec<MarketId>> {
        let mut due: BTreeMap<Due, Vec<MarketId>> = BTreeMap::new();
        for market in self.markets.values() {
            if let Some(binary) = market.spec.binary.as_ref().filter(|binary| binary.expiry_ms <= self.now) {
                due.entry((binary.underlying, binary.expiry_ms, binary.kind)).or_default().push(market.spec.id);
            }
        }
        due
    }

    /// From `V107`, settles every expiry that has passed: pays or voids each of its strikes, emits each strike's
    /// outcome over its holders' payouts, derives each payout's row, and removes the markets and the window.
    pub(crate) fn settle_binaries(&mut self, events: &mut Vec<Event>) {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return;
        }
        let due = self.due_binaries();
        let expired: Vec<Due> = self
            .binaries
            .windows
            .iter()
            .flat_map(|(u, windows)| {
                windows
                    .iter()
                    .filter(|(e, _)| **e <= self.now)
                    .flat_map(|(e, kinds)| kinds.keys().map(|k| (*u, *e, *k)))
            })
            .collect();
        if expired.is_empty() {
            return;
        }
        // The holders of the due markets, from each market's own index.
        let ids: BTreeSet<MarketId> = due.values().flatten().copied().collect();
        let mut held: BTreeMap<(MarketId, AccountId), crate::account::Position> = BTreeMap::new();
        for market in &ids {
            for account in &self.markets[market].binary_holders {
                if let Some(holding) = self.accounts.get(account).and_then(|acct| acct.binaries.get(market)) {
                    held.insert((*market, *account), *holding);
                }
            }
        }
        self.derived.binary_payouts.reserve(held.len());
        for (underlying, expiry, kind) in expired {
            let window = self.binaries.windows.get_mut(&underlying).and_then(|windows| {
                let kinds = windows.get_mut(&expiry)?;
                let window = kinds.remove(&kind);
                if kinds.is_empty() {
                    windows.remove(&expiry);
                }
                window
            });
            if self.binaries.windows.get(&underlying).is_some_and(BTreeMap::is_empty) {
                self.binaries.windows.remove(&underlying);
            }
            let (Some(window), Some(markets)) = (window, due.get(&(underlying, expiry, kind))) else { continue };
            let void = window.void(window.window_ms);
            let average = window.average();
            for market in markets {
                self.settle_market(*market, void, average, &held, events);
            }
        }
        self.prune_binary_models();
    }

    /// Drops the frozen models no listed series names and the parameters do not hold.
    fn prune_binary_models(&mut self) {
        let named: BTreeSet<u32> =
            self.markets.values().filter_map(|m| m.spec.binary.as_ref().map(|b| b.model)).collect();
        let held: Vec<u32> = self
            .binaries
            .models
            .iter()
            .filter(|(id, model)| {
                !named.contains(id)
                    && self.binary_params().is_none_or(|params| {
                        params.underlying(model.underlying.market).is_none_or(|terms| {
                            BinaryUnderlying { expiries: Vec::new(), ..terms.clone() } != model.underlying
                                || params.price_tick_bps != model.price_tick_bps
                        })
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in held {
            self.binaries.models.remove(&id);
        }
    }

    /// Settles one strike at `average`, or refunds it when `void`, and removes its market: each holder's payout is
    /// a derived row, in account order, under the strike's `BinarySettled` and the root over the rows.
    fn settle_market(
        &mut self,
        market: MarketId,
        void: bool,
        average: Option<Fixed>,
        held: &BTreeMap<(MarketId, AccountId), crate::account::Position>,
        events: &mut Vec<Event>,
    ) {
        let spec = self.markets[&market].spec.binary.clone().expect("a due market is a binary");
        let yes = !void && average.is_some_and(|average| average >= spec.strike);
        let first = self.derived.binary_payouts.len();
        let mut paid = Fixed::ZERO;
        for ((_, account), holding) in held.range((market, AccountId([0; 20]))..).take_while(|((m, _), _)| *m == market)
        {
            let payout = match (void, holding.qty.is_positive(), yes) {
                (true, _, _) => collateral(holding),
                (false, true, true) | (false, false, false) => holding.qty.abs(),
                _ => Fixed::ZERO,
            };
            let acct = self.accounts.get_mut(account).expect("a holder is an account");
            acct.balance += payout;
            acct.binaries.remove(&market);
            self.house_cash -= payout;
            paid += payout;
            self.record_binary(*account, market);
            self.markets.get_mut(&market).expect("a due market is listed").binary_holders.remove(account);
            self.derived.binary_payouts.push(BinaryPayoutRow { account: *account, market, qty: holding.qty, payout });
        }
        self.markets.remove(&market);
        let rows = &self.derived.binary_payouts[first..];
        let holders = rows.len();
        events.push(Event::BinarySettled(BinarySettled {
            market,
            strike: spec.strike,
            expiry_ms: spec.expiry_ms,
            average,
            yes,
            void,
            holders: holders as u64,
            paid,
            payouts_root: root_of(rows.iter().map(BinaryPayoutRow::leaf).collect()),
        }));
        // A payout pays an account's debt first, and what is left once it holds no bet is written off.
        for index in first..first + holders {
            let account = self.derived.binary_payouts[index].account;
            self.settle_bad_debt(account, events);
        }
    }
}
