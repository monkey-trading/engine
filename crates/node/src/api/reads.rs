//! `GET /v1/markets`: every market but a binary option's strike with its live state, from `V60` when its
//! weekend margin applies, and from `V112` any pre-open window it is in.
//!
//! Each market's entry carries the fields of the market's listing, `MarketSpec`, at the entry's top level. One of
//! those fields is `min_level_distance_bps`, the minimum distance, in basis points, by which a take profit or stop
//! loss must lie beyond its reference price. The answer leaves the field out while it is unset. In protocol version
//! `V79` and later, the engine rejects a listing without the field, unless the market is an option series or a
//! binary option's strike. A listing in an earlier version may include the field too.

use axum::Json;
use axum::extract::State;
use engine_core::Fixed;
use engine_core::market::MarketSpec;
use engine_core::pre_open::PreOpen;
use engine_core::weekend::WeekendWindow;
use serde::Serialize;

use crate::api::pricing::{Pricing, pricing};
use crate::api::{ApiResult, ApiState};

#[derive(Serialize)]
pub(super) struct MarketView {
    #[serde(flatten)]
    spec: MarketSpec,
    open: bool,
    /// Whether the market takes no new risk: its own flag, or every market's.
    reduce_only: bool,
    mark: Option<Fixed>,
    /// The FX index a market quoted in another currency than USD is valued at.
    fx_mark: Option<Fixed>,
    stress_level: usize,
    /// From `V60`, for a market with a weekend margin, when it next applies: to new risk in any
    /// market and to withdrawals from `from`, and to every holder when the weekend gap starts at
    /// `close`, until the reopen. Absent before `V60` activates.
    #[serde(skip_serializing_if = "Option::is_none")]
    weekend_margin: Option<WeekendWindow>,
    /// From `V112`, the pre-open window the market is in: it reads as shut, takes orders, cancels and level
    /// changes, and fills nothing until its reopening, the first stamp from `until` at which it is in its
    /// session and has a price. Absent while it is in none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pre_open: Option<PreOpen>,
    /// How the market is priced at the engine's last stamp: why it has no price, if it has none.
    pricing: Pricing,
}

/// Every market with its live state.
/// Error cases:
/// - the sequencer has stopped
pub(super) async fn markets(State(s): State<ApiState>) -> ApiResult<Vec<MarketView>> {
    let venues = s.status.feeds.venues();
    let views = s
        .read(move |e| {
            e.markets()
                .values()
                // A binary strike has its own read, `GET /v1/binaries`.
                .filter(|m| m.spec.binary.is_none())
                .map(|m| MarketView {
                    spec: m.spec.clone(),
                    open: m.open,
                    reduce_only: e.is_reduce_only(m),
                    mark: m.mark,
                    fx_mark: m.fx_mark,
                    stress_level: m.stress.level,
                    weekend_margin: m.weekend_window(),
                    pre_open: m.pre_open,
                    pricing: pricing(m, e.now(), &venues),
                })
                .collect()
        })
        .await?;
    Ok(Json(views))
}
