//! Tests the answer to each kind of reply that the sequencer gives a compact refusal.

use std::time::Duration;

use engine_core::event::{Event, Reject};
use engine_core::types::AccountId;

use super::answer;
use crate::api::ApiError;
use crate::sequencer::Refused;

#[test]
fn a_record_past_the_shared_allowance_is_rate_limited_and_raises_the_alert() {
    let (error, shared) = answer(Refused::Past { wait_ms: 250, shared: true });
    assert!(matches!(error, ApiError::RateLimited(wait) if wait == Duration::from_millis(250)), "{error:?}");
    assert!(shared);
}

#[test]
fn a_record_past_only_its_accounts_share_is_rate_limited_and_raises_nothing() {
    let (error, shared) = answer(Refused::Past { wait_ms: 1_000, shared: false });
    assert!(matches!(error, ApiError::RateLimited(wait) if wait == Duration::from_millis(1_000)), "{error:?}");
    assert!(!shared);
}

#[test]
fn a_logged_record_is_answered_with_the_reason_that_the_engine_logged() {
    let account = AccountId([7; 20]);
    let refused = Event::RequestRefused { account, signer: account, nonce: 0, reason: Some(Reject::NotCredited) };
    let (error, shared) = answer(Refused::Logged(vec![refused]));
    assert!(matches!(error, ApiError::Forbidden("account has never been credited")), "{error:?}");
    assert!(!shared);
}

#[test]
fn a_logged_record_that_produced_no_refusal_is_unavailable() {
    let (error, shared) = answer(Refused::Logged(Vec::new()));
    assert!(matches!(error, ApiError::Unavailable), "{error:?}");
    assert!(!shared);
}
