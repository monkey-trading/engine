//! One-cancels-other test harness: the `V99` setup, signed pairs, and readers of their events.

use engine_core::auth::RequestAuth;
use engine_core::command::{Command, OcoLeg, OcoRequest, OrderKind};
use engine_core::eip712;
use engine_core::event::{CancelReason, Event};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, OrderId, Side};

use crate::common::close_spread::evidence;
use crate::common::session_keys::funded_at;
use crate::common::{Client, Harness, f};

/// The `V99` access harness: client 1 declared and holding 100000 USD, client 7 not yet onboarded, and
/// BTC priced at 100000.
pub fn funded() -> (Harness, Client, Client) {
    funded_at(ProtocolVersion::V99)
}

/// A leg resting a limit order of `qty` at `price`, with `client_id`.
pub fn limit(client_id: u64, market: MarketId, side: Side, qty: &str, price: &str) -> OcoLeg {
    leg(client_id, market, side, qty, OrderKind::Limit { price: f(price) }, false)
}

/// A leg resting a stop order of `qty` at `price`, with `client_id`.
pub fn stop(client_id: u64, market: MarketId, side: Side, qty: &str, price: &str) -> OcoLeg {
    leg(client_id, market, side, qty, OrderKind::Stop { price: f(price) }, false)
}

/// `leg` as a reduce-only order.
pub fn reducing(leg: OcoLeg) -> OcoLeg {
    OcoLeg { reduce_only: true, ..leg }
}

fn leg(client_id: u64, market: MarketId, side: Side, qty: &str, kind: OrderKind, reduce_only: bool) -> OcoLeg {
    OcoLeg { client_id, market, side, qty: f(qty), kind, reduce_only }
}

/// The signed, screened pair of `legs` for `account`, signed by `signer` with `nonce`, expiring a minute on.
pub fn oco_cmd(h: &Harness, signer: &Client, account: AccountId, nonce: u64, legs: [OcoLeg; 2]) -> Command {
    let mut request = OcoRequest { account, legs, auth: None };
    let expires_at = h.ts + 60_000;
    let hash = eip712::oco_hash(&signer.domain, &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&signer.key, &hash), pq: None });
    let ev = evidence(h, hash, Some(account), None);
    Command::AccessPlaceOco { request, evidence: ev }
}

/// The client's pair of `legs`, signed with its next nonce, sequenced.
pub fn oco(h: &mut Harness, client: &Client, legs: [OcoLeg; 2]) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(client.account);
    let cmd = oco_cmd(h, client, client.account, nonce, legs);
    h.cmd(cmd)
}

/// The order ids `events` accepted, in order.
pub fn accepted(events: &[Event]) -> Vec<OrderId> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::OrderAccepted { order_id, .. } => Some(*order_id),
            _ => None,
        })
        .collect()
}

/// The orders `events` cancelled, with why, in order.
pub fn cancelled(events: &[Event]) -> Vec<(OrderId, CancelReason)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::OrderCancelled { order_id, reason, .. } => Some((*order_id, *reason)),
            _ => None,
        })
        .collect()
}

/// The order ids `client` rests, in id order.
pub fn resting(h: &Harness, client: &Client) -> Vec<OrderId> {
    h.engine.accounts()[&client.account].orders.keys().copied().collect()
}

/// Asserts every order of `client` that names a partner is one whose own link names it back, in the same market.
pub fn assert_paired(h: &Harness, client: &Client) {
    let orders = &h.engine.accounts()[&client.account].orders;
    for (id, order) in orders {
        let Some(partner) = order.link else { continue };
        let other = orders.get(&partner).unwrap_or_else(|| panic!("order {id} names {partner}, which does not rest"));
        assert_eq!((other.link, other.market), (Some(*id), order.market), "order {id} and {partner} are not a pair");
    }
}
