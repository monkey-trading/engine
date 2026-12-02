//! The client requests a command carries, as clients sign and post them.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::auth::RequestAuth;
use crate::types::{AccountId, MarketId, OrderId};

/// From `V79`, a client's request to set, move or remove the levels of its position in `market`, as
/// it signs and posts it: the position takes exactly the levels named, and one left out is removed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionLevelsRequest {
    pub account: AccountId,
    pub market: MarketId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<Fixed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<Fixed>,
    /// From `V96`, the trailing stop, in bps, the position takes in place of a stop loss.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail_bps: Option<i64>,
    /// From `V97`, whether the stop loss named is guaranteed (`guaranteed_stop`); a stop loss named without
    /// it is an ordinary one. Left out of the encoding, and of the signed struct, while unset.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guaranteed_stop: bool,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}

/// One market a close-all closes, with the price the client saw for the closing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseEntry {
    pub market: MarketId,
    /// The quote guard's reference, as `OrderKind::Market::quoted` is for a single order.
    pub quoted: Fixed,
}

/// A client's request to close its positions in `closes`, as it signs and posts it. Each entry runs
/// as a reduce-only market order of the account's whole position in that market (from `V45` at
/// most `Fixed::MAX_INPUT` units of it), with `quoted` and `max_slippage_bps` as a single market
/// order's, and the entry's list index as its `client_id`, so a rejection names the entry it
/// refused. A refusal of the whole request is a lone rejection with `client_id` 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseAllRequest {
    pub account: AccountId,
    pub closes: Vec<CloseEntry>,
    /// The client's slippage bound for every entry; the market's own bound caps it.
    #[serde(default)]
    pub max_slippage_bps: Option<i64>,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}

/// A client's request to cancel every resting order it holds, as it signs and posts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelAllRequest {
    pub account: AccountId,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}

/// A client's request to cancel a resting order, as it signs and posts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    pub account: AccountId,
    pub order_id: OrderId,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}

/// A client's request to withdraw, as it signs and posts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithdrawalRequest {
    pub account: AccountId,
    pub amount: Fixed,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}

/// From `V95`, a client's request to subscribe cash to the senior notes, or to redeem part or all of its claim,
/// as it signs and posts it (`notes`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotesRequest {
    pub account: AccountId,
    /// The cash a subscription moves, or the claim a redemption takes, in USD.
    pub amount: Fixed,
    /// For a redemption, that it takes the whole claim, whatever `amount` names; a subscription sets none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
    /// The account's signature, nonce, and expiry, where the log's rules require them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RequestAuth>,
}
