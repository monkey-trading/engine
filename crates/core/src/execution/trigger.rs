//! Resting orders a price reaches: each market's triggered orders, filled or cancelled, and from `V40`
//! the closing slice of a triggered reversal its close-spread ceiling refuses.
//!
//! A price visits its market's triggered orders in order id order (`RestingWalk`), one order a unit of a micro-step.
//! An order's trigger reads only the order and the mid, and a fill takes orders off the book but never puts one on
//! it or moves another's key, so the walk that runs to its end at once takes the triggered orders once, as the price
//! always has, and a micro-step takes the first after the last it visited from the trigger index: the same orders.
//! A micro-step finds that order in the index's copy of the walk's triggered orders (`HotIndexes::next_triggered`).
//! The walk's first unit builds the copy. While the engine stores its derived indexes between units, each later unit's
//! search takes time logarithmic in the number of triggered orders.

use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::RestingOrder;
use crate::command::OrderKind;
use crate::engine::Engine;
use crate::event::{CancelReason, Event, Events, Reject};
use crate::execution::{Booking, Exec, PriceGuard};
use crate::guaranteed_stop::NamedStop;
use crate::levels::{FillCause, LevelFire, PositionLevels};
use crate::machine::work::{Outcome, Step, Task};
use crate::types::{AccountId, MarketId, OrderId, Side};

/// The resting orders a price reaches in one market, under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestingWalk {
    pub(crate) market: MarketId,
    /// The live mid the orders trigger against, once the walk has begun.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mid: Option<Fixed>,
    /// The last order it visited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<OrderId>,
    /// The triggered orders, taken once by a walk that runs to its end at once, and the next of them.
    #[serde(skip)]
    named: Option<(Vec<(OrderId, AccountId)>, usize)>,
}

/// One resting order the live mid may trigger, under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OrderTrigger {
    pub(crate) order_id: OrderId,
    pub(crate) account: AccountId,
    pub(crate) mid: Fixed,
    #[serde(default)]
    pub(crate) stage: TriggerStage,
    /// Whether the levels its fill attaches are left for the caller to fire in its own order (a reopening's closes,
    /// from `V115`), not checked at once.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) leaves_levels: bool,
}

/// Where a triggered order is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TriggerStage {
    /// Not yet checked against the mid.
    #[default]
    Begin,
    /// Its fill is booking.
    Filling { order: RestingOrder },
    /// The closing slice of `order`, a reversal its ceiling refused, is to be priced at `guard`.
    Slice { order: RestingOrder, guard: PriceGuard },
    /// The closing slice's fill is booking.
    SliceFilling { order: RestingOrder },
    /// The levels its fill attached are being checked against their closing price.
    Attached,
}

impl RestingWalk {
    /// The resting orders the live price reaches in `market`, none visited.
    pub(crate) fn task(market: MarketId) -> Task {
        Task::Resting(RestingWalk { market, mid: None, after: None, named: None })
    }
}

impl OrderTrigger {
    /// `account`'s order `order_id`, to fill if `mid` reaches its trigger.
    pub(crate) fn task(order_id: OrderId, account: AccountId, mid: Fixed) -> Task {
        Self::leaving_levels(order_id, account, mid, false)
    }

    /// `task`, which with `leaves_levels` leaves the levels its fill attaches for the caller to fire in its own order.
    pub(crate) fn leaving_levels(order_id: OrderId, account: AccountId, mid: Fixed, leaves_levels: bool) -> Task {
        Task::Trigger(OrderTrigger { order_id, account, mid, stage: TriggerStage::Begin, leaves_levels })
    }

    /// The closing slice of `account`'s `order`, filled at `guard` before the order cancels (`Engine::fill_closing_slice`).
    pub(crate) fn slice(account: AccountId, order: RestingOrder, guard: PriceGuard) -> Task {
        let (order_id, mid) = (order.order_id, Fixed::ZERO);
        let stage = TriggerStage::Slice { order, guard };
        Task::Trigger(OrderTrigger { order_id, account, mid, stage, leaves_levels: false })
    }
}

impl Engine {
    /// The live mid resting orders in `market_id` trigger against, or `None` while the market is
    /// closed, has no valid index, or its FX market has no price.
    pub(crate) fn trigger_mid(&self, market_id: MarketId) -> Option<Fixed> {
        let market = &self.markets[&market_id];
        if !market.open || self.live_fx(market_id).is_err() {
            return None;
        }
        market.index(self.now).ok().map(|index| index.mid)
    }

    /// One step of the walk over the resting orders whose trigger the live price has reached: a stop's price, and a
    /// limit's price or, from `V74`, the mid where the market's least fill rate first lets it fill, each in order id
    /// order. While a market is closed, or its FX market has no price, nothing triggers, so the first fresh price
    /// after that fills everything that gapped through, at that price.
    pub(crate) fn step_resting(&mut self, walk: &mut RestingWalk, outcome: Option<Outcome>, stepping: bool) -> Step {
        if outcome.is_some() {
            return Step::Yield;
        }
        let market = walk.market;
        let mid = match walk.mid {
            Some(mid) => mid,
            None => {
                let Some(mid) = self.trigger_mid(market) else { return Step::Return(Outcome::Done) };
                walk.mid = Some(mid);
                mid
            }
        };
        let next = match (stepping, &mut walk.named) {
            (false, Some((orders, at))) => {
                *at += 1;
                orders.get(*at - 1).copied()
            }
            (stepping, named) => {
                self.ensure_hot_indexes();
                self.key_triggers(market);
                let indexes = self.hot_indexes.as_mut().expect("built above");
                if stepping {
                    // Each unit takes the next order from the copy of the triggered orders that the index stores
                    // for the walk.
                    let next = indexes.next_triggered(market, mid, walk.after);
                    #[cfg(feature = "closeout-oracle")]
                    if walk.after.is_none() {
                        let orders = indexes.walked_orders();
                        self.oracle_triggers(market, mid, &orders);
                    }
                    next
                } else {
                    let orders = indexes.triggered(market, mid);
                    #[cfg(feature = "closeout-oracle")]
                    if walk.after.is_none() {
                        self.oracle_triggers(market, mid, &orders);
                    }
                    let first = orders.first().copied();
                    *named = Some((orders, 1));
                    first
                }
            }
        };
        let Some((order_id, account)) = next else {
            if stepping && let Some(indexes) = self.hot_indexes.as_mut() {
                indexes.end_walk();
            }
            return Step::Return(Outcome::Done);
        };
        walk.after = Some(order_id);
        Step::Call(OrderTrigger::task(order_id, account, mid))
    }

    /// One step of an order the live mid may trigger: checked and priced, then once booked taken off the book with
    /// its partner and its levels attached and checked; or the closing slice of a reversal its ceiling refuses; or
    /// cancelled.
    pub(crate) fn step_trigger(
        &mut self,
        task: &mut OrderTrigger,
        outcome: Option<Outcome>,
        events: &mut Events,
    ) -> Step {
        let (account, order_id) = (task.account, task.order_id);
        match std::mem::take(&mut task.stage) {
            TriggerStage::Begin => self.trigger_order(task, events),
            TriggerStage::Filling { order } => {
                let fill = outcome.expect("an order's booking hands back its fill").booked();
                self.remove_order(account, order_id);
                self.after_fill(fill, FillCause::Order, events);
                self.cancel_linked(account, &order, events);
                // From `V79` the position the fill leaves on the order's side takes its levels, which
                // are checked against its closing price at once unless the caller fires them in its own order.
                let named = PositionLevels::named(order.take_profit, order.stop_loss, order.trail_bps);
                self.attach_levels(account, order.market, order.side, named, events);
                if !task.leaves_levels && named.is_some() && self.accounts[&account].levels.contains_key(&order.market)
                {
                    task.stage = TriggerStage::Attached;
                    return Step::Call(LevelFire::attached(account, order.market));
                }
                Step::Return(Outcome::Done)
            }
            TriggerStage::Slice { order, guard } => self.fill_closing_slice(task, order, guard, events),
            TriggerStage::SliceFilling { order } => {
                let fill = outcome.expect("a closing slice's booking hands back its fill").booked();
                self.remove_order(account, order_id);
                self.after_fill(fill, FillCause::Order, events);
                // The closing slice leaves no position on the order's side for its levels.
                let named = PositionLevels::named(order.take_profit, order.stop_loss, order.trail_bps);
                self.attach_levels(account, order.market, order.side, named, events);
                self.unfillable(account, &order, events)
            }
            TriggerStage::Attached => Step::Return(Outcome::Done),
        }
    }

    /// Fills one resting order if the mid has reached its trigger. A limit the spread keeps out of
    /// reach stays resting; any other failure cancels it, and from `V40` a reversal the market's
    /// close-spread ceiling refuses fills its closing slice before the cancel.
    fn trigger_order(&mut self, task: &mut OrderTrigger, events: &mut Events) -> Step {
        let (account, order_id, mid) = (task.account, task.order_id, task.mid);
        let Some(order) = self.accounts.get(&account).and_then(|acct| acct.orders.get(&order_id)).cloned() else {
            return Step::Return(Outcome::Done);
        };
        let (triggered, guard) = match (order.kind, order.side) {
            (OrderKind::Limit { price }, Side::Buy) => (mid <= price, PriceGuard::Limit(price)),
            (OrderKind::Limit { price }, Side::Sell) => (mid >= price, PriceGuard::Limit(price)),
            (OrderKind::Stop { price }, Side::Buy) => (mid >= price, PriceGuard::None),
            (OrderKind::Stop { price }, Side::Sell) => (mid <= price, PriceGuard::None),
            // A market order rests only while it waits for its market's reopening, which fills it (`pre_open`).
            (OrderKind::Market { .. }, _) => unreachable!("a waiting market order never triggers"),
        };
        if !triggered {
            return Step::Return(Outcome::Done);
        }
        let exec = Exec {
            account,
            order_id,
            market: order.market,
            side: order.side,
            qty: order.qty,
            reduce_only: order.reduce_only,
            guard,
            liquidation: false,
            close_checked: false,
            // An ordinary stop loss the order names replaces a guarantee the position holds, and so does a trail
            // that attaches; one that cannot leaves the guarantee, which the fill is then checked against.
            named_stop: match (order.stop_loss, order.trail_bps) {
                (None, None) => None,
                (None, Some(bps)) if !self.trail_would_attach(order.market, bps, order.side == Side::Buy) => None,
                (level, _) => Some(NamedStop { level: level.unwrap_or(Fixed::ZERO), guaranteed: false }),
            },
        };
        match self.price_checked(&exec, events, |_, _, _| Ok(())) {
            Ok(priced) => {
                task.stage = TriggerStage::Filling { order };
                Step::Call(Task::Book(Booking::new(exec, priced)))
            }
            Err(Reject::Slippage { .. }) => Step::Return(Outcome::Done),
            Err(Reject::CloseSpreadCeiling { .. }) => self.fill_closing_slice(task, order, guard, events),
            Err(_) => {
                self.remove_order(account, order_id);
                self.unfillable(account, &order, events)
            }
        }
    }

    /// Fills the closing slice of a triggered order a reversal refusal stopped, then cancels the
    /// order: a triggered order has no client at hand to send the reduce-only close the refusal
    /// asks for. The closing slice is a pure close, so it fills at its clamped charge; if even it
    /// cannot fill, the order cancels as unfillable and the position stays open.
    fn fill_closing_slice(
        &mut self,
        task: &mut OrderTrigger,
        order: RestingOrder,
        guard: PriceGuard,
        events: &mut Events,
    ) -> Step {
        let (account, order_id) = (task.account, task.order_id);
        let pos_qty = self.accounts.get(&account).map(|acct| acct.position(order.market).qty.abs()).unwrap_or_default();
        if !pos_qty.is_zero() {
            let exec = Exec {
                account,
                order_id,
                market: order.market,
                side: order.side,
                qty: pos_qty.min(order.qty),
                reduce_only: true,
                guard,
                liquidation: false,
                close_checked: false,
                named_stop: None,
            };
            if let Ok(priced) = self.price_checked(&exec, events, |_, _, _| Ok(())) {
                task.stage = TriggerStage::SliceFilling { order };
                return Step::Call(Task::Book(Booking::new(exec, priced)));
            }
        }
        self.remove_order(account, order_id);
        self.unfillable(account, &order, events)
    }

    /// Cancels `order`, already off the book, as unfillable, with its partner.
    fn unfillable(&mut self, account: AccountId, order: &RestingOrder, events: &mut Events) -> Step {
        let order_id = order.order_id;
        events.push(Event::OrderCancelled { account, order_id, reason: CancelReason::Unfillable });
        self.cancel_linked(account, order, events);
        Step::Return(Outcome::Done)
    }
}
