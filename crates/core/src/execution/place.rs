//! The two ends of a validated order: a market order filled at the live price, and an order rested on its
//! market's book.
//!
//! A validated order runs as a task on the work stack, `Placing`. A market order's fill runs as a task of its own,
//! `OrderFill`, which calls the fill's booking (`Booking`). A limit or stop order rests first. When the market has a
//! live price to trigger at, a task, `OrderTrigger`, then checks that order against the price. When the market has no
//! such price, the order rests unchecked. In protocol versions up to `V13`, a task of another kind, `RestingWalk`,
//! checks the market's whole book instead.
//!
//! In protocol version `V112` and later, a market order placed while its market waits for its reopening price
//! (`Engine::waits_for_reopening`) does not fill. It rests as an order of its own kind, takes a resting-order slot
//! and fills at the reopening price (`pre_open`). A close-all entry does not wait in this way. It is priced at
//! once, and is rejected while its market counts as closed, including during a pre-open window.

use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::account::RestingOrder;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::execution::{Booking, Exec, OrderTrigger, PriceGuard, Priced, RestingWalk};
use crate::levels::FillCause;
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::types::OrderId;

/// A market order's fill under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OrderFill {
    pub(crate) req: OrderRequest,
    pub(crate) order_id: OrderId,
    pub(crate) cause: FillCause,
    /// Whether it waited for its market's reopening.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) waited: bool,
    /// Whether its fill is booking.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) filling: bool,
}

/// A validated order being filled or rested.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Placing {
    pub(crate) req: OrderRequest,
    pub(crate) cause: FillCause,
    /// Whether it has been filled or rested, and waits for the task that fills it or checks it.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) begun: bool,
}

impl Placing {
    /// Validated order `req`, its fill to be booked as `cause`.
    pub(crate) fn task(req: OrderRequest, cause: FillCause) -> Task {
        Task::Place(Placing { req, cause, begun: false })
    }
}

impl Engine {
    /// One step of market order `req`'s fill as `order_id` at the live price, its fill booked as `cause`: priced,
    /// checking the levels it names against the priced fill first, then once booked its acceptance, its fill, and
    /// the levels it names attached to the position it leaves on its side. A request fills within its slippage bound
    /// of its quote; an order that `waited` for its market's reopening, accepted when it was placed with no price to
    /// quote, fills at the reopening price whatever its quote (`pre_open`). A refused fill hands back its reason.
    pub(crate) fn step_order_fill(
        &mut self,
        task: &mut OrderFill,
        outcome: Option<Outcome>,
        events: &mut Events,
    ) -> Step {
        let req = &task.req;
        if task.filling {
            let fill = outcome.expect("an order's booking hands back its fill").booked();
            if !task.waited {
                events.push(Event::OrderAccepted {
                    account: req.account,
                    client_id: req.client_id,
                    order_id: task.order_id,
                });
            }
            self.after_fill(fill, task.cause, events);
            self.attach_levels(req.account, req.market, req.side, req.levels(), events);
            return Step::Return(Outcome::Done);
        }
        let OrderKind::Market { quoted, max_slippage_bps } = req.kind else {
            unreachable!("only a market order fills at once")
        };
        let house_bound = self.markets[&req.market].spec.max_slippage_bps;
        // The client may tighten the house bound but not widen it.
        let max_bps = max_slippage_bps.map_or(house_bound, |client| client.clamp(0, house_bound));
        let guard = if task.waited { PriceGuard::None } else { PriceGuard::Quote { quoted, max_bps } };
        let exec = Exec {
            account: req.account,
            order_id: task.order_id,
            market: req.market,
            side: req.side,
            qty: req.qty,
            reduce_only: req.reduce_only,
            guard,
            liquidation: false,
            close_checked: task.cause != FillCause::CloseAll,
            named_stop: req.named_stop(),
        };
        let checked = |engine: &Self, priced: &Priced, share| engine.check_order_levels(req, priced, share);
        match self.price_checked(&exec, events, checked) {
            Ok(priced) => {
                task.filling = true;
                Step::Call(Task::Book(Booking::new(exec, priced)))
            }
            Err(reason) => Step::Return(Outcome::Refused(reason)),
        }
    }

    /// One step of a validated order: filled now as a market order or rested as a limit or stop order, each
    /// emitting acceptance or rejection. A resting order is checked against the live price at once: from `V14` only
    /// that order, and before `V14` the market's whole book. From `V112` a market order in a pre-open window waits for
    /// the reopening price, but for a close-all's, which closes now.
    pub(crate) fn step_placing(&mut self, task: &mut Placing, outcome: Option<Outcome>, events: &mut Events) -> Step {
        let req = &task.req;
        if task.begun {
            if let Some(Outcome::Refused(reason)) = outcome {
                events.push(Event::OrderRejected { account: req.account, client_id: req.client_id, reason });
            }
            return Step::Return(Outcome::Done);
        }
        task.begun = true;
        self.refresh_session(req.market, events);
        match req.kind {
            OrderKind::Market { .. } if task.cause != FillCause::CloseAll && self.waits_for_reopening(req.market) => {
                self.wait_for_reopening(req, events);
                Step::Return(Outcome::Done)
            }
            OrderKind::Market { .. } => {
                let order_id = self.alloc_order_id();
                let fill = OrderFill { req: req.clone(), order_id, cause: task.cause, waited: false, filling: false };
                Step::Call(Task::OrderFill(fill))
            }
            OrderKind::Limit { .. } | OrderKind::Stop { .. } => {
                let order_id = self.alloc_order_id();
                self.rest_order(req, order_id, None, events);
                if self.protocol_version < ProtocolVersion::V14 {
                    Step::Call(RestingWalk::task(req.market))
                } else if let Some(mid) = self.trigger_mid(req.market) {
                    Step::Call(OrderTrigger::task(order_id, req.account, mid))
                } else {
                    Step::Return(Outcome::Done)
                }
            }
        }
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
