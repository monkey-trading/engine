//! Multi-leg orders, from `V101`: two to ten market orders, each in a market of its own, on one signed
//! request that fills every leg or none.
//!
//! The legs run in list order on one nonce and one sequenced time, each priced and counted as an order of
//! its own: its market's stress level, the account's toxicity add-on and volume tier, the size spread of
//! its slice, its profit fee, volume and markout. A leg's price must hold its quoted price within the
//! order's slippage bound, which a market's own bound caps, and a leg that grows a position meets the
//! house's exposure caps as the legs before it left them. No leg is held to the account's margin alone:
//! once every leg has filled, the account is held to its initial requirement once, on what the legs left
//! it, so a hedge that needs the credit of both its legs opens (`Engine::check_multi_margin`). A leg's
//! refusal, or the margin's, refuses the order: the account, its markets and the house are put back as they
//! were (`MultiUndo`), so the order spends its nonce and nothing else, and the one event is
//! `MultiOrderRejected`, which names the leg whose refusal it is. An order that fills is
//! `MultiOrderAccepted`, with its legs' fills after it, and its group is its command's seq.
//!
//! From `V117` the account's bad debt settles once, after the order is accepted (`Engine::settle_debt`), in the live
//! path and a micro-step's alike: a leg that leaves the account with no position and negative cash sells no bet back
//! and writes nothing off, so a refusal has nothing outside the legs to put back, and a later leg cannot spend what
//! that sale pays. Before it each leg's fill settled the debt at once, as a single order's does.
//!
//! A request is signed as `MultiOrderRequest`, its legs as `MultiLeg[]` in order. Before `V101` it is
//! refused as `Reject::BatchUnsupported`, using no nonce.

use std::collections::BTreeSet;

use crate::access::AccessEvidence;
use crate::auth::RequestScope;
use crate::command::{MAX_MULTI_LEGS, MIN_MULTI_LEGS, MultiOrderRequest};
use crate::eip712::multi_order_hash;
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::machine::work::Task;
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

mod legs;
pub(crate) use legs::MultiOrderWalk;

impl Engine {
    /// Authorises and screens the request once, checks its shape, then fills every leg, or none.
    /// Error cases:
    /// - before `V101`
    /// - the signature, nonce, or request expiry fails (see `Engine::authorise`), or access screening
    ///   refuses the account
    /// - fewer than `MIN_MULTI_LEGS` or more than `MAX_MULTI_LEGS` legs, or a market named twice
    /// - a leg whose market is unlisted, or whose quantity or quoted price is out of range, or an account
    ///   never credited
    /// - a leg the market refuses as a single order is refused, but for its margin (see
    ///   `Engine::price`), or its house capacity
    /// - the account's equity after every leg below its initial requirement
    pub(crate) fn multi_order(
        &mut self,
        req: &MultiOrderRequest,
        evidence: &AccessEvidence,
        events: &mut Events,
    ) -> Option<Task> {
        let account = req.account;
        let reject = |leg, reason, events: &mut Events| {
            events.push(Event::MultiOrderRejected { account, leg, reason });
            None
        };
        if self.protocol_version < ProtocolVersion::V101 {
            return reject(None, Reject::BatchUnsupported, events);
        }
        let authorised = self.authorise(account, req.auth.as_ref(), RequestScope::Trade, |domain, auth| {
            multi_order_hash(domain, req, auth.nonce, auth.expires_at)
        });
        let request_hash = self
            .access_domain()
            .zip(req.auth.as_ref())
            .map(|(domain, auth)| multi_order_hash(&domain, req, auth.nonce, auth.expires_at))
            .unwrap_or_default();
        if let Err(reason) = authorised.and_then(|()| {
            self.check_access(Some(account), None, request_hash, Some(evidence), false, true)
                .map_err(|reason| Reject::Access { reason })
        }) {
            return reject(None, reason, events);
        }
        let markets: Vec<MarketId> = req.legs.iter().map(|leg| leg.market).collect();
        if let Err(reason) = check_shape(&markets).and_then(|()| self.refuse_single_order_markets(&markets)) {
            return reject(None, reason, events);
        }
        for (index, leg) in req.legs.iter().enumerate() {
            if let Err(reason) = self.orderable(account, leg.market, leg.qty, Some(leg.quoted)) {
                return reject(Some(leg_index(index)), reason, events);
            }
        }
        Some(MultiOrderWalk::task(req.clone()))
    }
}

/// The list index of a leg, which a `MultiOrderRejected` and a `MultiOrderAccepted` name it by; a request
/// has at most `MAX_MULTI_LEGS` legs.
pub(super) fn leg_index(index: usize) -> u32 {
    u32::try_from(index).expect("a request has at most MAX_MULTI_LEGS legs")
}

/// Checks the legs number `MIN_MULTI_LEGS` to `MAX_MULTI_LEGS` and name each market once.
/// Error cases:
/// - fewer or more legs
/// - a market named twice
pub(super) fn check_shape(markets: &[MarketId]) -> Result<(), Reject> {
    let invalid = |reason: &str| Err(Reject::InvalidOrder { reason: reason.into() });
    if !(MIN_MULTI_LEGS..=MAX_MULTI_LEGS).contains(&markets.len()) {
        return invalid("a multi-leg order has two to ten legs");
    }
    let mut named = BTreeSet::new();
    if markets.iter().any(|market| !named.insert(*market)) {
        return invalid("market named twice");
    }
    Ok(())
}
