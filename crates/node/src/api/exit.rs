//! Every proof an account exits the vault with, against the state root of the exit's checkpoint.

use axum::Json;
use axum::extract::{Path, State};
use engine_core::merkle::ExitProof;
use engine_core::types::AccountId;
use tokio::sync::oneshot;
use tracing::Span;
use tracing::field::display;

use crate::api::{ApiError, ApiResult, ApiState};
use crate::sequencer::Request;

/// The exit terms and the account's balance and positions, approvals, queued requests,
/// distribution, and pending deposits, each with its proof against the state root of the exit's
/// checkpoint, the one the vault's `exitSeq` names once the exit has started and before it the latest past its window. The vault's exit checks them against the root it froze, the latest checkpoint past its challenge
/// window when the exit started, so they serve once the vault's `exitSeq` is the proof's `seq`; `engine
/// exit-proof` builds the same, at any checkpoint, from the public log.
/// Error cases:
/// - the address is malformed
/// - no checkpoint under protocol `V38` exists yet, or the server holds no state at the exit's checkpoint
/// - the sequencer has stopped
pub(super) async fn exit(State(s): State<ApiState>, Path(address): Path<String>) -> ApiResult<ExitProof> {
    let id: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(id));
    let (reply, rx) = oneshot::channel();
    s.tx.send(Request::ExitProof { account: id, reply }).await.map_err(|_| ApiError::Unavailable)?;
    rx.await.map_err(|_| ApiError::Unavailable)?.map(Json).ok_or(ApiError::NotFound)
}
