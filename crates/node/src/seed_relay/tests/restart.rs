//! A node that restarts resolves the episodes its predecessor left open, once, as the alert outbox resumes them.

use super::*;

#[tokio::test]
async fn a_restart_onto_seeded_turns_resolves_a_relay_failure_an_earlier_process_raised_once() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    *fake.send_error.lock().unwrap() = Some("the signing endpoint is down".to_owned());
    relayer(&fake).poll().await;
    assert_eq!(named(&mut alerts, "seed_relay_failed").len(), 1);
    // The cause is fixed, another member relays both turns, and the node restarts.
    fake.seeds(|seeds| (seeds[1], seeds[2]) = (B256::repeat_byte(8), B256::repeat_byte(9)));
    let mut restarted = relayer(&fake);
    restarted.poll().await;
    assert_eq!(named(&mut resolved, "seed_relay_failed").len(), 1);
    restarted.poll().await;
    assert!(named(&mut resolved, "seed_relay_failed").is_empty(), "a resolve is logged once, not every poll");
}

#[tokio::test]
async fn a_restart_onto_a_seeded_final_turn_resolves_seed_missing_an_earlier_process_raised_once() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    fake.seeds(|seeds| seeds[0] = B256::ZERO);
    fake.first(FINAL - 3);
    relayer(&fake).poll().await;
    assert_eq!(named(&mut alerts, "seed_missing").len(), 1);
    fake.seeds(|seeds| seeds[0] = B256::repeat_byte(7));
    let mut restarted = relayer(&fake);
    restarted.poll().await;
    assert_eq!(named(&mut resolved, "seed_missing").len(), 1);
    restarted.poll().await;
    assert!(named(&mut resolved, "seed_missing").is_empty(), "a resolve is logged once, not every poll");
}
