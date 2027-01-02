//! A multi-leg order's legs: filled at once in the live path, `undo` putting the state back on a refusal; in a
//! micro-step one leg's pricing, or one markout its fill matches, a unit, each unit's writes kept in the
//! continuation's overlay (`execution::overlay`) until the order is refused, which discards it, or accepted, which
//! applies it a part a unit. From `V117` the legs settle no bad debt: the order settles it once it is accepted, at once
//! in the live path and, in a micro-step, once its overlay is applied, a bet sold back a unit.

use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::account::Account;
use crate::closeout::BadDebt;
use crate::command::{MultiLeg, MultiOrderRequest};
use crate::engine::Engine;
use crate::event::{Event, Events, Fill, Reject};
use crate::execution::multi::{check_shape, leg_index};
use crate::execution::overlay::Overlay;
use crate::execution::risk::{HouseTotals, LegFill};
use crate::execution::{Booking, Exec, PriceGuard, Priced};
use crate::levels::FillCause;
use crate::machine::Progress;
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, OrderId};

/// A multi-leg order's legs under way, its request authorised, screened and checked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MultiOrderWalk {
    pub(crate) req: MultiOrderRequest,
    /// Each leg priced, in leg order: its order id and what the margin check reads of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) priced: Vec<(OrderId, LegFill)>,
    /// The leg whose fill is booking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) booking: Option<Booking>,
    /// What the legs have written, which no unit has put in the state yet.
    #[serde(default)]
    pub(crate) overlay: Overlay,
    /// Whether its group of events is open, and whether the order is accepted, its overlay being applied.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) begun: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) accepted: bool,
    /// From `V117`, the settlement of the account's bad debt once the accepted order's overlay is applied, its bets
    /// sold back one a unit (`Engine::settle_debt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) debt: Option<BadDebt>,
}

/// What a unit of the legs came to.
enum Legs {
    More,
    Refused(Option<u32>, Reject),
    Accepted,
}

impl MultiOrderWalk {
    /// The legs of `req`, none filled.
    pub(crate) fn task(req: MultiOrderRequest) -> Task {
        Task::Multi(Box::new(MultiOrderWalk {
            req,
            priced: Vec::new(),
            booking: None,
            overlay: Overlay::default(),
            begun: false,
            accepted: false,
            debt: None,
        }))
    }

    /// Whether these are the legs of `req`, the command's own request, of a shape a multi-order takes: two to ten
    /// legs, each market once, each quantity and quoted price within the input bound.
    pub(crate) fn runs(&self, req: &MultiOrderRequest) -> bool {
        let markets = self.markets();
        let inputs = req.legs.iter().all(|leg| leg.qty.is_valid_input() && leg.quoted.is_valid_input());
        self.req == *req && check_shape(&markets).is_ok() && inputs
    }

    /// The legs' markets, in leg order.
    fn markets(&self) -> Vec<MarketId> {
        self.req.legs.iter().map(|leg| leg.market).collect()
    }
}

impl Engine {
    /// One step of a multi-leg order's legs: at once in the live path; in a micro-step a leg priced, a markout its
    /// fill matches, the margin check once every leg has filled, a part of an accepted order's overlay applied, or,
    /// from `V117`, once it is applied, one of the account's bets sold back or the rest of its debt written off.
    pub(crate) fn step_multi(&mut self, walk: &mut MultiOrderWalk, events: &mut Events, stepping: bool) -> Step {
        let account = walk.req.account;
        if !stepping {
            self.fill_legs(&walk.req, events);
            return Step::Return(Outcome::Done);
        }
        if walk.accepted {
            if self.apply_overlay_part(&mut walk.overlay) {
                return Step::Yield;
            }
            if self.protocol_version >= ProtocolVersion::V117 {
                let debt = walk.debt.get_or_insert_with(|| BadDebt::of(account));
                if let Progress::More = self.settle_debt(debt, events, true) {
                    return Step::Yield;
                }
            }
            return Step::Return(Outcome::Done);
        }
        if !walk.begun {
            events.begin_group();
            walk.begun = true;
        }
        let markets = walk.markets();
        let mut beneath = self.overlay_in(account, &walk.overlay, &markets);
        if let Some(booking) = &walk.booking
            && let Some(booked) = &booking.booked
            && let Some(at) = self.next_match(&booking.exec, booked.mark(&booking.priced), &booked.marking)
        {
            self.overlay_row(&mut beneath, &walk.overlay, at);
        }
        let legs = self.legs_unit(walk, beneath.account(), events);
        self.overlay_out(&mut walk.overlay, &markets, beneath);
        match legs {
            Legs::More => Step::Yield,
            Legs::Refused(leg, reason) => {
                walk.overlay = Overlay::default();
                // The legs' fills were timed on the engine, though what they wrote stayed in the overlay; a rebuilt
                // engine timed none of the earlier units' fills.
                let timed = self.fill_times.len().saturating_sub(events.group_fills());
                self.fill_times.truncate(timed);
                events.discard_group();
                events.push(Event::MultiOrderRejected { account, leg, reason });
                Step::Return(Outcome::Done)
            }
            Legs::Accepted => {
                walk.accepted = true;
                let seq = self.last_seq.expect("a command being applied has a seq");
                let legs = walk.priced.iter().enumerate().map(|(index, (order_id, _))| (leg_index(index), *order_id));
                events.accept_group(Event::MultiOrderAccepted { account, group: seq, legs: legs.collect() });
                Step::Yield
            }
        }
    }

    /// A unit of the legs, the overlay over the state: a markout the booking leg's fill matches, or its fill once
    /// booked; or the next leg priced and its booking begun; or, once every leg has filled, the account held to its
    /// initial requirement once, on what the legs left it, against the account as the state holds it beneath them.
    fn legs_unit(&mut self, walk: &mut MultiOrderWalk, before: &Account, events: &mut Events) -> Legs {
        if let Some(booking) = walk.booking.as_mut() {
            match self.step_booking(booking) {
                Step::Yield => return Legs::More,
                Step::Return(outcome) => {
                    self.after_leg_fill(outcome.booked(), events);
                    walk.booking = None;
                    return Legs::More;
                }
                Step::Call(_) => unreachable!("a booking calls nothing"),
            }
        }
        let index = walk.priced.len();
        if let Some(leg) = walk.req.legs.get(index) {
            return match self.price_leg(&walk.req, leg, events) {
                Ok((exec, priced, fill)) => {
                    walk.priced.push((exec.order_id, fill));
                    let mut booking = Booking::new(exec, priced);
                    self.begin_booking(&mut booking);
                    walk.booking = Some(booking);
                    Legs::More
                }
                Err(reason) => Legs::Refused(Some(leg_index(index)), reason),
            };
        }
        let account = walk.req.account;
        let tier_margin = self.tier_margin_of(self.tier_in_force(account));
        let fills: Vec<LegFill> = walk.priced.iter().map(|(_, fill)| *fill).collect();
        match self.check_multi_margin(&self.accounts[&account], before, &fills, tier_margin) {
            Ok(()) => Legs::Accepted,
            Err(reason) => Legs::Refused(None, reason),
        }
    }

    /// Fills every leg of `req`, a request authorised, screened and checked, or none, at once, and from `V117` settles the
    /// account's debt once the order is accepted.
    pub(crate) fn fill_legs(&mut self, req: &MultiOrderRequest, events: &mut Events) {
        let account = req.account;
        let reject = |leg, reason, events: &mut Events| {
            events.push(Event::MultiOrderRejected { account, leg, reason });
        };
        events.begin_group();
        let undo = self.begin_multi(account, req.legs.iter().map(|leg| leg.market));
        let mut filled = Vec::with_capacity(req.legs.len());
        for (index, leg) in req.legs.iter().enumerate() {
            match self.price_leg(req, leg, events) {
                Ok((exec, priced, fill_at)) => {
                    let fill = self.book(&exec, priced);
                    self.after_leg_fill(fill, events);
                    filled.push((exec.order_id, fill_at));
                }
                Err(reason) => {
                    self.rollback_multi(undo, events);
                    return reject(Some(leg_index(index)), reason, events);
                }
            }
        }
        let tier_margin = self.tier_margin_of(self.tier_in_force(account));
        let fills: Vec<LegFill> = filled.iter().map(|(_, fill)| *fill).collect();
        if let Err(reason) =
            self.check_multi_margin(&self.accounts[&account], undo.account_before(), &fills, tier_margin)
        {
            self.rollback_multi(undo, events);
            return reject(None, reason, events);
        }
        let seq = self.last_seq.expect("a command being applied has a seq");
        let legs = filled.iter().enumerate().map(|(index, (order_id, _))| (leg_index(index), *order_id)).collect();
        events.accept_group(Event::MultiOrderAccepted { account, group: seq, legs });
        if self.protocol_version >= ProtocolVersion::V117 {
            self.settle_bad_debt(account, events);
        }
    }

    /// A leg's fill once booked: `after_fill`, but from `V117` without the debt's settlement, which waits for the order
    /// to be accepted.
    fn after_leg_fill(&mut self, fill: Fill, events: &mut Events) {
        if self.protocol_version < ProtocolVersion::V117 {
            return self.after_fill(fill, FillCause::Order, events);
        }
        let account = fill.account;
        self.record_fill(fill, FillCause::Order, events);
        self.note_filled(account, FillCause::Order);
    }

    /// Prices and checks the house's caps for one leg as a market order of the account, as `execute` does but for
    /// the account's margin, which the order checks once after its last leg. Returns the leg's fill to book and what
    /// its margin check needs of it.
    /// Error cases:
    /// - as `price`, for the leg's market and quoted price
    /// - the leg would push the house's net exposure past the market cap or the total cap
    fn price_leg(
        &mut self,
        req: &MultiOrderRequest,
        leg: &MultiLeg,
        events: &mut Events,
    ) -> Result<(Exec, Priced, LegFill), Reject> {
        self.refresh_session(leg.market, events);
        let house_bound = self.markets[&leg.market].spec.max_slippage_bps();
        // The client may tighten the house bound but not widen it.
        let max_bps = req.max_slippage_bps.map_or(house_bound, |client| client.clamp(0, house_bound));
        let order_id = self.alloc_order_id();
        let exec = Exec {
            account: req.account,
            order_id,
            market: leg.market,
            side: leg.side,
            qty: leg.qty,
            reduce_only: req.reduce_only,
            guard: PriceGuard::Quote { quoted: leg.quoted, max_bps },
            liquidation: false,
            close_checked: false,
            named_stop: None,
        };
        let nav = self.house_nav();
        self.refresh_stress(leg.market, nav, events);
        let share = self.best_price_share(req.account);
        let priced = self.price(&exec, share)?;
        if priced.increases {
            self.check_leg_caps(&exec, &priced, &HouseTotals::of(self))?;
        }
        let fill_at = LegFill { market: leg.market, mid: priced.mid, fx: priced.fx, increases: priced.increases };
        Ok((exec, priced, fill_at))
    }
}
