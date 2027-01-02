//! The reasons a rejection is counted under: a typed rejection's kind, and a rejected price command's reason.

use engine_core::event::Reject;

/// Every `kind` a typed rejection reason can have; see `reject_kind`.
pub(super) const REJECT_KINDS: [&str; 63] = [
    "access",
    "payout_unavailable",
    "unknown_market",
    "unknown_order",
    "invalid_order",
    "market_closed",
    "reduce_only",
    "no_price",
    "no_fx_price",
    "slippage",
    "insufficient_margin",
    "weekend_margin",
    "insufficient_funds",
    "below_minimum_withdrawal",
    "house_capacity",
    "close_spread_ceiling",
    "too_many_orders",
    "tier_order_limit",
    "invalid_amount",
    "duplicate_reference",
    "custody_receipt_required",
    "missing_signature",
    "invalid_signature",
    "invalid_nonce",
    "expired",
    "expiry_too_far",
    "staking_not_initialised",
    "insufficient_stake",
    "slash_unsupported",
    "carried_frontier",
    "invalid_session_key",
    "session_key_revoked",
    "session_key_expired",
    "session_key_scope",
    "session_key_unsupported",
    "too_many_session_keys",
    "batch_unsupported",
    "level_too_close",
    "levels_unsupported",
    "trails_unsupported",
    "trail_out_of_range",
    "too_many_trails",
    "oco_unsupported",
    "sub_accounts_unavailable",
    "sub_account_refused",
    "not_credited",
    "too_many_sub_accounts",
    "sub_account_index",
    "transfer_target",
    "below_minimum_transfer",
    "notes_refused",
    "guaranteed_stop_unavailable",
    "guaranteed_stop_too_close",
    "guaranteed_stop_too_far",
    "guaranteed_stop_cap",
    "knock_out_unavailable",
    "binary_unavailable",
    "rate_limited",
    "setup_budget",
    "not_declared",
    "unknown_payout",
    "reissue_stale",
    "authorization_usable",
];

/// A price rejection's reason, read from the engine's text. Tests sequence each rejection through
/// the engine, so a changed text fails them rather than falling into `other`.
pub(super) fn prices_reject_reason(reason: &str) -> &'static str {
    if reason == "unknown market" {
        "unknown_market"
    } else if reason.starts_with("malformed quote") {
        "malformed_quote"
    } else if reason.ends_with("ahead of the sequenced time") {
        "quote_ahead"
    } else if reason.ends_with("outside one open session") {
        "market_closed"
    } else if reason.ends_with("which the market does not take") {
        "contract_not_taken"
    } else if reason.ends_with("a source the market's listing does not name")
        || reason.ends_with("which the market's listing does not map to it")
    {
        "source_not_listed"
    } else {
        "other"
    }
}

/// A rejection reason's `kind` in the public log.
pub(super) fn reject_kind(reason: &Reject) -> &'static str {
    match reason {
        Reject::Access { .. } => "access",
        Reject::PayoutUnavailable => "payout_unavailable",
        Reject::UnknownMarket => "unknown_market",
        Reject::UnknownOrder => "unknown_order",
        Reject::InvalidOrder { .. } => "invalid_order",
        Reject::MarketClosed => "market_closed",
        Reject::ReduceOnly => "reduce_only",
        Reject::NoPrice { .. } => "no_price",
        Reject::NoFxPrice { .. } => "no_fx_price",
        Reject::Slippage { .. } => "slippage",
        Reject::InsufficientMargin { .. } => "insufficient_margin",
        Reject::WeekendMargin { .. } => "weekend_margin",
        Reject::InsufficientFunds { .. } => "insufficient_funds",
        Reject::BelowMinimumWithdrawal { .. } => "below_minimum_withdrawal",
        Reject::HouseCapacity => "house_capacity",
        Reject::CloseSpreadCeiling { .. } => "close_spread_ceiling",
        Reject::TooManyOrders { .. } => "too_many_orders",
        Reject::TierOrderLimit { .. } => "tier_order_limit",
        Reject::InvalidAmount => "invalid_amount",
        Reject::InvalidSessionKey => "invalid_session_key",
        Reject::SessionKeyRevoked => "session_key_revoked",
        Reject::SessionKeyExpired { .. } => "session_key_expired",
        Reject::SessionKeyScope => "session_key_scope",
        Reject::SessionKeyUnsupported => "session_key_unsupported",
        Reject::TooManySessionKeys { .. } => "too_many_session_keys",
        Reject::BatchUnsupported => "batch_unsupported",
        Reject::DuplicateReference => "duplicate_reference",
        Reject::CustodyReceiptRequired => "custody_receipt_required",
        Reject::MissingSignature => "missing_signature",
        Reject::InvalidSignature => "invalid_signature",
        Reject::InvalidNonce { .. } => "invalid_nonce",
        Reject::Expired { .. } => "expired",
        Reject::ExpiryTooFar { .. } => "expiry_too_far",
        Reject::StakingNotInitialised => "staking_not_initialised",
        Reject::InsufficientStake => "insufficient_stake",
        Reject::SlashUnsupported => "slash_unsupported",
        Reject::CarriedFrontier { .. } => "carried_frontier",
        Reject::LevelTooClose { .. } => "level_too_close",
        Reject::LevelsUnsupported => "levels_unsupported",
        Reject::TrailsUnsupported => "trails_unsupported",
        Reject::TrailOutOfRange { .. } => "trail_out_of_range",
        Reject::TooManyTrails { .. } => "too_many_trails",
        Reject::OcoUnsupported => "oco_unsupported",
        Reject::SubAccountsUnavailable => "sub_accounts_unavailable",
        Reject::SubAccountRefused => "sub_account_refused",
        Reject::NotCredited => "not_credited",
        Reject::TooManySubAccounts { .. } => "too_many_sub_accounts",
        Reject::SubAccountIndex { .. } => "sub_account_index",
        Reject::TransferTarget => "transfer_target",
        Reject::BelowMinimumTransfer { .. } => "below_minimum_transfer",
        Reject::NotesRefused { .. } => "notes_refused",
        Reject::GuaranteedStopUnavailable { .. } => "guaranteed_stop_unavailable",
        Reject::GuaranteedStopTooClose { .. } => "guaranteed_stop_too_close",
        Reject::GuaranteedStopTooFar { .. } => "guaranteed_stop_too_far",
        Reject::GuaranteedStopCap { .. } => "guaranteed_stop_cap",
        Reject::KnockOutUnavailable { .. } => "knock_out_unavailable",
        Reject::BinaryUnavailable { .. } => "binary_unavailable",
        Reject::RateLimited { .. } => "rate_limited",
        Reject::SetupBudget => "setup_budget",
        Reject::NotDeclared => "not_declared",
        Reject::UnknownPayout => "unknown_payout",
        Reject::ReissueStale { .. } => "reissue_stale",
        Reject::AuthorizationUsable { .. } => "authorization_usable",
    }
}
