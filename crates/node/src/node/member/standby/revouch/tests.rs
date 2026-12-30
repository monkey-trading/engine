//! These tests cover the re-vouch's decisions and the `standby_keys_single_epoch` episode.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

/// An attempt for an epoch waits `RETRY_AFTER` after the last, however it ended, and a new epoch does not wait.
#[test]
fn an_attempt_for_an_epoch_waits_out_the_retry_after_the_last() {
    let (start, mut revouching) = (Instant::now(), Revouching::default());
    assert!(revouching.may_try(2, start), "no attempt yet");
    revouching.attempted(2, start);
    assert!(!revouching.may_try(2, start + RETRY_AFTER - Duration::from_secs(1)), "within the retry");
    assert!(revouching.may_try(2, start + RETRY_AFTER), "the retry has passed");
    assert!(revouching.may_try(3, start), "another epoch");
    revouching.settled();
    assert!(revouching.may_try(2, start), "the key holds the epoch's vouch");
}

/// Only the vault's current signer's vouch is taken, and none while the vault has no signer.
#[test]
fn only_the_current_signers_vouch_is_taken() {
    let signer = Address::repeat_byte(0x51);
    let due = Due { epoch: 2, signer, check: Address::repeat_byte(0x5d) };
    assert!(signers_vouch(&due, signer));
    assert!(!signers_vouch(&due, Address::repeat_byte(0x52)), "a member's standby key");
    assert!(!signers_vouch(&Due { signer: Address::ZERO, ..due }, Address::ZERO), "no signer");
}

/// The first read raises the alert or resolves an earlier run's episode. Later reads raise it once an episode and
/// resolve it once one key rests on more than the current epoch.
#[test]
fn the_single_epoch_alert_starts_unknown_and_fires_once_an_episode() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let mut first_healthy = SingleEpoch::default();
    first_healthy.note((1, 3, 1));
    assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "standby_keys_single_epoch", "an earlier episode");
    let mut episode = SingleEpoch::default();
    episode.note((1, 3, 0));
    episode.note((1, 3, 0));
    assert_eq!(alerts.try_recv().unwrap()["alert"], "standby_keys_single_epoch");
    assert!(alerts.try_recv().is_err(), "once an episode");
    episode.note((2, 3, 2));
    assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "standby_keys_single_epoch");
    episode.note((2, 3, 2));
    assert!(resolved.try_recv().is_err());
}

/// The set's keys are read at the first call, then once `WATCH_EVERY` has passed since the last read began, whatever
/// that read found.
#[test]
fn the_set_is_read_every_watch_interval_whatever_a_read_finds() {
    let (now, mut episode) = (Instant::now(), SingleEpoch::default());
    assert!(episode.due(now));
    episode.begun(now);
    assert!(!episode.due(now + WATCH_EVERY - Duration::from_secs(1)), "a read that failed waits too");
    assert!(episode.due(now + WATCH_EVERY));
}

/// The quiet span before the member's own turn is three minutes, in milliseconds.
#[test]
fn the_quiet_span_before_a_turn_is_three_minutes() {
    assert_eq!(quiet_before_turn_ms(), 180_000);
}
