//! `POST /v1/orders/multi`, a multi-leg order, from `V101`.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, State};
use axum::{Extension, Json};
use engine_core::Engine;
use engine_core::command::{Command, MAX_MULTI_LEGS, MIN_MULTI_LEGS, MultiOrderRequest};
use engine_core::eip712::multi_order_hash;
use engine_core::event::Event;
use engine_core::request_limits::RequestKind;
use engine_core::types::{AccountId, MarketId};
use tracing::field::display;
use tracing::{Span, debug};

use crate::access::SlotKind;
use crate::api::actions::{SlotFor, api_screen, holds_position, signature_domain};
use crate::api::{ApiError, ApiResult, ApiState};

/// Places a multi-leg order, from `V101`: two to ten market orders in distinct markets that all fill or none
/// does, on one signature, one nonce and one screening; the request counts once against the rate limits. A
/// request that claims to only reduce takes the screening reserve's slot when the account holds a position
/// in every market it names, and any other takes an order's.
/// Error cases:
/// - the request names more legs than an order may have
/// - the request is not authorised for its account
/// - access screening refuses the account, or its capacity or source is unavailable
/// - the sequencer has stopped, or sequencing is halted
pub(super) async fn multi_order(
    State(s): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(mut req): Json<MultiOrderRequest>,
) -> ApiResult<Vec<Event>> {
    // A request signed over more legs than an order may have can only be refused, so it is refused before
    // its signature is hashed or a nonce is used.
    Span::current().record("id", display(req.account));
    if req.legs.len() > MAX_MULTI_LEGS {
        debug!(legs = req.legs.len(), "request refused: more legs than a multi-leg order has");
        return Err(ApiError::BadRequest("more legs than a multi-leg order has".into()));
    }
    let auth = req.auth.take();
    let admitted = s
        .admit_screened(req.account, auth, (RequestKind::MultiOrder, true), |domain, auth| {
            multi_order_hash(domain, &req, auth.nonce, auth.expires_at)
        })
        .await?;
    req.auth = admitted.auth;
    let auth = req.auth.as_ref().ok_or(ApiError::Unauthorized("missing signature"))?;
    let hash = multi_order_hash(&signature_domain(&s), &req, auth.nonce, auth.expires_at);
    let kind = if req.reduce_only {
        let (account, markets) = (req.account, req.legs.iter().map(|leg| leg.market).collect::<Vec<_>>());
        SlotFor::reducing(move |engine| holds_every_leg(engine, account, &markets))
    } else {
        SlotFor::Kind(SlotKind::Opening)
    };
    let evidence = api_screen(&s, peer, admitted.standing, admitted.logged, hash, kind).await?;
    Ok(Json(s.submit_as_trader(Command::AccessMultiOrder { request: req, evidence }).await?))
}

/// Whether `markets` can be the legs of a multi-leg order and `account` holds a position in every one: the
/// only order that takes the screening reserve's slot.
pub(super) fn holds_every_leg(engine: &Engine, account: AccountId, markets: &[MarketId]) -> bool {
    markets.len() >= MIN_MULTI_LEGS && markets.iter().all(|&market| holds_position(engine, account, market))
}
