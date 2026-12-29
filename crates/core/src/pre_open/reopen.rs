//! What a pre-open window takes and how a market reopens from it: a market order placed in the window waits, and
//! the reopening fills the orders waiting and those its price triggers in their fixed order.
//!
//! A reopening is a task (`Reopening`) whose units are those of a price: the orders it fills are taken one a unit of
//! a micro-step, as are the levels each round of its closes counts, and then each close and order fills a unit. Its
//! lists are taken from the state at the point the live path takes them whole, so both take the same.

use std::collections::BTreeSet;
use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::RestingOrder;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::{CancelReason, Event, Events, Reject};
use crate::execution::{OrderFill, OrderTrigger, PriceGuard};
use crate::levels::{FillCause, LevelFire};
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, OrderId};

/// Why a guaranteed stop is refused on an order that waits for its market's reopening.
pub(crate) const GUARANTEED_STOP_WAITING: &str =
    "the market is in its pre-open window: a guaranteed stop is set once it trades";

/// A market's reopening under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reopening {
    pub(crate) market: MarketId,
    /// The reopening price, once it has begun.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mid: Option<Fixed>,
    /// The orders it fills in order id order, each with whether it is reduce-only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) orders: Vec<(OrderId, AccountId, bool)>,
    #[serde(default)]
    pub(crate) stage: ReopenStage,
    /// The reduce-only orders it has yet to fill, and the levels it has fired, each once, by its place in sequence
    /// (the order id its write took) and account: a level whose close a refusal leaves set waits for the next price,
    /// as on any price, while levels the account writes later take their own turn.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) closes: BTreeSet<(OrderId, AccountId)>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) fired: BTreeSet<(OrderId, AccountId)>,
    /// The other orders it has filled, and the stress level before the one under way.
    #[serde(default)]
    pub(crate) rest_at: usize,
    #[serde(default)]
    pub(crate) rest_level: usize,
    /// The round of closes under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) round: Option<CloseRound>,
    /// What the task it called is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) awaiting: Option<Awaiting>,
}

/// Where a reopening is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReopenStage {
    /// Taking the orders it fills, one a unit of a micro-step.
    #[default]
    Orders,
    /// Filling its closes, then the next of the other orders, or then ending.
    Closes { then_rest: bool },
    /// Filling the next of the other orders.
    Rest,
}

/// One round of a reopening's closes: the stress level it began at, its levels the price reaches, taken one a unit
/// of a micro-step, and once they are, its closes in sequence order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseRound {
    /// The index mid its levels are counted at, or `None` when no level can be reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mid: Option<Fixed>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) reached: Vec<(OrderId, AccountId)>,
    /// The last account a micro-step counted, and whether the count is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) counted: Option<AccountId>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) built: bool,
    #[serde(default)]
    pub(crate) level: usize,
    /// Each close by its place in sequence: an order by its id, a level, with none, by the order id it took.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) due: Vec<(OrderId, Option<OrderId>, AccountId)>,
    #[serde(default)]
    pub(crate) at: usize,
}

/// The task a reopening waits on, and what it needs of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Awaiting {
    /// A close of the round: an order's or a level's.
    Close,
    /// One of the other orders.
    Rest,
    /// A waiting market order's fill, which a refusal cancels, or for a reversal its ceiling refuses, fills its
    /// closing slice first; `close` says whether it is a close of the round.
    MarketOrder { account: AccountId, order: RestingOrder, close: bool },
}

impl Reopening {
    /// `market`'s reopening at the index it trades at now.
    pub(crate) fn task(market: MarketId) -> Task {
        Task::Reopen(Reopening {
            market,
            mid: None,
            orders: Vec::new(),
            stage: ReopenStage::Orders,
            closes: BTreeSet::new(),
            fired: BTreeSet::new(),
            rest_at: 0,
            rest_level: 0,
            round: None,
            awaiting: None,
        })
    }

    /// The orders the reopening fills that are not reduce-only, in order id order.
    fn rest(&self) -> impl Iterator<Item = (OrderId, AccountId)> + '_ {
        self.orders
            .iter()
            .filter(|(_, _, reduce_only)| !reduce_only)
            .map(|(order_id, account, _)| (*order_id, *account))
    }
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

    /// One step of `market`'s reopening at the index it trades at now, its one reopening price, ending its pre-open
    /// window: it fills its closes first, the waiting and triggered reduce-only orders and the levels the price
    /// reaches, together in sequence order (an order's id, a level's `PositionLevels::sequence`), then every other
    /// waiting and triggered order in order id order. The levels are counted again whenever a fill moves the stress
    /// level, so one it brings within reach takes its place among the closes left before the next order, and once
    /// more after the last order, as a price fires levels after its orders. From `V115` the levels a triggered fill
    /// attaches take their turn among the closes left, not at once. Its guaranteed stops have fired before, as on
    /// every price, and its close-outs run after, at the same price.
    pub(crate) fn step_reopening(
        &mut self,
        task: &mut Reopening,
        outcome: Option<Outcome>,
        events: &mut Events,
        stepping: bool,
    ) -> Step {
        let market = task.market;
        if let Some(awaiting) = task.awaiting.take() {
            return self.reopening_resumed(task, awaiting, outcome, events);
        }
        let Some(mid) = task.mid else {
            let Some(mid) = self.trigger_mid(market) else { return Step::Return(Outcome::Done) };
            self.markets.get_mut(&market).expect("listed").pre_open = None;
            events.push(Event::MarketReopened { market, index: mid });
            task.mid = Some(mid);
            if !stepping {
                task.orders = self.reopening_orders(market, mid);
                self.close_first(task);
            }
            return Step::Yield;
        };
        match task.stage {
            ReopenStage::Orders => {
                let after = task.orders.last().map(|(order_id, _, _)| *order_id);
                match self.next_reopening_order(market, mid, after) {
                    Some(order) => task.orders.push(order),
                    None => {
                        if let Some(indexes) = self.hot_indexes.as_mut() {
                            indexes.end_walk();
                        }
                        self.close_first(task);
                    }
                }
                Step::Yield
            }
            ReopenStage::Closes { then_rest } => self.step_closes(task, mid, then_rest, events, stepping),
            ReopenStage::Rest => {
                let Some((order_id, account)) = task.rest().nth(task.rest_at) else {
                    task.stage = ReopenStage::Closes { then_rest: false };
                    return Step::Yield;
                };
                task.rest_level = self.markets[&market].stress.level;
                match self.reopening_fill(order_id, account, mid, false) {
                    Some((child, awaiting)) => {
                        task.awaiting = Some(awaiting.unwrap_or(Awaiting::Rest));
                        Step::Call(child)
                    }
                    None => self.reopening_resumed(task, Awaiting::Rest, None, events),
                }
            }
        }
    }

    /// Once a reopening's orders are taken: its reduce-only orders close first, among the levels its price reaches.
    fn close_first(&self, task: &mut Reopening) {
        task.closes = task.orders.iter().filter(|(_, _, reduce)| *reduce).map(|(id, acct, _)| (*id, *acct)).collect();
        task.stage = ReopenStage::Closes { then_rest: true };
    }

    /// A reopening's step once the task it called has handed back.
    fn reopening_resumed(
        &mut self,
        task: &mut Reopening,
        awaiting: Awaiting,
        outcome: Option<Outcome>,
        events: &mut Events,
    ) -> Step {
        let market = task.market;
        let close = match awaiting {
            Awaiting::Close => true,
            Awaiting::Rest => false,
            Awaiting::MarketOrder { account, order, close } => {
                match outcome {
                    Some(Outcome::Refused(Reject::CloseSpreadCeiling { .. })) => {
                        task.awaiting = Some(if close { Awaiting::Close } else { Awaiting::Rest });
                        return Step::Call(OrderTrigger::slice(account, order, PriceGuard::None));
                    }
                    Some(Outcome::Refused(_)) => {
                        let order_id = order.order_id;
                        events.push(Event::OrderCancelled { account, order_id, reason: CancelReason::Unfillable });
                    }
                    _ => {}
                }
                close
            }
        };
        if close {
            let round = task.round.as_mut().expect("a close belongs to a round");
            if self.stress_moved(market, round.level, events) {
                task.round = None;
            } else {
                round.at += 1;
            }
            return Step::Yield;
        }
        task.rest_at += 1;
        if self.stress_moved(market, task.rest_level, events) {
            task.stage = ReopenStage::Closes { then_rest: true };
        }
        Step::Yield
    }

    /// One step of a round of the reopening's closes: the round begun, its levels counted, or its next close filled;
    /// a fill that moves the stress level begins the round again.
    fn step_closes(
        &mut self,
        task: &mut Reopening,
        mid: Fixed,
        then_rest: bool,
        events: &mut Events,
        stepping: bool,
    ) -> Step {
        let market = task.market;
        let Some(round) = task.round.as_mut() else {
            let counted_at = self.begin_reached_levels(market, events);
            let reached = match (counted_at, stepping) {
                (Some(at), false) => self.reached_levels(market, at),
                _ => Vec::new(),
            };
            let built = !stepping || counted_at.is_none();
            let level = self.markets[&market].stress.level;
            let round = CloseRound { mid: counted_at, reached, counted: None, built, level, due: Vec::new(), at: 0 };
            task.round = Some(round);
            if built {
                task.round.as_mut().expect("set above").due = due_closes(task);
            }
            return Step::Yield;
        };
        if !round.built {
            let at = round.mid.expect("a round that counts levels has their mid");
            match self.next_reached_level(market, at, round.counted) {
                Some((account, reached)) => {
                    round.counted = Some(account);
                    round.reached.extend(reached.map(|sequence| (sequence, account)));
                }
                None => {
                    round.built = true;
                    let due = due_closes(task);
                    task.round.as_mut().expect("the round under way").due = due;
                }
            }
            return Step::Yield;
        }
        let Some((at, order, account)) = round.due.get(round.at).copied() else {
            task.round = None;
            if !then_rest {
                return Step::Return(Outcome::Done);
            }
            task.stage = ReopenStage::Rest;
            return Step::Yield;
        };
        match order {
            Some(order_id) => {
                task.closes.remove(&(order_id, account));
                match self.reopening_fill(order_id, account, mid, true) {
                    Some((child, awaiting)) => {
                        task.awaiting = Some(awaiting.unwrap_or(Awaiting::Close));
                        Step::Call(child)
                    }
                    None => self.reopening_resumed(task, Awaiting::Close, None, events),
                }
            }
            None => {
                // A level fires once its turn finds it reached: one the closes before it took out of reach stays for
                // a later round, should a later fill bring it back.
                let nav = self.house_nav();
                self.refresh_stress(market, nav, events);
                if self.reached_level(account, market).is_none() {
                    return self.reopening_resumed(task, Awaiting::Close, None, events);
                }
                task.fired.insert((at, account));
                task.awaiting = Some(Awaiting::Close);
                Step::Call(LevelFire::attached(account, market))
            }
        }
    }

    /// Brings `market`'s stress level to its inputs after a fill, and whether that moved it from `level`.
    fn stress_moved(&mut self, market: MarketId, level: usize, events: &mut Events) -> bool {
        let nav = self.house_nav();
        self.refresh_stress(market, nav, events);
        self.markets[&market].stress.level != level
    }

    /// Returns the orders that a reopening of `market` at index `mid` fills, in order id order, each with whether it
    /// is reduce-only. The orders are every waiting market order and every limit and stop order that `mid` reaches.
    fn reopening_orders(&mut self, market: MarketId, mid: Fixed) -> Vec<(OrderId, AccountId, bool)> {
        self.ensure_hot_indexes();
        self.key_triggers(market);
        let indexes = self.hot_indexes.as_ref().expect("built above");
        let mut orders = indexes.triggered(market, mid);
        orders.extend(indexes.waiting(market));
        orders.sort_unstable();
        orders.dedup();
        orders.into_iter().map(|(order_id, account)| self.reopening_order(order_id, account)).collect()
    }

    /// Returns the first order with an id after `after` that `reopening_orders` gives, or the first order when `after`
    /// is `None`. A micro-step calls it to take the orders one a unit. The first search builds the trigger index's
    /// copy of the triggered orders. While the engine stores its derived indexes between units, each later search takes
    /// time logarithmic in the number of orders that the reopening fills.
    fn next_reopening_order(
        &mut self,
        market: MarketId,
        mid: Fixed,
        after: Option<OrderId>,
    ) -> Option<(OrderId, AccountId, bool)> {
        self.ensure_hot_indexes();
        self.key_triggers(market);
        let indexes = self.hot_indexes.as_mut().expect("built above");
        let triggered = indexes.next_triggered(market, mid, after);
        let (order_id, account) = triggered.into_iter().chain(indexes.next_waiting(market, after)).min()?;
        Some(self.reopening_order(order_id, account))
    }

    /// Returns the order id `order_id` and the account `account`, with whether that order is reduce-only. Panics when
    /// `account` does not exist or has no order `order_id`. That cannot happen while every order in the trigger index
    /// rests in its account.
    fn reopening_order(&self, order_id: OrderId, account: AccountId) -> (OrderId, AccountId, bool) {
        (order_id, account, self.accounts[&account].orders[&order_id].reduce_only)
    }

    /// The fill of `account`'s order `order_id` at the reopening, if an earlier fill has left it, with what the
    /// reopening waits for of it when it is a waiting market order: such an order fills at the reopening price
    /// whatever its quote, cancelled as unfillable if it cannot fill, and a limit or stop fills as `mid` triggers
    /// it. A waiting reversal its close-spread ceiling refuses closes the position and cancels the rest, as a
    /// triggered one does: no client is at hand at the reopening to send the close the refusal asks for.
    fn reopening_fill(
        &mut self,
        order_id: OrderId,
        account: AccountId,
        mid: Fixed,
        close: bool,
    ) -> Option<(Task, Option<Awaiting>)> {
        let order = self.accounts.get(&account).and_then(|acct| acct.orders.get(&order_id)).cloned()?;
        if !matches!(order.kind, OrderKind::Market { .. }) {
            // From `V115` the levels the fill attaches take their turn among the closes, not at once.
            let leaves_levels = self.protocol_version >= ProtocolVersion::V115;
            return Some((OrderTrigger::leaving_levels(order_id, account, mid, leaves_levels), None));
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
        let fill = OrderFill { req, order_id, cause: FillCause::Order, waited: true, filling: false };
        Some((Task::OrderFill(fill), Some(Awaiting::MarketOrder { account, order, close })))
    }
}

/// A round's closes in sequence order: its reduce-only orders left and the levels it counted that it has not
/// fired.
fn due_closes(task: &Reopening) -> Vec<(OrderId, Option<OrderId>, AccountId)> {
    let round = task.round.as_ref().expect("a round under way");
    let mut due: Vec<(OrderId, Option<OrderId>, AccountId)> =
        task.closes.iter().map(|(order_id, account)| (*order_id, Some(*order_id), *account)).collect();
    let unfired = round.reached.iter().filter(|level| !task.fired.contains(level));
    due.extend(unfired.map(|(at, account)| (*at, None, *account)));
    due.sort_unstable();
    due
}
