//! One-cancels-other pairs, from `V99`: two resting limit or stop orders in one market on one signed
//! request, one nonce and one screening, of which both rest or neither does.
//!
//! A pair is rejected whole, and neither leg rests, in each of these cases (`Engine::check_pair`):
//!
//! - A leg is in a knock-out market or a binary market. Those markets accept only single market orders.
//! - A leg is a market order, not a limit or stop order.
//! - The legs are in two markets.
//! - A leg would be rejected as a single order of its own.
//! - The account has fewer than two resting-order slots free.
//!
//! The legs rest as any limit or stop order does, each taking a slot of the account's resting-order limit
//! and each storing the other's order id as its `link`. The link is part of the order's leaf, so the state root
//! binds it. Both legs rest before either is checked against the live price. When the market has a live price to
//! trigger at, a task, `OcoTriggers`, then checks each leg in leg order. A micro-step ends its unit after each leg.
//! When the market has no such price, the legs rest unchecked.
//!
//! A leg never rests part filled, so a fill of either leg cancels the other, and a cancel of either, or any
//! other way a leg leaves the book (a split that cancels it, an unfillable trigger), cancels both, the partner's
//! `OrderCancelled` naming `CancelReason::Linked`; a cancel-all cancels each leg as `CancelReason::Client`. A
//! pair is signed as `OcoRequest`; before `V99` it is refused as `Reject::OcoUnsupported`, using no nonce.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::AccessEvidence;
use crate::account::RestingOrder;
use crate::auth::RequestScope;
use crate::command::{OcoRequest, OrderKind, OrderRequest};
use crate::eip712::oco_hash;
use crate::engine::Engine;
use crate::event::{CancelReason, Event, Events, Reject};
use crate::execution::OrderTrigger;
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, OrderId};

/// A pair's legs, both resting, checked against the live price `mid` in leg order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OcoTriggers {
    pub(crate) account: AccountId,
    pub(crate) ids: [OrderId; 2],
    pub(crate) mid: Fixed,
    #[serde(default)]
    pub(crate) at: usize,
}

impl Engine {
    /// Authorises and screens the request once, then rests both legs and checks each against the live
    /// price, in leg order: a leg the price has reached fills at once, and its fill cancels the other.
    /// Error cases:
    /// - before `V99`
    /// - the signature, nonce, or request expiry fails (see `Engine::authorise`), or access screening
    ///   refuses the account
    /// - a leg that is not a limit or stop order, or the legs name different markets
    /// - a leg `Engine::validate_order` refuses, as a single order of its own would be, naming its
    ///   `client_id`
    /// - fewer than two resting-order slots free (`Engine::check_order_slots`), naming the second leg
    pub(crate) fn place_oco(
        &mut self,
        req: &OcoRequest,
        evidence: &AccessEvidence,
        events: &mut Events,
    ) -> Option<Task> {
        let account = req.account;
        let reject = |client_id, reason, events: &mut Events| {
            events.push(Event::OrderRejected { account, client_id, reason });
            None
        };
        if self.protocol_version < ProtocolVersion::V99 {
            return reject(0, Reject::OcoUnsupported, events);
        }
        let authorised = self.authorise(account, req.auth.as_ref(), RequestScope::Trade, |domain, auth| {
            oco_hash(domain, req, auth.nonce, auth.expires_at)
        });
        let request_hash = self
            .access_domain()
            .zip(req.auth.as_ref())
            .map(|(domain, auth)| oco_hash(&domain, req, auth.nonce, auth.expires_at))
            .unwrap_or_default();
        if let Err(reason) = authorised.and_then(|()| {
            self.check_access(Some(account), None, request_hash, Some(evidence), false, true)
                .map_err(|reason| Reject::Access { reason })
        }) {
            return reject(0, reason, events);
        }
        let legs = req.orders();
        if let Err((client_id, reason)) = self.check_pair(&legs) {
            return reject(client_id, reason, events);
        }
        self.refresh_session(legs[0].market, events);
        let ids = [self.alloc_order_id(), self.alloc_order_id()];
        for (n, leg) in legs.iter().enumerate() {
            self.rest_order(leg, ids[n], Some(ids[1 - n]), events);
        }
        // Both legs rest before either is checked, so a fill finds its partner to cancel.
        let mid = self.trigger_mid(legs[0].market)?;
        Some(Task::Oco(OcoTriggers { account, ids, mid, at: 0 }))
    }

    /// One step of a pair's legs checked against the live price, in leg order: the next leg's trigger, or none left.
    pub(crate) fn step_oco(&mut self, oco: &mut OcoTriggers, outcome: Option<Outcome>) -> Step {
        if outcome.is_some() {
            return Step::Yield;
        }
        let Some(order_id) = oco.ids.get(oco.at).copied() else { return Step::Return(Outcome::Done) };
        oco.at += 1;
        Step::Call(OrderTrigger::task(order_id, oco.account, oco.mid))
    }

    /// Checks `legs` can rest together: limit or stop orders in one market, each one a single order of its
    /// own would pass, and two slots free.
    /// Error cases:
    /// - a leg that is not a limit or stop order, or legs in different markets
    /// - a leg `Engine::validate_order` refuses
    /// - fewer than two slots free, naming the second leg
    fn check_pair(&self, legs: &[OrderRequest; 2]) -> Result<(), (u64, Reject)> {
        let invalid = |client_id, reason: &str| Err((client_id, Reject::InvalidOrder { reason: reason.into() }));
        self.refuse_single_order_markets(&[legs[0].market, legs[1].market])
            .map_err(|reason| (legs[0].client_id, reason))?;
        for leg in legs {
            if matches!(leg.kind, OrderKind::Market { .. }) {
                return invalid(leg.client_id, "a pair rests limit and stop orders");
            }
        }
        if legs[0].market != legs[1].market {
            return invalid(legs[1].client_id, "the legs of a pair name one market");
        }
        for leg in legs {
            self.validate_order(leg).map_err(|reason| {
                // A pair short of places is refused on its second leg, whichever leg the check meets first.
                let slots = matches!(reason, Reject::TooManyOrders { .. } | Reject::TierOrderLimit { .. });
                (if slots { legs[1].client_id } else { leg.client_id }, reason)
            })?;
        }
        self.check_order_slots(legs[0].account, 2).map_err(|reason| (legs[1].client_id, reason))
    }

    /// Cancels the partner of `removed`, an order that has just left `account`'s book, if it still rests,
    /// with an `OrderCancelled` naming `CancelReason::Linked`.
    pub(crate) fn cancel_linked(&mut self, account: AccountId, removed: &RestingOrder, events: &mut Events) {
        let Some(partner) = removed.link else { return };
        if self.remove_order(account, partner).is_some() {
            events.push(Event::OrderCancelled { account, order_id: partner, reason: CancelReason::Linked });
        }
    }
}
