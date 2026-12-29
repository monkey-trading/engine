//! The challenges: the bond approved first, a refusal warned of and resolved, one challenge a poll and one a checkpoint
//! at a time, one the chain does not show waited for, and one the chain no longer shows made again.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

#[tokio::test]
async fn a_challenge_approves_its_bond_first_only_when_the_allowance_falls_short() {
    let dir = data_dir("watch-quotes-approve");
    let fake = Fake::holding(&[5]);
    *fake.allowance.lock().unwrap() = U256::ZERO;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let sent: Vec<(Address, u64)> = fake.sent.lock().unwrap().iter().map(|(to, nonce, _)| (*to, *nonce)).collect();
    assert_eq!(sent, [(USDC, 0), (VOTE, 1)], "the approval, then the challenge at the nonce after it");
    let approval = approveCall::abi_decode(&fake.sent.lock().unwrap()[0].2).unwrap();
    assert_eq!((approval.spender, approval.amount), (VOTE, U256::from(BOND)));
    // The allowance now covers a bond, so the next challenge goes alone.
    fake.decide(&judged(3, true));
    checker.suspects.push(judged(4, true));
    poll(&mut checker, &fake, &[5]).await;
    let sent: Vec<Address> = fake.sent.lock().unwrap().iter().map(|(to, _, _)| *to).collect();
    assert_eq!(sent, [USDC, VOTE, VOTE]);
}

#[tokio::test]
async fn a_refused_challenge_warns_naming_its_market_and_source_and_resolves_once_one_lands() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-refused");
    let fake = Fake::holding(&[5]);
    *fake.refuses.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let warned: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let refused = warned.iter().find(|alert| alert["alert"] == "watch_quote_challenge_refused").expect("a warning");
    let mut keys: Vec<&str> = refused.keys().map(String::as_str).collect();
    keys.retain(|key| !matches!(*key, "alert" | "level" | "message"));
    assert_eq!(keys, ["market", "source"], "the market and source alone, the seq, balance and bond in the message");
    let message = &refused["message"];
    assert!(
        message.contains("at seq 3: the challenger holds 7 USDC base units for a bond of 25000000000"),
        "{message}"
    );
    assert!(fake.challenged().is_empty());
    *fake.refuses.lock().unwrap() = false;
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(fake.challenged(), [3]);
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_challenge_refused"]);
    assert!(!checker.suspects[0].progress.refused);
}

#[tokio::test]
async fn one_challenge_goes_out_a_poll_and_one_a_checkpoint_while_it_is_open() {
    let dir = data_dir("watch-quotes-one-at-a-time");
    // The checkpoint at 5 covers the quotes at 3 and 4, and the one at 9 the quote at 7.
    let fake = Fake::holding(&[5, 9]);
    let mut checker = checker(&dir, true);
    checker.suspects.extend([judged(3, true), judged(4, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3], "one a poll");
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3, 7], "the quote at 4 waits while the checkpoint at 5 has one open");
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3, 7]);
    let covered: Vec<Option<(u64, B256)>> = checker.suspects.iter().map(|suspect| suspect.progress.covered).collect();
    assert_eq!(covered, [Some((5, root(5))), Some((5, root(5))), Some((9, root(9)))]);
    fake.decide(&judged(3, true));
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3, 7, 4], "taken up once the open one is decided");
}

#[tokio::test]
async fn a_challenge_the_chain_no_longer_shows_is_paged_and_made_again() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-reorganised");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, false));
    poll(&mut checker, &fake, &[5]).await;
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!((fake.challenged(), raised(&mut alerts, "alert")), (vec![3], vec!["watch_quote_false".to_owned()]));
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_false"], "the chain shows it challenged");
    // A reorganisation undoes the challenge.
    fake.open.lock().unwrap().clear();
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false"], "paged again");
    assert_eq!(fake.challenged(), [3, 3], "and challenged again");
    // Once a vote decides it, it stays for an hour of the chain's time before it goes.
    fake.decide(&judged(3, false));
    poll(&mut checker, &fake, &[5]).await;
    poll_at(&mut checker, &fake, NOW + 3_599, &[5]).await;
    assert_eq!(checker.suspects.len(), 1);
    poll_at(&mut checker, &fake, NOW + 3_600, &[5]).await;
    assert!(checker.suspects.is_empty());
}

#[tokio::test]
async fn a_challenge_the_chain_does_not_show_is_waited_for_before_it_is_made_again() {
    let dir = data_dir("watch-quotes-landing");
    let fake = Fake::holding(&[5, 9]);
    *fake.ignores.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.extend([judged(3, true), judged(4, true)]);
    poll(&mut checker, &fake, &[5]).await;
    poll_at(&mut checker, &fake, NOW + 599, &[5]).await;
    assert_eq!(fake.challenged(), [3], "neither made again nor another in its checkpoint while it may yet show");
    poll_at(&mut checker, &fake, NOW + 600, &[5]).await;
    assert_eq!(fake.challenged(), [3, 3], "made again once it has not shown for ten minutes");
}
