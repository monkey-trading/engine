//! A frozen node's API (`run --frozen`): every client request, a POST or DELETE but the operator's admin route
//! and a standby's vouch, is refused with 503, so nothing a client sends changes the old log before a new log
//! carries its state, nor the new log before it opens to the public. Reads and the stream answer as before,
//! and the node goes on stamping prices, mirroring the chain and posting checkpoints.
//!
//! A node whose signer a strike retired refuses the same requests from the moment its checkpoint worker reads the
//! strike (`limits::StrikeFreeze`): the next signer resumes from the vault's checkpoint before it, dropping what this
//! node sequences since, so a request it took would be lost.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::limits::ApiLimits;

/// The refusal's message.
pub(crate) const FROZEN: &str = "the node is frozen for a move to a new vault and takes no client request";
/// The refusal's message once a strike has retired the node's signer.
pub(crate) const STRUCK: &str = "the vault struck this node's checkpoints and retired its signer: it takes no client \
     request, and trading resumes under the next signer";
/// The POST routes a frozen node still takes: the operator's, and a standby's.
const OPEN: [&str; 2] = ["/v1/admin", "/v1/standby/vouch"];

/// Refuses a client request while the node is frozen.
pub(super) async fn refuse_when_frozen(State(limits): State<Arc<ApiLimits>>, req: Request, next: Next) -> Response {
    let client_request = matches!(*req.method(), Method::POST | Method::DELETE) && !OPEN.contains(&req.uri().path());
    if client_request && (limits.frozen || limits.struck.is_set()) {
        let error = if limits.frozen { FROZEN } else { STRUCK };
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": error }))).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests;
