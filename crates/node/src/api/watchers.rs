//! This module answers `GET /v1/watchers`. It gives each watcher that `[[watchers]]` lists, with the state that the
//! node's reads of its signed status put it in (`crate::watchers`), and the newest status that passed its checks.

use axum::Json;
use axum::extract::State;

use crate::api::{ApiError, ApiResult, ApiState};
use crate::watchers::WatchersView;

/// Returns every listed watcher's state at the node's current time, and the newest status of each that passed its
/// checks.
/// Error cases:
/// - `[[watchers]]` lists none (404)
pub(super) async fn watchers(State(s): State<ApiState>) -> ApiResult<WatchersView> {
    let feed = s.watchers.as_ref().ok_or(ApiError::NotFound)?;
    Ok(Json(feed.view()))
}
