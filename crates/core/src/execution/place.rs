//! The two ends of a validated order: a market order filled at the live price, and an order rested on its
//! market's book.

use crate::account::RestingOrder;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::execution::{Exec, PriceGuard, Priced};
use crate::levels::FillCause;
use crate::types::OrderId;

impl Engine {
    /// Fills market order `req` as `order_id` at the live price, its fill booked as `cause`, checking the levels
    /// it names against the priced fill first, and attaching them to the position it leaves on its side. A request
    /// fills within its slippage bound of its quote and emits its acceptance between the fill's pricing and its
    /// booking; an order that `waited` for its market's reopening, accepted when it was placed with no price to
    /// quote, fills at the reopening price whatever its quote (`pre_open`).
    /// Error cases:
    /// - as `Engine::execute_checked`, the order's levels checked as `Engine::check_order_levels` checks them
    pub(crate) fn fill_market_order(
        &mut self,
        req: &OrderRequest,
        order_id: OrderId,
        cause: FillCause,
        waited: bool,
        events: &mut Events,
    ) -> Result<(), Reject> {
        let OrderKind::Market { quoted, max_slippage_bps } = req.kind else {
            unreachable!("only a market order fills at once")
        };
        let house_bound = self.markets[&req.market].spec.max_slippage_bps;
        // The client may tighten the house bound but not widen it.
        let max_bps = max_slippage_bps.map_or(house_bound, |client| client.clamp(0, house_bound));
        let guard = if waited { PriceGuard::None } else { PriceGuard::Quote { quoted, max_bps } };
        let exec = Exec {
            account: req.account,
            order_id,
            market: req.market,
            side: req.side,
            qty: req.qty,
            reduce_only: req.reduce_only,
            guard,
            liquidation: false,
            close_checked: cause != FillCause::CloseAll,
            named_stop: req.named_stop(),
        };
        let checked = |engine: &Self, priced: &Priced, share| engine.check_order_levels(req, priced, share);
        let fill = self.execute_checked(exec, events, checked)?;
        if !waited {
            events.push(Event::OrderAccepted { account: req.account, client_id: req.client_id, order_id });
        }
        self.after_fill(fill, cause, events);
        self.attach_levels(req.account, req.market, req.side, req.levels(), events);
        Ok(())
    }

    /// Rests the limit or stop order `req` as `order_id`, paired with the order `link` from `V99`, and emits its
    /// acceptance; from `V112` a market order waiting for its market's reopening rests the same way
    /// (`pre_open`). The order has passed validation; it is not yet checked against the live price.
    pub(crate) fn rest_order(
        &mut self,
        req: &OrderRequest,
        order_id: OrderId,
        link: Option<OrderId>,
        events: &mut Events,
    ) {
        let order = RestingOrder {
            order_id,
            client_id: req.client_id,
            market: req.market,
            side: req.side,
            qty: req.qty,
            kind: req.kind,
            reduce_only: req.reduce_only,
            take_profit: req.take_profit,
            stop_loss: req.stop_loss,
            trail_bps: req.trail_bps,
            link,
        };
        self.index_order(req.account, &order, true);
        self.accounts.get_mut(&req.account).expect("validated").orders.insert(order_id, order);
        self.markets.get_mut(&req.market).expect("validated").resting.insert(order_id, req.account);
        self.record_order(req.account, order_id);
        events.push(Event::OrderAccepted { account: req.account, client_id: req.client_id, order_id });
    }
}
