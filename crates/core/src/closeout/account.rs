//! One account's close-out as a task: a position a unit before `V81`, and from it, while a grid applies, a portfolio
//! step a unit, each member's fill booked by its own task, then any bad debt settled, a bet sold back a unit.

use std::collections::BTreeSet;
use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::Position;
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::execution::{Booking, Exec, PriceGuard, Priced};
use crate::levels::FillCause;
use crate::machine::Progress;
use crate::machine::work::{Outcome, Step, Task};
use crate::portfolio::CloseoutContext;
use crate::types::{AccountId, MarketId, Millis, Side};

use super::BadDebt;

/// Where a close-out runs, as `portfolio::CloseoutContext` names it, holding what it reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Context {
    /// A price move, and every other check but a weekend gap's start, at the close-out level `level_bps`.
    Price { level_bps: i64 },
    /// A weekend gap's start at `at` over the markets in `closing`, for an account whose tier discount is
    /// `discount_bps`.
    Weekend { at: Millis, closing: BTreeSet<MarketId>, discount_bps: i64 },
}

/// One account's close-out under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseOut {
    pub(crate) account: AccountId,
    pub(crate) context: Context,
    /// Whether its `CloseOut` event is out.
    #[serde(default, skip_serializing_if = "Not::not")]
    announced: bool,
    /// The members of the portfolio step under way left to close, in market order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    members: Vec<(MarketId, Position)>,
    /// Whether it waits for a member's fill to be booked.
    #[serde(default, skip_serializing_if = "Not::not")]
    filling: bool,
    /// The settlement of the debt it leaves once nothing more closes, its bets sold back one a unit
    /// (`Engine::settle_debt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) debt: Option<BadDebt>,
    /// The house NAV and stress level the step scored each member left at, which the close-out oracle checks
    /// each fill against; kept only under the oracle, within one call.
    #[cfg(feature = "closeout-oracle")]
    #[serde(skip)]
    scored: Vec<(Fixed, usize)>,
}

impl Context {
    /// The context `portfolio::close_out_portfolio` reads.
    fn borrowed(&self) -> CloseoutContext<'_> {
        match self {
            Context::Price { level_bps } => CloseoutContext::Price { level_bps: *level_bps },
            Context::Weekend { at, closing, discount_bps } => {
                CloseoutContext::Weekend { at: *at, closing, discount_bps: *discount_bps }
            }
        }
    }

    /// What a fill of the close-out is booked as.
    fn cause(&self) -> FillCause {
        match self {
            Context::Price { .. } => FillCause::CloseOut,
            Context::Weekend { .. } => FillCause::WeekendCloseOut,
        }
    }
}

impl CloseOut {
    /// `account`'s close-out in `context`, not yet begun.
    pub(crate) fn new(account: AccountId, context: Context) -> Self {
        Self {
            account,
            context,
            announced: false,
            members: Vec::new(),
            filling: false,
            debt: None,
            #[cfg(feature = "closeout-oracle")]
            scored: Vec::new(),
        }
    }

    /// Whether it waits for a fill's booking.
    pub(crate) fn filling(&self) -> bool {
        self.filling
    }

    /// The members of its step under way left to close.
    pub(crate) fn members(&self) -> &[(MarketId, Position)] {
        &self.members
    }
}

impl Engine {
    /// A weekend gap's close-out of `account` over `closing` at `at`, at the tier discount the gap's start reads
    /// once, before its first step (`Engine::gap_margin`).
    pub(crate) fn weekend_close_out_task(&self, account: AccountId, closing: &BTreeSet<MarketId>, at: Millis) -> Task {
        let discount_bps = self.gap_margin(account, at).discount_bps;
        let context = Context::Weekend { at, closing: closing.clone(), discount_bps };
        Task::CloseOut(CloseOut::new(account, context))
    }

    /// One step of an account's close-out: a member's booked fill taken up, a unit's end; or the next position to
    /// close priced and booked; or, once nothing is left to close or a fill fails, any bad debt settled.
    pub(crate) fn step_close_out(
        &mut self,
        task: &mut CloseOut,
        outcome: Option<Outcome>,
        events: &mut Events,
        stepping: bool,
    ) -> Step {
        if task.debt.is_some() {
            return self.closed_out(task, events, stepping);
        }
        if task.filling {
            task.filling = false;
            let fill = outcome.expect("a close-out's booking hands back its fill").booked();
            // Once the account is flat, this task's next step finds nothing more to close and starts settling any debt
            // the fill leaves before it returns to its caller (`Engine::closed_out`).
            self.record_fill(fill, task.context.cause(), events);
            return Step::Yield;
        }
        let account = task.account;
        let qty = match self.portfolio_rules() {
            Some(_) => {
                if task.members.is_empty() {
                    let Some(step) = self.next_portfolio_step(account, task.context.borrowed()) else {
                        return self.closed_out(task, events, stepping);
                    };
                    self.announce(task, step.equity, step.requirement, events);
                    #[cfg(feature = "closeout-oracle")]
                    {
                        task.scored = step.navs.0.into_iter().zip(step.navs.1).collect();
                    }
                    task.members = step.members;
                }
                let (market, pos) = task.members.remove(0);
                #[cfg(feature = "closeout-oracle")]
                if !task.scored.is_empty() {
                    let (nav, level) = task.scored.remove(0);
                    self.oracle_scored_nav(nav);
                    self.oracle_scored_level(market, level, matches!(task.context, Context::Price { .. }));
                }
                (market, pos.qty)
            }
            None => {
                let next = match &task.context {
                    Context::Price { level_bps } => {
                        self.next_closeout(account, *level_bps).map(|(market, pos, e, m)| (market, pos.qty, e, m))
                    }
                    Context::Weekend { at, closing, discount_bps } => {
                        self.next_weekend_closeout(account, closing, *at, *discount_bps)
                    }
                };
                let Some((market, qty, equity, margin)) = next else { return self.closed_out(task, events, stepping) };
                self.announce(task, equity, margin, events);
                (market, qty)
            }
        };
        match self.price_close_out(task, qty, events) {
            Ok((exec, priced)) => {
                task.filling = true;
                Step::Call(Task::Book(Booking::new(exec, priced)))
            }
            Err(_) => self.closed_out(task, events, stepping),
        }
    }

    /// Emits the close-out's `CloseOut` event, once, before its first fill.
    fn announce(&mut self, task: &mut CloseOut, equity: Fixed, margin: Fixed, events: &mut Events) {
        if !task.announced {
            events.push(Event::CloseOut { account: task.account, equity, margin });
            task.announced = true;
        }
    }

    /// Prices the close of the position of `qty` units in `market` the close-out takes next: at the price a fill
    /// takes now on a price move, at the market's mark at a weekend gap's start.
    /// Error cases:
    /// - as `Engine::price_checked` or `Engine::price_close_at`
    fn price_close_out(
        &mut self,
        task: &CloseOut,
        (market, qty): (MarketId, Fixed),
        events: &mut Events,
    ) -> Result<(Exec, Priced), Reject> {
        let order_id = self.alloc_order_id();
        let exec = Exec {
            account: task.account,
            order_id,
            market,
            side: if qty.is_positive() { Side::Sell } else { Side::Buy },
            qty: qty.abs(),
            reduce_only: true,
            guard: PriceGuard::None,
            liquidation: true,
            close_checked: false,
            named_stop: None,
        };
        let priced = match task.context {
            Context::Price { .. } => self.price_checked(&exec, events, |_, _, _| Ok(()))?,
            Context::Weekend { .. } => {
                let state = &self.markets[&market];
                let (mark, fx_mark) = (state.mark.expect("only a marked market closes at a gap"), state.fx_mark);
                self.price_close_at(&exec, mark, fx_mark)?
            }
        };
        Ok((exec, priced))
    }

    /// Ends an account's close-out: settles any bad debt it leaves, a bet sold back a unit when `stepping`
    /// (`Engine::settle_debt`).
    fn closed_out(&mut self, task: &mut CloseOut, events: &mut Events, stepping: bool) -> Step {
        let account = task.account;
        let debt = task.debt.get_or_insert_with(|| BadDebt::of(account));
        match self.settle_debt(debt, events, stepping) {
            Progress::More => Step::Yield,
            Progress::Done(()) => Step::Return(Outcome::Done),
        }
    }
}
