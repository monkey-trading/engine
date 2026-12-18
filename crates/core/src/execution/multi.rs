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
//! A request is signed as `MultiOrderRequest`, its legs as `MultiLeg[]` in order. Before `V101` it is
//! refused as `Reject::BatchUnsupported`, using no nonce.

use std::collections::BTreeSet;

use crate::access::AccessEvidence;
use crate::auth::RequestScope;
use crate::command::{MAX_MULTI_LEGS, MIN_MULTI_LEGS, MultiLeg, MultiOrderRequest};
use crate::eip712::multi_order_hash;
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::execution::risk::{HouseTotals, LegFill};
use crate::execution::{Exec, PriceGuard};
use crate::levels::FillCause;
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, OrderId};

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
    pub(crate) fn multi_order(&mut self, req: &MultiOrderRequest, evidence: &AccessEvidence, events: &mut Events) {
        let account = req.account;
        let reject = |leg, reason, events: &mut Events| {
            events.push(Event::MultiOrderRejected { account, leg, reason });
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

        let group = events.begin_group();
        let undo = self.begin_multi(account, req.legs.iter().map(|leg| leg.market));
        let mut filled = Vec::with_capacity(req.legs.len());
        for (index, leg) in req.legs.iter().enumerate() {
            match self.fill_leg(req, leg, events) {
                Ok(done) => filled.push(done),
                Err(reason) => {
                    self.rollback_multi(undo, events, group);
                    return reject(Some(leg_index(index)), reason, events);
                }
            }
        }
        let tier_margin = self.tier_margin_of(self.tier_in_force(account));
        let fills: Vec<LegFill> = filled.iter().map(|(_, fill)| *fill).collect();
        if let Err(reason) =
            self.check_multi_margin(&self.accounts[&account], undo.account_before(), &fills, tier_margin)
        {
            self.rollback_multi(undo, events, group);
            return reject(None, reason, events);
        }
        let seq = self.last_seq.expect("a command being applied has a seq");
        let legs = filled.iter().enumerate().map(|(index, (order_id, _))| (leg_index(index), *order_id)).collect();
        events.accept_group(group, Event::MultiOrderAccepted { account, group: seq, legs });
    }

    /// Prices, checks the house's caps for and books one leg as a market order of the account, as
    /// `execute` does but for the account's margin, which the order checks once after its last leg.
    /// Returns the leg's order id and what its margin check needs of it.
    /// Error cases:
    /// - as `price`, for the leg's market and quoted price
    /// - the leg would push the house's net exposure past the market cap or the total cap
    fn fill_leg(
        &mut self,
        req: &MultiOrderRequest,
        leg: &MultiLeg,
        events: &mut Events,
    ) -> Result<(OrderId, LegFill), Reject> {
        self.refresh_session(leg.market, events);
        let house_bound = self.markets[&leg.market].spec.max_slippage_bps;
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
        let fill = self.book(&exec, priced);
        self.after_fill(fill, FillCause::Order, events);
        Ok((order_id, fill_at))
    }
}

/// The list index of a leg, which a `MultiOrderRejected` and a `MultiOrderAccepted` name it by; a request
/// has at most `MAX_MULTI_LEGS` legs.
fn leg_index(index: usize) -> u32 {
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
