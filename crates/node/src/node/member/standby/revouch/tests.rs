//! These tests cover the re-vouch's decisions and the `standby_keys_single_epoch` episode.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

/// The first attempt for an epoch waits `RETRY_FIRST`, however it ended, and each further one twice the last wait, up to
/// `RETRY_MAX`. A new epoch does not wait, and starts again at `RETRY_FIRST`.
#[test]
fn attempts_for_an_epoch_wait_a_minute_then_twice_as_long_up_to_ten_minutes() {
    let (start, mut revouching) = (Instant::now(), Revouching::default());
    assert!(revouching.may_try(2, start), "no attempt yet");
    let second = Duration::from_secs(1);
    let mut at = start;
    for wait in [60, 120, 240, 480, 600, 600] {
        revouching.attempted(2, at);
        let wait = Duration::from_secs(wait);
        assert!(!revouching.may_try(2, at + wait - second), "within the wait of {wait:?}");
        assert!(revouching.may_try(2, at + wait), "after the wait of {wait:?}");
        assert!(revouching.may_try(3, at), "another epoch");
        at += wait;
    }
    revouching.attempted(3, at);
    assert!(!revouching.may_try(3, at + RETRY_FIRST - second));
    assert!(revouching.may_try(3, at + RETRY_FIRST), "a new epoch starts again at a minute");
    revouching.settled();
    assert!(revouching.may_try(3, at), "the key holds the epoch's vouch");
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
    first_healthy.note(Nameable { epoch: 1, keys: 3, beyond: 1 });
    assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "standby_keys_single_epoch", "an earlier episode");
    let mut episode = SingleEpoch::default();
    episode.note(Nameable { epoch: 1, keys: 3, beyond: 0 });
    episode.note(Nameable { epoch: 1, keys: 3, beyond: 0 });
    assert_eq!(alerts.try_recv().unwrap()["alert"], "standby_keys_single_epoch");
    assert!(alerts.try_recv().is_err(), "once an episode");
    episode.note(Nameable { epoch: 2, keys: 3, beyond: 2 });
    assert_eq!(resolved.try_recv().unwrap()["alert_resolved"], "standby_keys_single_epoch");
    episode.note(Nameable { epoch: 2, keys: 3, beyond: 2 });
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

/// A member that follows reads the set and tries a re-vouch unless its own turn's boundary is less than
/// `QUIET_BEFORE_TURN`, three minutes, away.
#[test]
fn the_upkeep_waits_within_three_minutes_of_the_members_own_turn() {
    let reached: Millis = 1_800_000_000_000;
    assert!(upkeep_allowed(None, reached), "no own turn drawn");
    assert!(!upkeep_allowed(Some(reached + 179_999), reached));
    assert!(upkeep_allowed(Some(reached + 180_000), reached));
    assert!(!upkeep_allowed(Some(reached - 1), reached), "a boundary already reached");
}

/// Each early return of an attempt: the key needs nothing, the wait after the last attempt for the epoch has yet to
/// pass, no one can be asked, and no caller can send. Only then is the signer's vouch asked for, from the caller.
#[test]
fn an_attempt_asks_only_when_it_is_due_and_someone_can_be_asked_and_send() {
    let due = Due { epoch: 2, signer: Address::repeat_byte(0x51), check: Address::repeat_byte(0x5d) };
    let (now, mut revouching) = (Instant::now(), Revouching::default());
    assert_eq!(attempt(None, &revouching, now, true, Some(())), Attempt::Settled, "the key holds the epoch's vouch");
    assert_eq!(attempt(Some(due), &revouching, now, false, Some(())), Attempt::NoOneToAsk, "no operator");
    assert_eq!(attempt(Some(due), &revouching, now, true, None::<()>), Attempt::NoSender(2), "no [liveness] caller");
    assert_eq!(attempt(Some(due), &revouching, now, true, Some(())), Attempt::Ask(due, ()));
    revouching.attempted(2, now);
    let soon = now + RETRY_FIRST - Duration::from_secs(1);
    assert_eq!(attempt(Some(due), &revouching, soon, true, Some(())), Attempt::Waiting, "within the retry");
    let later = now + RETRY_FIRST;
    assert_eq!(attempt(Some(due), &revouching, later, true, Some(())), Attempt::Ask(due, ()));
}
