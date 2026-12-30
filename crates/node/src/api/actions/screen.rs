//! Finds a request's screening evidence. The evidence is a decision stored for its account and client, or the source's
//! answer while the request holds a screening slot.

use std::net::SocketAddr;
use std::time::Duration;

use axum::Extension;
use axum::extract::ConnectInfo;
use engine_core::access::{AccessEvidence, SourceFailure};
use engine_core::eip712;
use tracing::debug;

use super::{SlotFor, signature_domain};
use crate::access::{AccessClient, Claim, ScreeningRequest, ScreeningSlot, SlotRefusal};
use crate::api::{ApiError, ApiState};

/// The wait an account or client over its share of the screening slots is told to retry after: a
/// slot is given back as soon as the source answers.
const SHARE_RETRY: Duration = Duration::from_secs(1);

/// The evidence for `account`'s request from the client address: the socket peer, or the one a trusted
/// proxy's PROXY protocol header names (`ConnectInfo`), never a user-supplied forwarding header. From
/// `V85` a fresh decision kept for the account and address is attached at once; on a miss the request
/// holds a screening slot of the kind `slot` gives while the source answers, and the answer is kept for
/// the pair's next requests if it verifies. Before `V85` every request is screened on a decision
/// naming its digest, `request_hash`, and none is kept.
///
/// In protocol version `V123` and later, which `logged` reports, a request that finds no slot it may take carries
/// `SourceFailure::Capacity`. The engine then logs its refusal. A copy of a request that is still being screened is
/// still rejected here.
///
/// TODO: the host controls the network, so a malicious host can present any address as the peer, or
/// as the configured proxy and name any client in its header; a relay or NAT on the host can present
/// an allowed address for any client. The console's edge geo-block and the proxy do not change
/// that. Bind geography to something the host cannot rewrite, such as a signed assertion from an
/// independent edge, before relying on the API's jurisdiction screening.
pub(in crate::api) async fn api_screen(
    state: &ApiState,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    account: engine_core::types::AccountId,
    logged: bool,
    request_hash: eip712::B256,
    slot: SlotFor,
) -> Result<AccessEvidence, ApiError> {
    let Some(Extension(ConnectInfo(peer))) = peer else {
        return Ok(AccessEvidence::Failed { reason: SourceFailure::MissingPeer });
    };
    let Some(client) = state.access.as_deref() else {
        return Ok(AccessEvidence::Failed { reason: SourceFailure::NotConfigured });
    };
    let peer = peer.ip();
    let reuse = reuses_decisions(state, client).await?;
    if reuse && let Some(screening) = client.api_decisions.hit(account, peer, state.clock.now_ms()) {
        return Ok(AccessEvidence::Screened(screening));
    }
    let claim = Claim { account, client: Some(peer), request: request_hash, kind: slot.kind(state).await? };
    let _slot = match client.api_slots.take(claim) {
        Ok(slot) => slot,
        Err(refusal) if logged && refusal != SlotRefusal::Duplicate => {
            debug!(?refusal, "no screening slot: the engine refuses the request in the log");
            return Ok(AccessEvidence::Failed { reason: SourceFailure::Capacity });
        }
        Err(refusal) => return Err(slot_refusal(refusal)),
    };
    let query =
        ScreeningRequest { request_hash: (!reuse).then_some(request_hash), ..ScreeningRequest::client(account, peer) };
    let evidence = client.screen(&query).await;
    if reuse && let AccessEvidence::Screened(screening) = &evidence {
        let domain = signature_domain(state);
        client.api_decisions.store(account, peer, screening, &domain, state.clock.now_ms(), true);
    }
    Ok(evidence)
}

/// Returns whether the log runs protocol version `V85` or later, in which a request's decision covers its account and
/// is stored. It reads the API's engine copy until the copy first says so, and then answers yes without reading.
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

/// Takes a screening slot for `claim`, or returns the answer to its refusal. A copy of the claim's request that is
/// still being screened conflicts with the claim. An account or client over its share is told to slow down. A request
/// that finds every slot it may take held is told to retry.
/// Error cases:
/// - a copy of the request holds a slot: `Conflict`
/// - the request's account or client holds its share: `RateLimited`
/// - declarations hold their half, or every slot the request may take is held: `NotReady`
pub(super) fn take_slot(client: &AccessClient, claim: Claim) -> Result<ScreeningSlot<'_>, ApiError> {
    client.api_slots.take(claim).map_err(slot_refusal)
}

/// Returns the answer to a screening slot's `refusal`.
fn slot_refusal(refusal: SlotRefusal) -> ApiError {
    match refusal {
        SlotRefusal::Duplicate => ApiError::Conflict("the same request is already being screened"),
        SlotRefusal::Share => ApiError::RateLimited(SHARE_RETRY),
        SlotRefusal::Declarations => ApiError::NotReady("declaration screening is at capacity"),
        SlotRefusal::Full => ApiError::NotReady("screening is at capacity"),
    }
}
