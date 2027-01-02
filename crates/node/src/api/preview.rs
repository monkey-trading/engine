//! `GET /v1/accounts/{address}/preview`: what a market order of an exact size would do now, from the same
//! pricing and checks a fill runs (`Engine::preview_order`): the price it would fill at, the account's equity
//! and its initial and maintenance requirements after it, and why it would be refused. It is by address and
//! unsigned, as the account read is, and counts against its client's request rate, as every read does.
//!
//! `GET /v1/accounts/{address}/preview/multi` previews a multi-leg order, through `Engine::preview_multi_order`.
//! The answer lists the legs in the sequence that the request gives them, each with its fill. The answer's list stops
//! before the first leg that is rejected, so neither that leg nor any leg after it is listed.
//!
//! No leg is listed when the engine rejects the order as a whole before it prices any leg. The engine does so in
//! these cases:
//!
//! - in protocol versions up to `V100`;
//! - when the order's shape is rejected;
//! - when one of the order's markets is a knock-out market or a binary option's strike, which accept single market
//!   orders only.
//!
//! The answer gives the account's equity and its initial and maintenance requirements once, after all the legs. It
//! also says why the order would be rejected. When the rejection is for one leg, the answer gives that leg's position
//! in the request's list of legs, counting from zero. When the order would be rejected for any reason other than
//! margin, the equity and requirements are the account's current ones.
//!
//! Both endpoints read the engine through `ApiState::read`, usually on the stats worker's copy, and give the seq
//! that they read. When there is no worker, or the worker cannot accept the job, the sequencer runs the preview on
//! its own engine instead.

use axum::Json;
use axum::extract::{Path, Query, State};
use engine_core::command::MAX_MULTI_LEGS;
use engine_core::types::{AccountId, MarketId, Side};
use engine_core::{Fixed, MultiPreview, OrderPreview};
use serde::{Deserialize, Serialize};
use tracing::Span;
use tracing::field::display;

use crate::api::{ApiError, ApiResult, ApiState};

/// Why a binary strike's order has no preview: its prices and what it takes are `GET /v1/binaries`'s.
const BINARY_PREVIEW: &str = "a binary option has no preview: read its prices and capacity at /v1/binaries";

/// The order to preview: a market order of `qty` on `side` in `market`, reduce-only when `reduce_only`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviewParams {
    market: MarketId,
    side: Side,
    qty: Fixed,
    #[serde(default)]
    reduce_only: bool,
    /// For a buy in a knock-out market, the level it would name as its guaranteed stop.
    #[serde(default)]
    level: Option<Fixed>,
}

/// An order's preview, with the order it previews and the seq of the state it read.
#[derive(Serialize)]
pub(super) struct PreviewView {
    /// The last command the engine copy it read had applied; `None` before any.
    seq: Option<u64>,
    account: AccountId,
    market: MarketId,
    side: Side,
    qty: Fixed,
    reduce_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<Fixed>,
    #[serde(flatten)]
    preview: OrderPreview,
}

/// What a market order of `qty` on `side` in `market` would do for the account now, were it sequenced next
/// with nothing moved. Access screening is not part of it, and nor are an order's levels but for a knock-out's: a
/// buy in a knock-out market names its `level`, and the answer holds the terms it would open on (`knock_out`). The
/// side is the trader's in every market (`trader_view`).
/// Error cases:
/// - the address or a parameter is malformed
/// - the market is a binary option's strike
/// - the account has never been credited
/// - the sequencer has stopped
pub(super) async fn preview(
    State(s): State<ApiState>,
    Path(address): Path<String>,
    Query(params): Query<PreviewParams>,
) -> ApiResult<PreviewView> {
    let account: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(account));
    let PreviewParams { market, side, qty, reduce_only, level } = params;
    let read = s
        .read(move |e| {
            if e.markets().get(&market).is_some_and(|m| m.spec.binary.is_some()) {
                return Err(ApiError::BadRequest(BINARY_PREVIEW.into()));
            }
            let preview = e.quoter().preview_at(account, market, side, qty, reduce_only, level);
            Ok(preview.map(|preview| (preview, e.last_seq())))
        })
        .await??;
    let (preview, seq) = read.ok_or(ApiError::NotFound)?;
    Ok(Json(PreviewView { seq, account, market, side, qty, reduce_only, level, preview }))
}

/// The multi-leg order to preview: `legs` as `market:side:qty` joined by commas, in the order's list order,
/// each a market order, all reduce-only when `reduce_only`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MultiPreviewParams {
    legs: String,
    #[serde(default)]
    reduce_only: bool,
}

/// A multi-leg order's preview, with the order it previews and the seq of the state it read.
#[derive(Serialize)]
pub(super) struct MultiPreviewView {
    /// The last command the engine copy it read had applied; `None` before any.
    seq: Option<u64>,
    account: AccountId,
    reduce_only: bool,
    #[serde(flatten)]
    preview: MultiPreview,
}

/// What a multi-leg order of `legs` would do for the account now, were it sequenced next with nothing moved
/// (`Engine::preview_multi_order`). Access screening and each leg's quoted price are not part of it.
/// Error cases:
/// - the address or a parameter is malformed, or a leg is not `market:side:qty`
/// - the order names more than `MAX_MULTI_LEGS` legs
/// - the account has never been credited
/// - the sequencer has stopped
pub(super) async fn preview_multi(
    State(s): State<ApiState>,
    Path(address): Path<String>,
    Query(params): Query<MultiPreviewParams>,
) -> ApiResult<MultiPreviewView> {
    let account: AccountId = address.parse().map_err(|e| ApiError::BadRequest(format!("{e}")))?;
    Span::current().record("id", display(account));
    let MultiPreviewParams { legs, reduce_only } = params;
    let legs = parse_legs(&legs)?;
    let read = s
        .read(move |e| e.preview_multi_order(account, &legs, reduce_only).map(|preview| (preview, e.last_seq())))
        .await?;
    let (preview, seq) = read.ok_or(ApiError::NotFound)?;
    Ok(Json(MultiPreviewView { seq, account, reduce_only, preview }))
}

/// The legs a `legs` parameter names, each `market:side:qty`.
/// Error cases:
/// - more than `MAX_MULTI_LEGS` legs, or a leg that is not three parts, a market id, `buy` or `sell`, and a
///   decimal quantity
fn parse_legs(legs: &str) -> Result<Vec<(MarketId, Side, Fixed)>, ApiError> {
    let bad = |leg: &str| ApiError::BadRequest(format!("a leg is market:side:qty, not {leg:?}"));
    if legs.split(',').count() > MAX_MULTI_LEGS {
        return Err(ApiError::BadRequest("more legs than a multi-leg order has".into()));
    }
    legs.split(',')
        .map(|leg| {
            let mut parts = leg.split(':');
            let (Some(market), Some(side), Some(qty), None) = (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(bad(leg));
            };
            let side = match side {
                "buy" => Side::Buy,
                "sell" => Side::Sell,
                _ => return Err(bad(leg)),
            };
            Ok((market.parse().map_err(|_| bad(leg))?, side, qty.parse().map_err(|_| bad(leg))?))
        })
        .collect()
}
