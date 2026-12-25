//! What a pre-open window takes and how a market reopens from it: a market order placed in the window waits, and
//! the reopening fills the orders waiting and those its price triggers in their fixed order.

use std::collections::BTreeSet;

use crate::Fixed;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::{CancelReason, Event, Events, Reject};
use crate::execution::PriceGuard;
use crate::levels::FillCause;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, OrderId};

/// Why a guaranteed stop is refused on an order that waits for its market's reopening.
pub(crate) const GUARANTEED_STOP_WAITING: &str =
    "the market is in its pre-open window: a guaranteed stop is set once it trades";

/// A reopening's closes: the reduce-only orders it has yet to fill, and the levels it has fired, each once, reached at
/// its turn, by its place in sequence (the order id its write took) and account: a level whose close a refusal leaves
/// set waits for the next price, as on any price, while levels the account writes later take their own turn.
struct Closes {
    orders: BTreeSet<(OrderId, AccountId)>,
    fired: BTreeSet<(OrderId, AccountId)>,
}

impl Engine {
    /// Takes market order `req`, which has passed authorisation, screening and validation, to wait for its
    /// market's reopening: it rests as an order of its own kind, checked as a resting order is (`check_rests`),
    /// and fills at the reopening price. A guaranteed stop is not set while the market cannot trade, so an order
    /// naming one is refused. Emits acceptance or rejection.
    pub(crate) fn wait_for_reopening(&mut self, req: &OrderRequest, events: &mut Events) {
        let checked = match req.guaranteed_stop {
            true => Err(Reject::GuaranteedStopUnavailable { reason: GUARANTEED_STOP_WAITING.into() }),
            false => self.check_rests(req),
        };
        if let Err(reason) = checked {
            return events.push(Event::OrderRejected { account: req.account, client_id: req.client_id, reason });
        }
        let order_id = self.alloc_order_id();
        self.rest_order(req, order_id, None, events);
    }

    /// Whether `market` reopens on the index it is processed at now: it is in a pre-open window whose end has
    /// come, as only then does it read as open with an index.
    pub(crate) fn reopens(&self, market: MarketId) -> bool {
        self.markets[&market].pre_open.is_some()
    }

    /// Reopens `market` at the index it trades at now, its one reopening price, ending its pre-open window: fills
    /// its closes first, the waiting and triggered reduce-only orders and the levels the price reaches, together in
    /// sequence order (an order's id, a level's `PositionLevels::sequence`), then every other waiting and triggered
    /// order in order id order. The levels are counted again whenever a fill moves the stress level, so one it brings
    /// within reach takes its place among the closes left before the next order, and once more after the last
    /// order, as a price fires levels after its orders. From `V115` the levels a triggered fill attaches take their
    /// turn among the closes left, not at once. Its guaranteed stops have fired before, as on every price,
    /// and its close-outs run after, at the same price.
    pub(crate) fn reopen(&mut self, market: MarketId, events: &mut Events) {
        let Some(mid) = self.trigger_mid(market) else { return };
        self.markets.get_mut(&market).expect("listed").pre_open = None;
        events.push(Event::MarketReopened { market, index: mid });
        let (reducing, rest): (Vec<_>, Vec<_>) =
            self.reopening_orders(market, mid).into_iter().partition(|(_, _, reduce_only)| *reduce_only);
        let mut closes = Closes {
            orders: reducing.into_iter().map(|(order_id, account, _)| (order_id, account)).collect(),
            fired: BTreeSet::new(),
        };
        self.fill_closes(market, mid, &mut closes, events);
        for (order_id, account, _) in rest {
            let level = self.markets[&market].stress.level;
            self.fill_at_reopening(order_id, account, mid, events);
            if self.stress_moved(market, level, events) {
                self.fill_closes(market, mid, &mut closes, events);
            }
        }
        self.fill_closes(market, mid, &mut closes, events);
    }

    /// Fills `closes` in sequence order: its reduce-only orders left and the levels the price reaches that it has not
    /// fired, counted again whenever a fill moves the stress level.
    fn fill_closes(&mut self, market: MarketId, mid: Fixed, closes: &mut Closes, events: &mut Events) {
        'round: loop {
            // Each close by its place in sequence: an order by its id, a level, with none, by the order id it took.
            let mut due: Vec<(OrderId, Option<OrderId>, AccountId)> =
                closes.orders.iter().map(|(order_id, account)| (*order_id, Some(*order_id), *account)).collect();
            let reached = self.reached_levels(market, events);
            due.extend(
                reached
                    .into_iter()
                    .filter(|level| !closes.fired.contains(level))
                    .map(|(at, account)| (at, None, account)),
            );
            due.sort_unstable();
            let level = self.markets[&market].stress.level;
            for (at, order, account) in due {
                match order {
                    Some(order_id) => {
                        closes.orders.remove(&(order_id, account));
                        self.fill_at_reopening(order_id, account, mid, events);
                    }
                    None => {
                        // A level fires once its turn finds it reached: one the closes before it took out of reach
                        // stays for a later round, should a later fill bring it back.
                        let nav = self.house_nav();
                        self.refresh_stress(market, nav, events);
                        if self.reached_level(account, market).is_some() {
                            closes.fired.insert((at, account));
                            self.check_attached_levels(account, market, events);
                        }
                    }
                }
                if self.stress_moved(market, level, events) {
                    continue 'round;
                }
            }
            return;
        }
    }

    /// Brings `market`'s stress level to its inputs after a fill, and whether that moved it from `level`.
    fn stress_moved(&mut self, market: MarketId, level: usize, events: &mut Events) -> bool {
        let nav = self.house_nav();
        self.refresh_stress(market, nav, events);
        self.markets[&market].stress.level != level
    }

    /// The orders a reopening of `market` at index `mid` fills, in order id order, each with whether it is
    /// reduce-only: every waiting market order, and every limit and stop `mid` reaches.
    fn reopening_orders(&mut self, market: MarketId, mid: Fixed) -> Vec<(OrderId, AccountId, bool)> {
        self.ensure_hot_indexes();
        self.key_triggers(market);
        let mut orders = self.hot_indexes.as_ref().expect("built above").triggered(market, mid);
        let state = &self.markets[&market];
        let waiting = state.resting.iter().filter(|(order_id, account)| {
            matches!(self.accounts[*account].orders[*order_id].kind, OrderKind::Market { .. })
        });
        orders.extend(waiting.map(|(order_id, account)| (*order_id, *account)));
        orders.sort_unstable();
        orders.dedup();
        orders
            .into_iter()
            .map(|(order_id, account)| {
                let reduce_only = self.accounts[&account].orders[&order_id].reduce_only;
                (order_id, account, reduce_only)
            })
            .collect()
    }

    /// Fills `account`'s order `order_id` at the reopening, if an earlier fill has left it: a waiting market
    /// order at the reopening price whatever its quote, cancelled as unfillable if it cannot fill, and a limit or
    /// stop as `mid` triggers it. A waiting reversal its close-spread ceiling refuses closes the position and cancels
    /// the rest, as a triggered one does: no client is at hand at the reopening to send the close the refusal asks for.
    fn fill_at_reopening(&mut self, order_id: OrderId, account: AccountId, mid: Fixed, events: &mut Events) {
        let Some(order) = self.accounts.get(&account).and_then(|acct| acct.orders.get(&order_id)).cloned() else {
            return;
        };
        if !matches!(order.kind, OrderKind::Market { .. }) {
            // From `V115` the levels the fill attaches take their turn among the closes, not at once.
            let fire_levels = self.protocol_version < ProtocolVersion::V115;
            return self.trigger_order_firing(order_id, account, mid, fire_levels, events);
        }
        let req = OrderRequest {
            account,
            client_id: order.client_id,
            market: order.market,
            side: order.side,
            qty: order.qty,
            kind: order.kind,
            reduce_only: order.reduce_only,
            take_profit: order.take_profit,
            stop_loss: order.stop_loss,
            trail_bps: order.trail_bps,
            guaranteed_stop: false,
            auth: None,
        };
        // Off the book first, as a market order never rests: its fill's levels need the slot it held.
        self.remove_order(account, order_id);
        match self.fill_market_order(&req, order_id, FillCause::Order, true, events) {
            Ok(()) => {}
            Err(Reject::CloseSpreadCeiling { .. }) => {
                self.fill_closing_slice(account, order_id, &order, PriceGuard::None, events);
            }
            Err(_) => events.push(Event::OrderCancelled { account, order_id, reason: CancelReason::Unfillable }),
        }
    }
}
