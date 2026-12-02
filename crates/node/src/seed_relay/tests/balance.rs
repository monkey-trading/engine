//! The relayer's balance: a low one warns until it is refilled, and a read that fails changes nothing
//! until it has failed for a while, and then it warns.

use super::*;
use crate::seed_relay::balance::UNREADABLE_AFTER;

#[tokio::test(start_paused = true)]
async fn a_balance_unreadable_for_a_bounded_time_warns_naming_the_cause_until_it_reads_again() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    *fake.balance_error.lock().unwrap() = Some("the providers disagree on their finalized block".to_owned());
    let mut relayer = relayer(&fake);
    relayer.poll().await;
    assert!(named(&mut alerts, "seed_relayer_balance_unreadable").is_empty(), "one failed read is no episode");
    tokio::time::advance(UNREADABLE_AFTER).await;
    relayer.poll().await;
    let warned = named(&mut alerts, "seed_relayer_balance_unreadable");
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0]["level"], "WARN");
    assert!(warned[0]["message"].contains("the providers disagree on their finalized block"), "{warned:?}");
    // The episode alerts once, and ends with the first read.
    relayer.poll().await;
    assert!(named(&mut alerts, "seed_relayer_balance_unreadable").is_empty());
    *fake.balance_error.lock().unwrap() = None;
    relayer.poll().await;
    assert_eq!(named(&mut resolved, "seed_relayer_balance_unreadable").len(), 1);
}

#[tokio::test]
async fn an_underfunded_relayer_warns_until_it_is_refilled() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let fake = Fake::new(slot_past(FINAL + 2));
    let mut relayer = relayer(&fake);
    *fake.balance.lock().unwrap() = parse_ether("0.01").unwrap();
    relayer.poll().await;
    let unfunded = named(&mut alerts, "seed_relayer_unfunded");
    assert_eq!(unfunded.len(), 1);
    assert_eq!(unfunded[0]["relayer"], format!("{}", Address::repeat_byte(0x22)));
    *fake.balance.lock().unwrap() = parse_ether("1").unwrap();
    relayer.poll().await;
    assert_eq!(named(&mut resolved, "seed_relayer_unfunded").len(), 1);
}
