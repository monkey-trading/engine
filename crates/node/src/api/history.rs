//! `GET /v1/accounts/{address}/history`: an account's events from the history index, newest first,
//! a page at a time. History is public, like the log it is derived from. A bear knock-out's fills are shown as the
//! trader made them (`trader_view`), and each binary row names its strike's question (`questions`).

use axum::Json;
use axum::extract::{Path, Query, State};
use std::collections::BTreeMap;

use engine_core::event::Event;
use engine_core::types::{AccountId, MarketId};
use serde::Deserialize;
use tracing::field::display;
use tracing::{Span, error};

use crate::api::trader_view::{Bears, directional};
use crate::api::{ApiError, ApiResult, ApiState};
use crate::history::{KINDS, Page, PageQuery};
use crate::log::Offset;

/// Events per page when the request sets no limit.
const DEFAULT_LIMIT: usize = 50;
/// Most events per page, which bounds what one request reads.
const MAX_LIMIT: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryParams {
    /// Only events of this kind: an event `type`.
    kind: Option<String>,
    /// Only events before this cursor: the previous page's `next`.
    before: Option<Offset>,
    /// Only events after this cursor.
    after: Option<Offset>,
    /// Most events in the page: 1 to `MAX_LIMIT`, `DEFAULT_LIMIT` when absent.
    limit: Option<usize>,
}

/// One page of an account's events, newest first, strictly between the cursors `after` and
/// `before`.
/// Error cases:
/// - the address is malformed, the kind unknown, or the limit outside 1 to `MAX_LIMIT`
/// - the index has not yet taken every command the log held at startup
/// - the index cannot be read
pub async fn history(
    State(s): State<ApiState>,
    Path(address): Path<String>,
    Query(params): Query<HistoryParams>,
) -> ApiResult<serde_json::Value> {
    let account: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(account));
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::BadRequest(format!("limit must be from 1 to {MAX_LIMIT}")));
    }
    if let Some(kind) = &params.kind
        && !KINDS.contains(&kind.as_str())
    {
        return Err(ApiError::BadRequest(format!("unknown kind {kind:?}; expected one of {}", KINDS.join(", "))));
    }
    let query = PageQuery { account, kind: params.kind, before: params.before, after: params.after, limit };
    let page = s.history.page(query).await.map_err(|e| {
        error!(alert = "history_unreadable", "{e:#}");
        ApiError::Internal
    })?;
    let mut page = page.ok_or(ApiError::CatchingUp)?;
    // The index holds the engine's events; a bear knock-out's fills are shown as the trader made them.
    if page.events.iter().any(|row| directional(&row.event)) {
        let bears = s.read(Bears::of).await?;
        page.events.iter_mut().for_each(|row| bears.turn(&mut row.event));
    }
    let mut body = serde_json::to_value(&page).map_err(|e| {
        error!("a history page does not serialize: {e}");
        ApiError::Internal
    })?;
    questions(&s, &page, &mut body).await?;
    Ok(Json(body))
}

/// Gives each `binary_filled` and `binary_payout` row of `body`, `page` as JSON, a `question`: the strike's terms as
/// its `binary_listed` logged them, and the underlying's symbol from the engine's markets, `null` where the node
/// holds no terms for the strike.
/// Error cases:
/// - the API's engine copy cannot be read
async fn questions(s: &ApiState, page: &Page, body: &mut serde_json::Value) -> Result<(), ApiError> {
    let binary = |event: &Event| match event {
        Event::BinaryFilled(fill) => Some(fill.market),
        Event::BinaryPayout(payout) => Some(payout.market),
        _ => None,
    };
    let found: Vec<_> = page.events.iter().map(|row| binary(&row.event).map(|m| s.history.terms()?.get(m))).collect();
    let underlyings: Vec<MarketId> = found.iter().flatten().flatten().map(|question| question.underlying).collect();
    if underlyings.is_empty() && found.iter().all(Option::is_none) {
        return Ok(());
    }
    let symbols = s
        .read(move |engine| {
            underlyings
                .into_iter()
                .filter_map(|id| Some((id, engine.markets().get(&id)?.spec.symbol.clone())))
                .collect::<BTreeMap<_, _>>()
        })
        .await?;
    let Some(rows) = body.get_mut("events").and_then(serde_json::Value::as_array_mut) else { return Ok(()) };
    for (row, found) in rows.iter_mut().zip(found) {
        let (Some(found), Some(row)) = (found, row.as_object_mut()) else { continue };
        let question = found.map(|question| {
            let symbol = symbols.get(&question.underlying).cloned();
            let mut question = serde_json::to_value(&question).expect("a question is plain data");
            question["underlying_symbol"] = symbol.into();
            question
        });
        row.insert("question".to_owned(), question.unwrap_or(serde_json::Value::Null));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
