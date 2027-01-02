//! An account's signed request for a fresh authorization of an approval whose last one expired
//! unclaimed.
//!
//! In protocol version `V128` and later, the engine decides each request, and the log holds it
//! (`engine_core::request_limits::reissue`). The API asks the sequencer what it finds for the request first
//! (`Request::ReissueView`). A request that the engine rejects before screening, or one over the account's request
//! bucket, is logged as a compact record. Any other request is screened and logged in full. The API answers each
//! logged request with the outcome that the engine logs. It leaves these requests unlogged:
//! - a request whose signature is not the account's;
//! - a request for an approval that the vault has already paid, which the vault's used nonces prove;
//! - a copy of a request that the log queued, for an approval the node has not signed since, which is answered as
//!   queued;
//! - a copy of a request that is still being screened, which is answered with 409;
//! - a compact record past the refusal allowance;
//! - a request that the node cannot act on, without a checkpoint gate or once the sequencer has stopped, which is
//!   answered with 503.
//!
//! In protocol versions up to `V127`, the sequencer decides each request from the payouts it holds, with nothing
//! logged.

use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, State};
use axum::{Extension, Json};
use engine_core::eip712::{self, Signature};
use engine_core::event::{Event, Reject};
use engine_core::request_limits::ReissueRequest;
use engine_core::types::AccountId;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tracing::{Span, debug, field::display};

use crate::access::SlotKind;
use crate::api::actions::{SlotFor, api_screen, signature_domain};
use crate::api::state::refusal;
use crate::api::{ApiError, ApiResult, ApiState};
use crate::sequencer::{Reissue, ReissueScreening, ReissueView, Request};

/// The signed body: the expiry of the authorization being replaced, and the account's signature.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Body {
    replaces_expires_at: u64,
    signature: Signature,
}

/// Why the sequencer would not queue the account's request to replace the authorization expiring at
/// `replaces` of its approval `nonce`, read from the checkpoint gate's memory as the payouts route reads
/// it: no unpaid approval is loaded under the nonce, the request replaces an authorization other than the
/// latest, or the latest is of the latest signer epoch and unexpired by the API's clock. `None` when it
/// would queue it. This applies in protocol versions up to `V127`.
/// Error cases:
/// - the sequencer has stopped
async fn refusal_before_screening(
    s: &ApiState,
    account: AccountId,
    nonce: u64,
    replaces: u64,
) -> Result<Option<Reissue>, ApiError> {
    let (reply, rx) = oneshot::channel();
    let request = Request::AccountPayouts { account, after: nonce.checked_sub(1), limit: 1, reply };
    s.tx.send(request).await.map_err(|_| ApiError::Unavailable)?;
    let held = rx.await.map_err(|_| ApiError::Unavailable)?;
    let Some(payout) = held.payouts.into_iter().next().filter(|payout| payout.nonce == nonce) else {
        return Ok(Some(Reissue::Unknown));
    };
    let latest = payout.withdrawal.as_ref().and_then(|withdrawal| withdrawal.authorization.as_ref());
    let current = latest.map_or(0, |authorization| authorization.expires_at);
    if replaces != current {
        return Ok(Some(Reissue::Stale { current }));
    }
    let now = u64::try_from(s.clock.now_ms() / 1_000).unwrap_or_default();
    Ok(payout.usable_until.filter(|&expires_at| now < expires_at).map(|expires_at| Reissue::StillValid { expires_at }))
}

/// Queues the approval for signing again once the account proves control of it and, once access is
/// enforced, passes the account and peer screening a new withdrawal gets; the authorization
/// arrives on the stream. The node never reissues on a schedule, so this is the only way an expired
/// authorization is replaced. In protocol version `V128` and later, `logged` decides and logs the request.
/// Error cases:
/// - the address or nonce is invalid, or the signature is not the account's
/// - as `logged`, in protocol version `V128` and later
/// - in protocol versions up to `V127`, the account is over its rate
/// - in protocol versions up to `V127`, once access is enforced, no unpaid approval is loaded under the nonce, the
///   request replaces an authorization other than the latest, or the latest is still usable, each refused before any
///   screening
/// - in protocol versions up to `V127`, screening refuses the account or its peer, or the screening capacity is full
/// - in protocol versions up to `V127`, no unpaid approval is loaded under the nonce, or the request replaces an
///   authorization other than the latest, or the latest is still usable
/// - there is no checkpoint gate and access is not enforced (enforced, a node without one holds no
///   approval to ask for), or the sequencer has stopped
pub(super) async fn reissue(
    State(s): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path((address, nonce)): Path<(String, String)>,
    Json(body): Json<Body>,
) -> ApiResult<Value> {
    let account: AccountId = address.parse().map_err(|error| ApiError::BadRequest(format!("{error}")))?;
    Span::current().record("id", display(account));
    let nonce: u64 = nonce.parse().map_err(|_| ApiError::BadRequest("the payout nonce is not a number".into()))?;
    let hash = eip712::reissue_hash(&signature_domain(&s), account, nonce, body.replaces_expires_at);
    if eip712::recover(&hash, &body.signature) != Some(account) {
        debug!("reissue refused: the signature is not the account's");
        return Err(ApiError::Unauthorized("invalid signature"));
    }
    let request = ReissueRequest { account, nonce, replaces_expires_at: body.replaces_expires_at };
    if let Some(answer) = logged(&s, peer, request, hash).await? {
        return answer;
    }
    s.limits.check_account(account)?;
    let screening = if s.access_enforced() {
        // Screening is paid for, and any key can sign a request, so only a request the sequencer would
        // queue is screened: one for an unpaid approval under the nonce whose latest authorization it
        // replaces and can no longer be used.
        if let Some(outcome) = refusal_before_screening(&s, account, nonce, body.replaces_expires_at).await? {
            debug!(nonce, ?outcome, "reissue refused before screening");
            return answer(&s, outcome);
        }
        Some(ReissueScreening {
            request_hash: hash,
            evidence: api_screen(&s, peer, account, false, hash, SlotFor::Kind(SlotKind::Reducing)).await?,
        })
    } else {
        None
    };
    let (reply, rx) = oneshot::channel();
    let request = Request::ReissueWithdrawal { account, nonce, replaces: body.replaces_expires_at, screening, reply };
    s.tx.send(request).await.map_err(|_| ApiError::Unavailable)?;
    let outcome = rx.await.map_err(|_| ApiError::Unavailable)?;
    debug!(nonce, ?outcome, "reissue request answered");
    answer(&s, outcome)
}

/// Decides and logs `request`, whose signature covers `digest`, in protocol version `V128` and later, and returns its
/// answer. Returns `None` while the log runs a protocol version up to `V127`.
///
/// A request that the engine rejects before screening is logged as a compact record. So is a request over the
/// account's request bucket in the API, whose rate the account's volume tier sets. Any other request is screened and
/// logged in full. A request that finds no screening slot carries a failed screening, which the engine rejects.
/// Error cases:
/// - the sequencer has stopped
/// - a copy of the request is still being screened: `Conflict`
async fn logged(
    s: &ApiState,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    request: ReissueRequest,
    digest: eip712::B256,
) -> Result<Option<ApiResult<Value>>, ApiError> {
    let (reply, rx) = oneshot::channel();
    let view = Request::ReissueView { request, now: s.clock.now_ms(), reply };
    s.tx.send(view).await.map_err(|_| ApiError::Unavailable)?;
    let (reason, refusal_wait_ms, shared_wait_ms) = match rx.await.map_err(|_| ApiError::Unavailable)? {
        ReissueView::Unlogged => return Ok(None),
        ReissueView::Unavailable => return Ok(Some(answer(s, Reissue::Unavailable))),
        ReissueView::Unheld => return Ok(Some(answer(s, Reissue::Unknown))),
        ReissueView::Queued => return Ok(Some(answer(s, Reissue::Queued))),
        ReissueView::Engine { reason, refusal_wait_ms, shared_wait_ms } => (reason, refusal_wait_ms, shared_wait_ms),
    };
    let compact = match reason {
        Some(reason) => {
            debug!(?reason, "reissue refused before screening: logged as a compact record");
            true
        }
        None => {
            let limit = s.request_limit(request.account).await?;
            let over = s.limits.check_account_at(request.account, limit).is_err();
            if over {
                debug!("reissue over the API's bucket: logged as a compact record");
            }
            over
        }
    };
    let evidence = if compact {
        if refusal_wait_ms > 0 {
            debug!(refusal_wait_ms, "reissue refused: past the refusal allowance");
            return Ok(Some(answer(s, Reissue::Past { wait_ms: refusal_wait_ms, shared: shared_wait_ms > 0 })));
        }
        None
    } else {
        let slot = SlotFor::Kind(SlotKind::Reducing);
        Some(api_screen(s, peer, request.account, true, digest, slot).await?)
    };
    let (reply, rx) = oneshot::channel();
    s.tx.send(Request::LogReissue { request, evidence, reply }).await.map_err(|_| ApiError::Unavailable)?;
    let outcome = rx.await.map_err(|_| ApiError::Unavailable)?;
    debug!(nonce = request.nonce, ?outcome, "reissue request answered");
    Ok(Some(answer(s, outcome)))
}

/// The response to a reissue request that the sequencer, or the check before screening, answered `outcome`. The
/// refusal allowance that accounts share can turn a compact record away. Such a record raises
/// `api_refusal_allowance_full`.
/// Error cases:
/// - every outcome but `Queued`, and a logged request that the engine did not queue
fn answer(s: &ApiState, outcome: Reissue) -> ApiResult<Value> {
    let queued = || Ok(Json(json!({ "status": "queued", "resend_after_restart": true })));
    match outcome {
        Reissue::Queued => queued(),
        Reissue::Unknown => Err(ApiError::NotFound),
        Reissue::Stale { current } => Err(stale(current)),
        Reissue::StillValid { expires_at } => Err(usable(expires_at)),
        Reissue::Refused { reason } => Err(ApiError::AccessRefused(reason)),
        Reissue::Unavailable => Err(ApiError::Unavailable),
        Reissue::Past { wait_ms, shared } => {
            if shared {
                s.limits.refusal_allowance_full();
            }
            Err(ApiError::RateLimited(Duration::from_millis(wait_ms)))
        }
        Reissue::Logged(events) => {
            let outcome = events.iter().find_map(|event| match event {
                Event::ReissueQueued { .. } => Some(None),
                Event::ReissueRefused { reason, .. } => Some(Some(reason.as_ref())),
                _ => None,
            });
            match outcome {
                Some(None) => queued(),
                Some(Some(reason)) => Err(logged_refusal(reason)),
                // The horizon guard, which bounds the micro-steps a replay dispute covers, can reject the command.
                None => {
                    debug!(?events, "a logged reissue logged no outcome");
                    Err(ApiError::Unavailable)
                }
            }
        }
    }
}

/// Returns the answer to a reissue request that the engine rejected for `reason`, or for no reason.
fn logged_refusal(reason: Option<&Reject>) -> ApiError {
    match reason {
        Some(Reject::UnknownPayout) => ApiError::NotFound,
        Some(Reject::ReissueStale { current }) => stale(*current),
        Some(Reject::AuthorizationUsable { expires_at }) => usable(*expires_at),
        Some(Reject::Access { reason }) => ApiError::AccessRefused(*reason),
        // A rate limit, or no reason, which the client may send again.
        reason => refusal(reason),
    }
}

/// Returns the answer to a request that replaces an authorization other than the latest, which expires at `current`.
fn stale(current: u64) -> ApiError {
    ApiError::BadRequest(format!("the latest authorization expires at {current}, not the one replaced"))
}

/// Returns the answer to a request whose latest authorization is usable until `expires_at`.
fn usable(expires_at: u64) -> ApiError {
    ApiError::BadRequest(format!("the latest authorization is usable until {expires_at}"))
}

#[cfg(test)]
mod tests;
