//! Lists the logged refusals and their reasons that the public-log tests cover.

use engine_core::event::{Event, Reject};
use engine_core::types::AccountId;

/// Returns each reason that only a compact refusal gives.
pub(super) fn rejects() -> [Reject; 3] {
    [Reject::RateLimited { tier: Some(0), per_second: 2 }, Reject::SetupBudget, Reject::NotDeclared]
}

/// Returns `account`'s compact refusal of a request on nonce 2, logged for `reason`.
pub(super) fn refused(account: AccountId, reason: Option<Reject>) -> Event {
    Event::RequestRefused { account, signer: account, nonce: 2, reason }
}
