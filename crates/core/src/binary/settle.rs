//! Settling binaries: counting the index through each settlement window, and at expiry paying or voiding every
//! strike of the expiry and taking its markets out of the state.
//!
//! The bet settles at the time-weighted mean of the underlying's index mid over its window, each interval between
//! two commands weighted by the index the underlying held through it. A strike pays its yes side when the mean is at
//! or above it and its no side otherwise. A window in which the index was missing for more than a sixth of its length
//! (5 of 30 minutes), or for all of it, voids every strike of the expiry: each holder is refunded what it paid.
//! Each strike logs one `BinarySettled` with its holders' count, what they were paid and the root over their
//! payouts (`payouts`); each holder's payout is a row of the command's derived output (`Engine::take_derived`).
//!
//! Before `V109` the first command at or after an expiry settles it whole. From `V109` only a `Tick` settles, and it
//! pays at most `MAX_BINARY_PAYOUTS_PER_COMMAND` holders: the expiries due by underlying, time and kind, a daily before
//! a weekly, each one's strikes by market id and each strike's holders by account, the next `Tick` going on from the
//! first holder left unpaid, so the prices and requests sequenced between two `Tick`s wait behind one bound's payouts
//! at most. Each command that settles a strike or pays some of its holders logs a `BinarySettled` for them, `holders`
//! 0 for a strike nobody held, which names how many it leaves; the strike stays listed until its last holder is paid, its market's book counting only the holders left,
//! and the expiry's window stays until its last strike leaves. Each `Tick` first marks every strike due that is not
//! void at what a yes contract pays, 1 or 0, so the house's NAV and the vault's exit value a holding at its payout
//! whichever command pays it; a void strike keeps its mark, as its refunds differ by holder.

use std::collections::{BTreeMap, BTreeSet};

use super::ExpiryKind;
use super::order::collateral;
use super::payouts::root_of;
use super::{BinaryPayoutRow, BinarySettled, BinaryUnderlying};
use crate::Fixed;
use crate::command::Command;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Millis};

/// From `V109`, the most holders one command pays at the settlement of binaries.
pub const MAX_BINARY_PAYOUTS_PER_COMMAND: usize = 50_000;

/// An underlying's expiry of one kind: what settles together.
type Due = (MarketId, Millis, ExpiryKind);

impl Engine {
    /// The index mid `underlying` held when the last command, at `last_now`, left it and the time its quotes stop
    /// pricing it: when fewer than `min_sources` of them are still fresh. `None` while it has no index. From `V112` an
    /// underlying in a pre-open window, processed at no index while it cannot trade, holds the index its quotes gave
    /// then: the window holds trading, not the index a settlement averages.
    fn binary_index(&self, underlying: MarketId, last_now: Millis) -> Option<(Fixed, Millis)> {
        let market = self.markets.get(&underlying)?;
        let mid = match market.processed_index {
            Some(index) => index.mid,
            None if self.protocol_version >= ProtocolVersion::V112 && market.pre_open.is_some() => {
                market.index(last_now).ok()?.mid
            }
            None => return None,
        };
        let rules = &market.spec.price_rules;
        let mut expiries: Vec<Millis> = market.quotes.values().map(|quote| quote.ts + rules.max_age_ms).collect();
        expiries.sort_unstable_by(|a, b| b.cmp(a));
        let valid_until = expiries.get(rules.min_sources.saturating_sub(1)).copied().unwrap_or(self.now);
        Some((mid, valid_until))
    }

    /// From `V107`, counts each settlement window forward to the sequenced time, or to its expiry, with the index its
    /// underlying held through the interval, which is the state the last command left: nothing changes between two
    /// commands, but its quotes age, and the interval after they stop pricing it counts as missing. Called before the
    /// command acts, `last_now` the last command's time.
    pub(crate) fn count_binary_windows(&mut self, last_now: Millis) {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return;
        }
        let now = self.now;
        let indices: BTreeMap<MarketId, Option<(Fixed, Millis)>> = self
            .binaries
            .windows
            .keys()
            .map(|underlying| (*underlying, self.binary_index(*underlying, last_now)))
            .collect();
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

    /// From `V107`, settles the expiries that have passed: pays or voids each of their strikes, emits each strike's
    /// outcome over its holders' payouts, derives each payout's row, and removes the markets and the windows. From
    /// `V109` only a `Tick` settles, at most `MAX_BINARY_PAYOUTS_PER_COMMAND` holders, once every strike due is marked
    /// at what it pays.
    pub(crate) fn settle_binaries(&mut self, cmd: &Command, events: &mut Events) {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return;
        }
        let split = self.protocol_version >= ProtocolVersion::V109;
        if split && !matches!(cmd, Command::Tick) {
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
        // The windows are counted to their expiries, so each outcome is fixed whichever command settles it.
        let outcomes: Vec<(Due, bool, Option<Fixed>)> = expired
            .into_iter()
            .map(|key| {
                let (underlying, expiry, kind) = key;
                let window = self.binaries.windows[&underlying][&expiry][&kind];
                (key, window.void(window.window_ms), window.average())
            })
            .collect();
        let markets = |key: &Due| due.get(key).map_or(&[][..], Vec::as_slice);
        if split {
            for (key, void, average) in &outcomes {
                self.mark_settling(markets(key), *void, *average);
            }
        }
        let mut budget = if split { MAX_BINARY_PAYOUTS_PER_COMMAND } else { usize::MAX };
        for ((underlying, expiry, kind), void, average) in outcomes {
            let mut settled = true;
            for market in markets(&(underlying, expiry, kind)) {
                if budget == 0 {
                    settled = false;
                    break;
                }
                settled = self.settle_market(*market, void, average, &mut budget, events);
            }
            if settled {
                let windows = self.binaries.windows.get_mut(&underlying).expect("an expired window is held");
                let kinds = windows.get_mut(&expiry).expect("an expired window is held");
                kinds.remove(&kind);
                if kinds.is_empty() {
                    windows.remove(&expiry);
                }
                if windows.is_empty() {
                    self.binaries.windows.remove(&underlying);
                }
            }
        }
        self.prune_binary_models();
    }

    /// From `V109`, marks `markets`, the strikes of an expiry past, at what a yes contract of each pays: 1 when the
    /// average is at or above its strike, else 0. A void expiry's strikes keep their marks.
    fn mark_settling(&mut self, markets: &[MarketId], void: bool, average: Option<Fixed>) {
        if void {
            return;
        }
        for market in markets {
            let strike = self.markets[market].spec.binary.as_ref().expect("a due market is a binary").strike;
            let pays = if yes_wins(void, average, strike) { Fixed::from_int(1) } else { Fixed::ZERO };
            if self.markets[market].mark != Some(pays) {
                self.markets.get_mut(market).expect("a due market is listed").mark = Some(pays);
            }
        }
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

    /// Pays `market`'s holders at `average`, or refunds them when `void`, in account order and at most `budget` of
    /// them, which it spends: each payout is a derived row, in account order, under the strike's `BinarySettled` for
    /// the holders paid and the root over their rows, which names the holders left. Removes the market once none is
    /// left, and returns whether it did.
    fn settle_market(
        &mut self,
        market: MarketId,
        void: bool,
        average: Option<Fixed>,
        budget: &mut usize,
        events: &mut Events,
    ) -> bool {
        let spec = self.markets[&market].spec.binary.clone().expect("a due market is a binary");
        let yes = yes_wins(void, average, spec.strike);
        let paying: Vec<AccountId> = self.markets[&market].binary_holders.iter().take(*budget).copied().collect();
        *budget -= paying.len();
        let first = self.derived.binary_payouts.len();
        let mut paid = Fixed::ZERO;
        let counted = self.protocol_version >= ProtocolVersion::V113;
        for account in paying {
            // The holding is read first: the index may name an account whose holdings a witness left out.
            let holding = self.accounts.get(&account).and_then(|acct| acct.binaries.get(&market)).copied();
            let state = self.markets.get_mut(&market).expect("a due market is listed");
            if state.binary_holders.remove(&account) && counted {
                state.count_holders(-1);
            }
            let Some(holding) = holding else {
                continue;
            };
            // The market's book keeps the holders left, for the house's NAV and the exit.
            state.set_strike_book(state.strike_book().without(&holding));
            let payout = match (void, holding.qty.is_positive(), yes) {
                (true, _, _) => collateral(&holding),
                (false, true, true) | (false, false, false) => holding.qty.abs(),
                _ => Fixed::ZERO,
            };
            let acct = self.accounts.get_mut(&account).expect("a holder is an account");
            acct.balance += payout;
            acct.binaries.remove(&market);
            self.house_cash -= payout;
            paid += payout;
            self.record_binary(account, market);
            self.derived.binary_payouts.push(BinaryPayoutRow { account, market, qty: holding.qty, payout });
        }
        // From `V113` the market's leaf counts the holders left, which a step reads in place of the accounts.
        let state = &self.markets[&market];
        let remaining = if counted { state.holders as usize } else { state.binary_holders.len() };
        if remaining == 0 {
            self.markets.remove(&market);
        }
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
            remaining: remaining as u64,
        }));
        // A payout pays an account's debt first, and what is left once it holds no bet is written off.
        for index in first..first + holders {
            let account = self.derived.binary_payouts[index].account;
            self.settle_bad_debt(account, events);
        }
        remaining == 0
    }
}

/// Whether a strike at `strike` pays its yes side: the expiry is not void and its average is at or above the strike.
fn yes_wins(void: bool, average: Option<Fixed>, strike: Fixed) -> bool {
    !void && average.is_some_and(|average| average >= strike)
}
