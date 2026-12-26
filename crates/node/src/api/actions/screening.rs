//! A signed request's screening: a kept decision for its account and client address, or the source's answer
//! within a screening slot.

use std::net::SocketAddr;
use std::time::Duration;

use axum::Extension;
use axum::extract::ConnectInfo;
use engine_core::access::{AccessEvidence, SourceFailure};
use engine_core::eip712;

use super::{SlotFor, signature_domain};
use crate::access::{AccessClient, Claim, ScreeningRequest, ScreeningSlot, SlotRefusal};
use crate::api::{ApiError, ApiState};

/// The wait an account or client over its share of the screening slots is told to retry after: a
/// slot is given back as soon as the source answers.
const SHARE_RETRY: Duration = Duration::from_secs(1);

/// `screen_request`'s evidence alone.
/// Error cases:
/// - as `screen_request`
pub(in crate::api) async fn api_screen(
    state: &ApiState,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    account: engine_core::types::AccountId,
    request_hash: eip712::B256,
    slot: SlotFor,
) -> Result<AccessEvidence, ApiError> {
    Ok(screen_request(state, peer, account, request_hash, slot).await?.0)
}

/// The evidence for `account`'s request from the client address, and whether a kept decision gave it with no call
/// to the source: the socket peer, or the one a trusted
/// proxy's PROXY protocol header names (`ConnectInfo`), never a user-supplied forwarding header. From
/// `V85` a fresh decision kept for the account and address is attached at once; on a miss the request
/// holds a screening slot of the kind `slot` gives while the source answers, and the answer is kept for
/// the pair's next requests if it verifies. Before `V85` every request is screened on a decision
/// naming its digest, `request_hash`, and none is kept.
///
/// TODO: the host controls the network, so a malicious host can present any address as the peer, or
/// as the configured proxy and name any client in its header; a relay or NAT on the host can present
/// an allowed address for any client. The console's edge geo-block and the proxy do not change
/// that. Bind geography to something the host cannot rewrite, such as a signed assertion from an
/// independent edge, before relying on the API's jurisdiction screening.
pub(super) async fn screen_request(
    state: &ApiState,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    account: engine_core::types::AccountId,
    request_hash: eip712::B256,
    slot: SlotFor,
) -> Result<(AccessEvidence, bool), ApiError> {
    let Some(Extension(ConnectInfo(peer))) = peer else {
        return Ok((AccessEvidence::Failed { reason: SourceFailure::MissingPeer }, false));
    };
    let Some(client) = state.access.as_deref() else {
        return Ok((AccessEvidence::Failed { reason: SourceFailure::NotConfigured }, false));
    };
    let peer = peer.ip();
    let reuse = reuses_decisions(state, client).await?;
    if reuse && let Some(screening) = client.api_decisions.hit(account, peer, state.clock.now_ms()) {
        return Ok((AccessEvidence::Screened(screening), true));
    }
    let claim = Claim { account, client: Some(peer), request: request_hash, kind: slot.kind(state).await? };
    let _slot = take_slot(client, claim)?;
    let query =
        ScreeningRequest { request_hash: (!reuse).then_some(request_hash), ..ScreeningRequest::client(account, peer) };
    let evidence = client.screen(&query).await;
    if reuse && let AccessEvidence::Screened(screening) = &evidence {
        let domain = signature_domain(state);
        client.api_decisions.store(account, peer, screening, &domain, state.clock.now_ms(), true);
    }
    Ok((evidence, false))
}

/// Whether the log is at `V85` or later, so a request's decision covers its account and is kept: read
/// from the API's engine copy until it first says so, as it does from then on.
/// Error cases:
/// - the sequencer has stopped
async fn reuses_decisions(state: &ApiState, client: &AccessClient) -> Result<bool, ApiError> {
    if client.api_decisions.reusing() {
        return Ok(true);
    }
    let reuse = state.read(|engine| !engine.protocol_version().binds_screening_to_request()).await?;
    if reuse {
        client.api_decisions.reuse();
    }
    Ok(reuse)
}

/// A screening slot for `claim`, or the answer its refusal gets: a copy of a request still being
/// screened conflicts with it, an account or client over its share is told to slow down, and a request
/// that finds every slot it may take held is told to retry.
/// Error cases:
/// - a copy of the request holds a slot: `Conflict`
/// - the request's account or client holds its share: `RateLimited`
/// - declarations hold their half, or every slot the request may take is held: `NotReady`
pub(super) fn take_slot(client: &AccessClient, claim: Claim) -> Result<ScreeningSlot<'_>, ApiError> {
    client.api_slots.take(claim).map_err(|refusal| match refusal {
        SlotRefusal::Duplicate => ApiError::Conflict("the same request is already being screened"),
        SlotRefusal::Share => ApiError::RateLimited(SHARE_RETRY),
        SlotRefusal::Declarations => ApiError::NotReady("declaration screening is at capacity"),
        SlotRefusal::Full => ApiError::NotReady("screening is at capacity"),
    })
}
