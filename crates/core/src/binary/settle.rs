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
use std::ops::Bound;

use serde::{Deserialize, Serialize};

use super::ExpiryKind;
use super::order::collateral;
use super::payouts::PayoutsFrontier;
use super::{BinaryPayoutRow, BinarySettled, BinaryUnderlying};
use crate::Fixed;
use crate::closeout::BadDebt;
use crate::command::Command;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::{Progress, far_from_overflow};
use crate::merkle::Relaid;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Millis};

/// From `V109`, the most holders one command pays at the settlement of binaries.
pub const MAX_BINARY_PAYOUTS_PER_COMMAND: usize = 50_000;

/// An underlying's expiry of one kind: what settles together.
type Due = (MarketId, Millis, ExpiryKind);

/// The settlement of the expiries passed, under way in a command (`Engine::settle_binaries`): the holders it may still
/// pay, the expiry it settles and the strike of it it pays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BinarySettlement {
    /// From `V109` `MAX_BINARY_PAYOUTS_PER_COMMAND` less the holders taken; before it, unbounded.
    pub(crate) budget: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) expiry: Option<ExpirySettlement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) strike: Option<StrikeSettlement>,
}

/// An expiry being settled: its outcome, the strike of it settled last, and whether every one so far left no holder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExpirySettlement {
    pub(crate) due: Due,
    pub(crate) void: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) average: Option<Fixed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<MarketId>,
    pub(crate) settled: bool,
}

/// A strike being settled: its market, whether its yes side wins, and where it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StrikeSettlement {
    pub(crate) market: MarketId,
    pub(crate) yes: bool,
    pub(crate) step: StrikeStep,
}

/// Where a strike's settlement is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum StrikeStep {
    /// Paying its holders in account order: the last one taken, what they were paid, the tree over their payouts, and
    /// those paid that are flat and owe.
    Payouts { after: Option<AccountId>, paid: Fixed, payouts: PayoutsFrontier, debtors: Vec<AccountId> },
    /// Settling those debts in turn: the next, and its settlement once begun.
    Debts { settled: bool, debtors: Vec<AccountId>, at: u64, debt: Option<BadDebt> },
}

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

    /// The expiries past whose windows are held, by underlying, time and kind, each with whether it is void and its
    /// average: the windows are counted to their expiries, so each outcome is fixed whichever command settles it.
    fn expired_binaries(&self) -> Vec<(Due, bool, Option<Fixed>)> {
        self.binaries
            .windows
            .iter()
            .flat_map(|(underlying, windows)| {
                windows.iter().filter(|(expiry, _)| **expiry <= self.now).flat_map(move |(expiry, kinds)| {
                    kinds.iter().map(move |(kind, window)| {
                        ((*underlying, *expiry, *kind), window.void(window.window_ms), window.average())
                    })
                })
            })
            .collect()
    }

    /// From `V107`, opens the settlement of the expiries that have passed, from `V109` in a `Tick` alone, which first
    /// marks every strike due at what it pays: none when no expiry has passed.
    pub(crate) fn open_binary_settlement(&mut self, cmd: &Command) -> Option<BinarySettlement> {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return None;
        }
        let split = self.protocol_version >= ProtocolVersion::V109;
        if split && !matches!(cmd, Command::Tick) {
            return None;
        }
        let expired = self.expired_binaries();
        if expired.is_empty() {
            return None;
        }
        if split {
            let due = self.due_binaries();
            for (key, void, average) in &expired {
                self.mark_settling(due.get(key).map_or(&[][..], Vec::as_slice), *void, *average);
            }
        }
        let budget = if split { MAX_BINARY_PAYOUTS_PER_COMMAND as u64 } else { u64::MAX };
        Some(BinarySettlement { budget, expiry: None, strike: None })
    }

    /// Settles the expiries that have passed, in turn by underlying, time and kind, a daily before a weekly, each one's
    /// strikes by market id: pays or voids each strike, emits its outcome over its holders' payouts, derives each
    /// payout's row, and removes the markets and the windows. From `V109` the command pays at most `budget` holders,
    /// the next going on from the first holder left. A micro-step pays one holder a unit, then settles in turn each
    /// debt those holders leave, selling a debtor's bets back one a unit, and ends a unit at each strike and expiry.
    /// Done once every expiry passed is settled or the budget is spent, its frozen models pruned.
    pub(crate) fn settle_binaries(
        &mut self,
        settlement: &mut BinarySettlement,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        loop {
            if let Some(strike) = settlement.strike.as_mut() {
                let expiry = settlement.expiry.as_mut().expect("a strike settles under its expiry");
                let Progress::Done(settled) =
                    self.settle_strike(strike, expiry, &mut settlement.budget, events, stepping)
                else {
                    return Progress::More;
                };
                (expiry.settled, expiry.after) = (settled, Some(strike.market));
                settlement.strike = None;
                if stepping {
                    return Progress::More;
                }
            }
            if let Some(expiry) = settlement.expiry.as_mut() {
                match self.next_due_strike(expiry.due, expiry.after) {
                    Some(market) if settlement.budget > 0 => {
                        settlement.strike = Some(self.open_strike(market, expiry));
                        continue;
                    }
                    Some(_) => expiry.settled = false,
                    None => {}
                }
                if expiry.settled {
                    self.remove_window(expiry.due);
                }
            }
            let after = settlement.expiry.as_ref().map(|expiry| expiry.due);
            let Some((due, void, average)) = self.next_expired(after) else {
                self.prune_binary_models();
                self.prune_binary_state();
                return Progress::Done(());
            };
            settlement.expiry = Some(ExpirySettlement { due, void, average, after: None, settled: true });
            // An expiry is a member of the walk too, so a unit finishes at most one, strikes or none.
            if stepping && after.is_some() {
                return Progress::More;
            }
        }
    }

    /// The expiry past after `after`, by underlying, time and kind, whose window is held, with whether it is void and
    /// its average.
    fn next_expired(&self, after: Option<Due>) -> Option<(Due, bool, Option<Fixed>)> {
        let from = after.map_or(MarketId::MIN, |(underlying, ..)| underlying);
        self.binaries
            .windows
            .range(from..)
            .flat_map(|(underlying, windows)| {
                windows.range(..=self.now).flat_map(move |(expiry, kinds)| {
                    kinds.iter().map(move |(kind, window)| ((*underlying, *expiry, *kind), window))
                })
            })
            .find(|(due, _)| after.is_none_or(|after| *due > after))
            .map(|(due, window)| (due, window.void(window.window_ms), window.average()))
    }

    /// The strike of `due` past its expiry with the least market id after `after`: an expiry's strikes settle in id
    /// order.
    fn next_due_strike(&self, (underlying, expiry, kind): Due, after: Option<MarketId>) -> Option<MarketId> {
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        self.markets.range((from, Bound::Unbounded)).find_map(|(id, market)| {
            let binary = market.spec.binary.as_ref()?;
            let of_due = (binary.underlying, binary.expiry_ms, binary.kind) == (underlying, expiry, kind);
            (of_due && binary.expiry_ms <= self.now).then_some(*id)
        })
    }

    /// The settlement of `market`, a strike of `expiry`, before its first holder.
    fn open_strike(&self, market: MarketId, expiry: &ExpirySettlement) -> StrikeSettlement {
        let strike = self.markets[&market].spec.binary.as_ref().expect("a due market is a binary").strike;
        let step = StrikeStep::Payouts {
            after: None,
            paid: Fixed::ZERO,
            payouts: PayoutsFrontier::default(),
            debtors: vec![],
        };
        StrikeSettlement { market, yes: yes_wins(expiry.void, expiry.average, strike), step }
    }

    /// Pays the strike's holders at its outcome, or refunds them when its expiry is void, in account order and at most
    /// `budget` of them, which it spends: each payout is a derived row, in account order, under the strike's
    /// `BinarySettled` for the holders paid and the root over their rows, which names the holders left. Removes the
    /// market once none is left. Then settles the debt of each holder paid that is flat and owes, in account order: a
    /// payout pays an account's debt first, and what is left once it holds no bet is written off. Done with whether no
    /// holder is left.
    fn settle_strike(
        &mut self,
        strike: &mut StrikeSettlement,
        expiry: &ExpirySettlement,
        budget: &mut u64,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<bool> {
        let market = strike.market;
        loop {
            match &mut strike.step {
                StrikeStep::Payouts { after, paid, payouts, debtors } => {
                    let holders = self.strike_holders(market, *after, *budget, stepping);
                    if !holders.is_empty() {
                        for account in holders {
                            (*budget, *after) = (*budget - 1, Some(account));
                            let Some(row) = self.pay_holder(market, account, expiry.void, strike.yes) else { continue };
                            *paid += row.payout;
                            payouts.push(row.leaf());
                            // Only a flat account that owes has a debt to settle once the strike is paid.
                            let acct = &self.accounts[&account];
                            if acct.positions.is_empty() && acct.balance.is_negative() {
                                debtors.push(account);
                            }
                        }
                        if stepping {
                            return Progress::More;
                        }
                    }
                    // From `V116` the market's leaf counts the holders left, which a step reads in place of the accounts.
                    let state = &self.markets[&market];
                    let counted = self.protocol_version >= ProtocolVersion::V116;
                    let remaining = if counted { u64::from(state.holders) } else { state.binary_holders.len() as u64 };
                    let spec = state.spec.binary.clone().expect("a due market is a binary");
                    if remaining == 0 {
                        self.markets.remove(&market);
                    }
                    events.push(Event::BinarySettled(BinarySettled {
                        market,
                        strike: spec.strike,
                        expiry_ms: spec.expiry_ms,
                        average: expiry.average,
                        yes: strike.yes,
                        void: expiry.void,
                        holders: payouts.count(),
                        paid: *paid,
                        payouts_root: payouts.root(),
                        remaining,
                    }));
                    let debtors = std::mem::take(debtors);
                    strike.step = StrikeStep::Debts { settled: remaining == 0, debtors, at: 0, debt: None };
                    if stepping {
                        return Progress::More;
                    }
                }
                StrikeStep::Debts { settled, debtors, at, debt } => {
                    if let Some(owed) = debt.as_mut() {
                        let Progress::Done(()) = self.settle_debt(owed, events, stepping) else {
                            return Progress::More;
                        };
                        (*debt, *at) = (None, *at + 1);
                        if stepping {
                            return Progress::More;
                        }
                    }
                    let Some(account) = debtors.get(*at as usize) else { return Progress::Done(*settled) };
                    *debt = Some(BadDebt::of(*account));
                }
            }
        }
    }

    /// The holders of `market` after `after`, in account order, the strike's next holder alone when `stepping`, else up
    /// to `budget` of them; none once the budget is spent.
    fn strike_holders(
        &self,
        market: MarketId,
        after: Option<AccountId>,
        budget: u64,
        stepping: bool,
    ) -> Vec<AccountId> {
        if budget == 0 {
            return Vec::new();
        }
        let from = after.map_or(Bound::Unbounded, Bound::Excluded);
        let mut holders = self.markets[&market].binary_holders.range((from, Bound::Unbounded)).copied();
        if stepping { holders.next().into_iter().collect() } else { holders.take(budget_len(budget)).collect() }
    }

    /// Pays `account`, which the holders' index names a holder of `market`, its payout: `yes`'s side wins, or when
    /// `void` it is refunded what it paid. Its row, derived; none for an account that holds nothing there.
    fn pay_holder(&mut self, market: MarketId, account: AccountId, void: bool, yes: bool) -> Option<BinaryPayoutRow> {
        // The holding is read first: the index may name an account whose holdings a witness left out.
        let holding = self.accounts.get(&account).and_then(|acct| acct.binaries.get(&market)).copied();
        let counted = self.protocol_version >= ProtocolVersion::V116;
        let state = self.markets.get_mut(&market).expect("a due market is listed");
        if state.binary_holders.remove(&account) && counted {
            state.count_holders(-1);
        }
        let holding = holding?;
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
        self.record_binary(account, market);
        let row = BinaryPayoutRow { account, market, qty: holding.qty, payout };
        self.derived.binary_payouts.push(row);
        Some(row)
    }

    /// Removes the window of `due`, an expiry whose every strike has settled.
    fn remove_window(&mut self, (underlying, expiry, kind): Due) {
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

    /// Whether a settlement can go on here at `now`: from `V107`, the expiry under way past with its window held, and
    /// the strike being paid one of its strikes, its payouts a tree's frontier and their sum far from overflow, or the
    /// debt being settled the next of those it leaves.
    pub(crate) fn admits_binary_settlement(&self, settlement: &BinarySettlement, now: Millis) -> bool {
        let expiry_fits = settlement.expiry.as_ref().is_none_or(|expiry| {
            let (underlying, at, kind) = expiry.due;
            let windows = self.binaries.windows.get(&underlying).and_then(|windows| windows.get(&at));
            at <= now && windows.is_some_and(|kinds| kinds.contains_key(&kind))
        });
        let strike_fits = |strike: &StrikeSettlement| {
            let Some(expiry) = settlement.expiry.as_ref() else { return false };
            match &strike.step {
                StrikeStep::Payouts { paid, payouts, .. } => {
                    let binary = self.markets.get(&strike.market).and_then(|market| market.spec.binary.as_ref());
                    binary.is_some_and(|binary| (binary.underlying, binary.expiry_ms, binary.kind) == expiry.due)
                        && payouts.well_formed()
                        && far_from_overflow(*paid)
                }
                StrikeStep::Debts { debtors, at, debt, .. } => {
                    let next = usize::try_from(*at).ok().map(|at| debtors.get(at));
                    next.is_some_and(|next| debt.as_ref().is_none_or(|debt| next == Some(&debt.account)))
                        && *at <= debtors.len() as u64
                }
            }
        };
        self.protocol_version >= ProtocolVersion::V107
            && expiry_fits
            && settlement.strike.as_ref().is_none_or(strike_fits)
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
            self.record_relaid(Relaid::Model(id));
        }
    }
}

/// Whether a strike at `strike` pays its yes side: the expiry is not void and its average is at or above the strike.
fn yes_wins(void: bool, average: Option<Fixed>, strike: Fixed) -> bool {
    !void && average.is_some_and(|average| average >= strike)
}

/// `budget` holders as a count to take.
fn budget_len(budget: u64) -> usize {
    usize::try_from(budget).unwrap_or(usize::MAX)
}
