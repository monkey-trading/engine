//! The guaranteed-stop events and refusals the public-log tests cover.

use engine_core::Fixed;
use engine_core::event::{Event, GuaranteedStopCapScope, GuaranteedStopFill, Reject};
use engine_core::types::{AccountId, MarketId};

/// Each refusal of a guaranteed stop.
pub(super) fn rejects(amount: Fixed) -> [Reject; 5] {
    [
        Reject::GuaranteedStopUnavailable { reason: "no spec".into() },
        Reject::GuaranteedStopTooClose { level: amount, min_distance_bps: 100, reference: amount },
        Reject::GuaranteedStopTooFar { level: amount, max_distance_bps: 300, reference: amount },
        Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Total },
        Reject::KnockOutUnavailable { reason: "a sell names no level".into() },
    ]
}

/// A guaranteed stop's fill, every figure `amount`.
pub(super) fn filled(account: AccountId, market: MarketId, amount: Fixed) -> Event {
    Event::GuaranteedStopFilled(GuaranteedStopFill {
        account,
        market,
        level: amount,
        closing_price: amount,
        shortfall: amount,
        premium: amount,
        order_id: 9,
    })
}
