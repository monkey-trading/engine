//! Settling binaries: at expiry paying or voiding every strike of the expiry and taking its markets out of the state,
//! from the index counted through its settlement window (`windows`).
//!
//! The bet settles at the time-weighted mean of the underlying's index mid over its window, each interval between
//! two commands weighted by the index the underlying held through it. The index counts as present through an
//! interval only until its quotes stop being fresh enough to price (`SettlementWindow::count`), and the rest of the
//! interval counts as missing. A strike pays its yes side when the mean is at or above it and its no side otherwise. A
//! window in which the index was missing for more than a sixth of its length (5 of 30 minutes), or for all of it,
//! voids every strike of the expiry: each holder is refunded what it paid.
//! Each strike logs one `BinarySettled` with its holders' count, what they were paid and the root over their
//! payouts (`payouts`); each holder's payout is a row of the command's derived output (`Engine::take_derived`).
//!
//! Before `V109` the first command at or after an expiry settles it whole. From `V109` only a `Tick` settles, and it
//! pays at most `MAX_BINARY_PAYOUTS_PER_COMMAND` holders: the expiries due by underlying, time and kind, a daily before
//! a weekly, each one's strikes by market id and each strike's holders by account, the next `Tick` going on from the
//! first holder left unpaid, so the prices and requests sequenced between two `Tick`s wait behind one bound's payouts
//! at most. Each command that settles a strike or pays some of its holders logs a `BinarySettled` for them, `holders`
//! 0 for a strike nobody held, which names how many it leaves; the strike stays listed until its last holder is paid,
//! its market's book counting only the holders left, and the expiry's window stays until its last strike leaves. Each
//! `Tick` first marks every strike due that is not void at what a yes contract pays, 1 or 0, an expiry a unit before
//! it pays anyone, so the house's NAV and the vault's exit value a holding at its payout whichever command pays it; a
//! void strike keeps its mark, as its refunds differ by holder.
//!
//! A holder that the settlement paid may still owe a debt. Once a strike has paid the holders it reaches, the
//! settlement settles the debt of each such holder, in account order. It settles only the holders that hold no CFD
//! position and have negative cash. The payout has already gone towards the debt. The settlement then sells back that
//! holder's other bets that can still trade, one in each unit. Whatever that holder still owes once it holds no bet
//! is written off (`closeout`).
//!
//! Settlement runs in `machine::Phase::Binaries`, the last phase before a command halts. That phase comes after the
//! command's rollover, its close-out checks and the senior notes' work. The engine then lists any ladder that is due
//! (`list`).

use std::collections::BTreeSet;
use std::ops::Bound;

use serde::{Deserialize, Serialize};

use super::order::collateral;
use super::payouts::PayoutsFrontier;
use super::windows::{Due, Marking, yes_wins};
use super::{BINARY_ID_BASE, BinaryPayoutRow, BinarySettled, BinaryUnderlying};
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

/// The settlement of the expiries passed, under way in a command (`Engine::settle_binaries`): the holders it may still
/// pay, the expiry it settles and the strike of it it pays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BinarySettlement {
    /// From `V109` `MAX_BINARY_PAYOUTS_PER_COMMAND` less the holders taken; before it, unbounded.
    pub(crate) budget: u64,
    /// From `V109`, the marking of every expiry's strikes at what they pay, one expiry a unit, before any holder is
    /// paid; none once it is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) marking: Option<Marking>,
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
    /// From `V107`, opens the settlement of the expiries that have passed, from `V109` in a `Tick` alone, which first
    /// marks every strike due at what it pays: none when no expiry has passed.
    pub(crate) fn open_binary_settlement(&self, cmd: &Command) -> Option<BinarySettlement> {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return None;
        }
        let split = self.protocol_version >= ProtocolVersion::V109;
        if split && !matches!(cmd, Command::Tick) {
            return None;
        }
        self.next_expired(None)?;
        let budget = if split { MAX_BINARY_PAYOUTS_PER_COMMAND as u64 } else { u64::MAX };
        let marking = split.then_some(Marking { after: None });
        Some(BinarySettlement { budget, marking, expiry: None, strike: None })
    }

    /// Settles the expiries that have passed, in turn by underlying, time and kind, a daily before a weekly, each one's
    /// strikes by market id: pays or voids each strike, emits its outcome over its holders' payouts, derives each
    /// payout's row, and removes the markets and the windows. From `V109` it first marks every expiry's strikes, and
    /// the command pays at most `budget` holders, the next going on from the first holder left. A micro-step marks an
    /// expiry a unit, pays one holder a unit, then settles in turn each
    /// debt those holders leave, selling a debtor's bets back one a unit, and ends a unit at each strike and expiry.
    /// Done once every expiry passed is settled or the budget is spent, its frozen models pruned.
    pub(crate) fn settle_binaries(
        &mut self,
        settlement: &mut BinarySettlement,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        loop {
            if let Some(marking) = settlement.marking.as_mut() {
                match self.next_expired(marking.after) {
                    Some((due, void, average)) => {
                        self.mark_due(due, void, average);
                        marking.after = Some(due);
                        if stepping {
                            return Progress::More;
                        }
                        continue;
                    }
                    None => settlement.marking = None,
                }
            }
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

    /// The strike of `due` past its expiry with the least market id after `after`: an expiry's strikes settle in id
    /// order.
    fn next_due_strike(&self, (underlying, expiry, kind): Due, after: Option<MarketId>) -> Option<MarketId> {
        let from = after.map_or(Bound::Included(BINARY_ID_BASE), Bound::Excluded);
        self.markets.range((from, Bound::Unbounded)).find_map(|(id, market)| {
            market.spec.binary_underlying().filter(|of| *of == underlying)?;
            let binary = market.spec.binary()?;
            let of_due = (binary.underlying, binary.expiry_ms, binary.kind) == (underlying, expiry, kind);
            (of_due && binary.expiry_ms <= self.now).then_some(*id)
        })
    }

    /// The settlement of `market`, a strike of `expiry`, before its first holder.
    fn open_strike(&self, market: MarketId, expiry: &ExpirySettlement) -> StrikeSettlement {
        let strike = self.markets[&market].spec.binary().expect("a due market is a binary").strike;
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
                    let spec = state.spec.binary().cloned().expect("a due market is a binary");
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
        self.require_decided(market);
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

    /// Whether a settlement can go on here at `now`: from `V107`, nothing paid while its marking runs, which only
    /// `V109` has, from an expiry past whose window is held, the expiry under way past with its window held, and the
    /// strike being paid one of its strikes, its payouts a tree's frontier and their sum far from overflow, or its debts
    /// settled once it has paid every holder the budget reaches, gone if none is left, the debt being settled the next
    /// of those it leaves, a debtor that no longer holds the strike, under way as `Engine::debt_under_way` holds it.
    pub(crate) fn admits_binary_settlement(&self, settlement: &BinarySettlement, now: Millis) -> bool {
        let expiry_fits = settlement.expiry.as_ref().is_none_or(|expiry| self.holds_expired(expiry.due, now));
        let strike_fits = |strike: &StrikeSettlement| {
            let Some(expiry) = settlement.expiry.as_ref() else { return false };
            match &strike.step {
                StrikeStep::Payouts { paid, payouts, .. } => {
                    let binary = self.markets.get(&strike.market).and_then(|market| market.spec.binary.as_ref());
                    binary.is_some_and(|binary| (binary.underlying, binary.expiry_ms, binary.kind) == expiry.due)
                        && payouts.well_formed()
                        && far_from_overflow(*paid)
                }
                StrikeStep::Debts { settled, debtors, at, debt } => {
                    let next = usize::try_from(*at).ok().map(|at| debtors.get(at));
                    // A strike pays every holder the budget reaches before its debts: once none is left it is gone.
                    let listed = self.markets.contains_key(&strike.market);
                    let paid = if *settled { !listed } else { listed && settlement.budget == 0 };
                    // Each debtor was paid, which took its holding of the strike.
                    let unheld = |account: &AccountId| {
                        self.accounts.get(account).is_some_and(|acct| !acct.binaries.contains_key(&strike.market))
                    };
                    let next_fits = next.is_some_and(|next| next.is_none_or(unheld));
                    let debt_fits = debt.as_ref().is_none_or(|debt| {
                        next == Some(Some(&debt.account)) && self.debt_under_way(debt, debt.account)
                    });
                    next_fits && paid && debt_fits && *at <= debtors.len() as u64
                }
            }
        };
        // A strike settles only under its expiry, so no expiry under way means no strike either; an honest marking
        // has marked last an expiry past whose window it leaves held.
        let marking_fits = settlement.marking.is_none_or(|marking| {
            self.protocol_version >= ProtocolVersion::V109
                && settlement.expiry.is_none()
                && marking.after.is_none_or(|after| self.holds_expired(after, now))
        });
        self.protocol_version >= ProtocolVersion::V107
            && marking_fits
            && expiry_fits
            && settlement.strike.as_ref().is_none_or(strike_fits)
    }

    /// Drops the frozen models no listed series names and the parameters do not hold.
    fn prune_binary_models(&mut self) {
        let named: BTreeSet<u32> = self.markets.values().filter_map(|m| m.spec.binary().map(|b| b.model)).collect();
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

/// `budget` holders as a count to take.
fn budget_len(budget: u64) -> usize {
    usize::try_from(budget).unwrap_or(usize::MAX)
}
