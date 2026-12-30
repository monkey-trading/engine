//! `POST /v1/sub-accounts` and `POST /v1/transfers`, from `V94`: an owner opens a sub-account and moves cash
//! between its accounts, each request signed by the owner's wallet key and screened as the owner
//! (`engine_core::sub_accounts`).

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, State};
use axum::{Extension, Json};
use engine_core::command::Command;
use engine_core::eip712::{Eip712Domain, open_sub_account_hash, transfer_hash};
use engine_core::event::Event;
use engine_core::request_limits::RequestKind;
use engine_core::sub_accounts::{OpenSubAccountRequest, TransferRequest};
use tracing::debug;

use crate::access::SlotKind;
use crate::api::actions::{SlotFor, api_screen, signature_domain};
use crate::api::state::Admitted;
use crate::api::{ApiError, ApiResult, ApiState};

/// Opens the owner's next sub-account, on the owner's wallet signature and screening.
/// Error cases:
/// - no sub-account factory is recorded
/// - the request is not signed by the account's own key, or names a sub-account, which cannot open one
/// - the account was never credited, or screening capacity or the sequencer is unavailable
pub(super) async fn open_sub_account(
    State(s): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(request): Json<OpenSubAccountRequest>,
) -> ApiResult<Vec<Event>> {
    available(&s).await?;
    let (owner, index) = (request.account, request.index);
    let hash = move |domain: &Eip712Domain, nonce: u64, expires_at: i64| {
        open_sub_account_hash(domain, owner, index, nonce, expires_at)
    };
    let Admitted { standing, logged, .. } = s
        .admit_screened(owner, Some(request.auth.clone()), (RequestKind::OpenSubAccount, false), |domain, auth| {
            hash(domain, auth.nonce, auth.expires_at)
        })
        .await?;
    // In protocol version `V123` and later, the engine rejects a sub-account's request to open a sub-account, and logs
    // the rejection.
    if !logged && standing != owner {
        debug!("request refused: a sub-account cannot open one");
        return Err(ApiError::Forbidden("a sub-account cannot open sub-accounts"));
    }
    let request_hash = hash(&signature_domain(&s), request.auth.nonce, request.auth.expires_at);
    let evidence = api_screen(&s, peer, standing, logged, request_hash, SlotFor::Kind(SlotKind::Opening)).await?;
    Ok(Json(s.submit_as_trader(Command::AccessOpenSubAccount { request, evidence }).await?))
}

/// Moves cash between two of the owner's accounts, on the owner's wallet signature and screening; the
/// engine moves at most what the source could withdraw.
/// Error cases:
/// - no sub-account factory is recorded
/// - the request is not signed by the source's owner's wallet key
/// - the destination is the source, or no account of the source's owner
/// - screening capacity or the sequencer is unavailable
pub(super) async fn transfer(
    State(s): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(request): Json<TransferRequest>,
) -> ApiResult<Vec<Event>> {
    available(&s).await?;
    let (from, to, amount) = (request.account, request.to, request.amount);
    let hash = move |domain: &Eip712Domain, nonce: u64, expires_at: i64| {
        transfer_hash(domain, from, to, amount, nonce, expires_at)
    };
    let Admitted { standing, logged, .. } = s
        .admit_screened(from, Some(request.auth.clone()), (RequestKind::Transfer, false), |domain, auth| {
            hash(domain, auth.nonce, auth.expires_at)
        })
        .await?;
    // In protocol version `V123` and later, the engine rejects a transfer to the source account itself or to an account
    // of another owner, and logs the rejection.
    if !logged && (to == from || s.query(move |e| e.standing_account(to)).await? != standing) {
        debug!(%to, "request refused: the destination is not another account of the source's owner");
        return Err(ApiError::BadRequest("a transfer moves cash between two accounts of one owner".into()));
    }
    let request_hash = hash(&signature_domain(&s), request.auth.nonce, request.auth.expires_at);
    // Cash into an account holding positions moves it away from its close-out level.
    let kind = SlotFor::reducing(move |e| e.accounts().get(&to).is_some_and(|held| !held.positions.is_empty()));
    let evidence = api_screen(&s, peer, standing, logged, request_hash, kind).await?;
    Ok(Json(s.submit_as_trader(Command::AccessTransferFunds { request, evidence }).await?))
}

/// Rejects a request while the log records no sub-account factory, so that no request reaches the log only to be
/// rejected. In protocol version `V123` and later, the request goes on, and the engine rejects it in the log
/// (`engine_core::request_limits`).
/// Error cases:
/// - no factory is recorded, in protocol versions up to `V122`: `NotImplemented`
/// - the sequencer has stopped
async fn available(s: &ApiState) -> Result<(), ApiError> {
    let logged = |e: &engine_core::Engine| e.protocol_version() >= engine_core::request_limits::LOGGED_REFUSALS;
    if s.query(move |e| e.sub_account_factory().is_some() || logged(e)).await? {
        return Ok(());
    }
    debug!("request refused: no sub-account factory is recorded");
    Err(ApiError::NotImplemented("sub-accounts are not available"))
}
