//! Lists the logged refusals and their reasons that the public-log tests cover.

use engine_core::event::{Event, Reject};
use engine_core::types::AccountId;

/// Returns each reason that only a compact refusal or a payout reissue gives.
pub(super) fn rejects() -> [Reject; 6] {
    [
        Reject::RateLimited { tier: Some(0), per_second: 2 },
        Reject::SetupBudget,
        Reject::NotDeclared,
        Reject::UnknownPayout,
        Reject::ReissueStale { current: 1_792_540_800 },
        Reject::AuthorizationUsable { expires_at: 1_792_540_800 },
    ]
}

/// Returns `account`'s compact refusal of a request on nonce 2, logged for `reason`.
pub(super) fn refused(account: AccountId, reason: Option<Reject>) -> Event {
    Event::RequestRefused { account, signer: account, nonce: 2, reason }
}

/// Returns `account`'s payout reissue requests of its approval under payout nonce 2. One is queued, two are refused
/// for reasons that only a reissue gives, and one is refused with no reason. `rejects` holds every such reason.
pub(super) fn reissues(account: AccountId) -> [Event; 4] {
    let refused = |reason| Event::ReissueRefused { account, nonce: 2, reason: Some(reason) };
    [
        Event::ReissueQueued { account, nonce: 2 },
        refused(Reject::UnknownPayout),
        refused(Reject::ReissueStale { current: 0 }),
        Event::ReissueRefused { account, nonce: 2, reason: None },
    ]
}
