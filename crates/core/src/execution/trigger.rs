//! Resting orders a price reaches: each market's triggered orders, filled or cancelled, and from `V40`
//! the closing slice of a triggered reversal its close-spread ceiling refuses.

use crate::Fixed;
use crate::account::RestingOrder;
use crate::command::OrderKind;
use crate::engine::Engine;
use crate::event::{CancelReason, Event, Events, Reject};
use crate::execution::{Exec, PriceGuard};
use crate::guaranteed_stop::NamedStop;
use crate::levels::{FillCause, PositionLevels};
use crate::types::{AccountId, MarketId, OrderId, Side};

impl Engine {
    /// Fills resting orders whose trigger the live price has reached: a stop's price, and a limit's
    /// price or, from `V74`, the mid where the market's least fill rate first lets it fill. While a
    /// market is closed, or its FX market has no price, nothing triggers, so the first fresh price
    /// after that fills everything that gapped through, at that price.
    pub(crate) fn trigger_resting(&mut self, market_id: MarketId, events: &mut Events) {
        let Some(mid) = self.trigger_mid(market_id) else { return };
        self.ensure_hot_indexes();
        self.key_triggers(market_id);
        let resting = self.hot_indexes.as_ref().expect("initialized").triggered(market_id, mid);
        for (order_id, account) in resting {
            self.trigger_order(order_id, account, mid, events);
        }
    }

    /// The live mid resting orders in `market_id` trigger against, or `None` while the market is
    /// closed, has no valid index, or its FX market has no price.
    pub(crate) fn trigger_mid(&self, market_id: MarketId) -> Option<Fixed> {
        let market = &self.markets[&market_id];
        if !market.open || self.live_fx(market_id).is_err() {
            return None;
        }
        market.index(self.now).ok().map(|index| index.mid)
    }

    /// Fills one resting order if `mid` has reached its trigger. A limit the spread keeps out of
    /// reach stays resting; any other failure cancels it, and from `V40` a reversal the market's
    /// close-spread ceiling refuses fills its closing slice before the cancel.
    pub(crate) fn trigger_order(&mut self, order_id: OrderId, account: AccountId, mid: Fixed, events: &mut Events) {
        self.trigger_order_firing(order_id, account, mid, true, events);
    }

    /// `trigger_order`, which with `fire_levels` false leaves the levels its fill attaches for the caller to fire in
    /// its own order (a reopening's closes, `pre_open`).
    pub(crate) fn trigger_order_firing(
        &mut self,
        order_id: OrderId,
        account: AccountId,
        mid: Fixed,
        fire_levels: bool,
        events: &mut Events,
    ) {
        let Some(order) = self.accounts.get(&account).and_then(|acct| acct.orders.get(&order_id)).cloned() else {
            return;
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
            return;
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
        match self.execute(exec, events) {
            Ok(fill) => {
                self.remove_order(account, order_id);
                self.after_fill(fill, FillCause::Order, events);
                self.cancel_linked(account, &order, events);
                // From `V79` the position the fill leaves on the order's side takes its levels, which
                // are checked against its closing price at once unless the caller fires them in its own order.
                let named = PositionLevels::named(order.take_profit, order.stop_loss, order.trail_bps);
                self.attach_levels(account, order.market, order.side, named, events);
                if fire_levels && named.is_some() && self.accounts[&account].levels.contains_key(&order.market) {
                    self.check_attached_levels(account, order.market, events);
                }
            }
            Err(Reject::Slippage { .. }) => {}
            Err(Reject::CloseSpreadCeiling { .. }) => self.fill_closing_slice(account, order_id, &order, guard, events),
            Err(_) => {
                self.remove_order(account, order_id);
                events.push(Event::OrderCancelled { account, order_id, reason: CancelReason::Unfillable });
                self.cancel_linked(account, &order, events);
            }
        }
    }

    /// Fills the closing slice of a triggered order a reversal refusal stopped, then cancels the
    /// order: a triggered order has no client at hand to send the reduce-only close the refusal
    /// asks for. The closing slice is a pure close, so it fills at its clamped charge; if even it
    /// cannot fill, the order cancels as unfillable and the position stays open.
    pub(crate) fn fill_closing_slice(
        &mut self,
        account: AccountId,
        order_id: OrderId,
        order: &RestingOrder,
        guard: PriceGuard,
        events: &mut Events,
    ) {
        let pos_qty = self.accounts.get(&account).map(|acct| acct.position(order.market).qty.abs()).unwrap_or_default();
        let fill = if pos_qty.is_zero() {
            None
        } else {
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
            self.execute(exec, events).ok()
        };
        self.remove_order(account, order_id);
        if let Some(fill) = fill {
            self.after_fill(fill, FillCause::Order, events);
            // The closing slice leaves no position on the order's side for its levels.
            let named = PositionLevels::named(order.take_profit, order.stop_loss, order.trail_bps);
            self.attach_levels(account, order.market, order.side, named, events);
        }
        events.push(Event::OrderCancelled { account, order_id, reason: CancelReason::Unfillable });
        self.cancel_linked(account, order, events);
    }
}
