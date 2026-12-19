//! The multi-leg order a client signs and posts, from `V101`.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::auth::RequestAuth;
use crate::types::{AccountId, MarketId, Side};

/// The fewest legs a multi-leg order has: one is a plain order.
pub const MIN_MULTI_LEGS: usize = 2;
/// The most legs a multi-leg order has.
pub const MAX_MULTI_LEGS: usize = 10;

/// One leg of a multi-leg order: a market order in its own market, with the price the client saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MultiLeg {
    pub market: MarketId,
    pub side: Side,
    pub qty: Fixed,
    /// The quote guard's reference, as `OrderKind::Market::quoted` is for a single order.
    pub quoted: Fixed,
}

/// A client's multi-leg order, as it signs and posts it, from `V101`: `MIN_MULTI_LEGS` to `MAX_MULTI_LEGS`
/// market orders, each in a market of its own, that all fill or none does. The legs run in list order on one
/// nonce and one sequenced time, each priced and counted as an order of its own; house capacity is checked leg
/// by leg, and the account's margin once, on what all the legs leave it at. A refused leg, or the margin,
/// refuses the whole order (`MultiOrderRejected`), whose legs are numbered by their list index.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MultiOrderRequest {
    pub account: AccountId,
    pub legs: Vec<MultiLeg>,
    /// Every leg only reduces: each is capped at what the account holds in its market.
    #[serde(default)]
    pub reduce_only: bool,
    /// The client's slippage bound for every leg; each market's own bound caps it.
    #[serde(default)]
    pub max_slippage_bps: Option<i64>,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}
