//! These tests cover the challenges. They check:
//!
//! - that the bond is approved first;
//! - that a refusal is warned of and resolved;
//! - one challenge a poll, and one challenge a checkpoint at a time;
//! - that a challenge that the chain does not show is waited for;
//! - that a challenge that the chain stops showing is made again;
//! - that a challenge whose vote ended without deciding the quote is let go;
//! - that no challenge is sent once the latest block holds another rule set or checkpoint;
//! - that a challenge is counted once it went out, and one that reverted counts nothing and holds nothing back;
//! - that a challenge sent before a restart that lost its landing is found among the challenges after the count stored
//!   before it, and is not sent again;
//! - that nothing new is sent while a transaction that the challenger signed may still hold its nonce, whatever the
//!   vote shows;
//! - that a prepared challenge is not sent once a later suspect finds another challenge open in its checkpoint.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::chain::{CLOSED, RESOLVED};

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
    // The allowance covers a bond at this point, so the next challenge goes alone.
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
    assert_eq!(resolved(&mut resolutions, "watch_quote_challenge_refused").len(), 1);
    assert!(!checker.suspects[0].progress.refused);
}

#[tokio::test]
async fn one_challenge_goes_out_a_poll_and_one_a_checkpoint_while_it_is_open() {
    let dir = data_dir("watch-quotes-one-at-a-time");
    // The checkpoint at seq 5 covers the quotes at seqs 3 and 4. The checkpoint at seq 9 covers the quote at seq 7.
    let fake = Fake::holding(&[5, 9]);
    let mut checker = checker(&dir, true);
    checker.suspects.extend([judged(3, true), judged(4, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3], "one a poll");
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3, 7], "the quote at 4 waits while the checkpoint at 5 has one open");
    poll(&mut checker, &fake, &[5, 9]).await;
    assert_eq!(fake.challenged(), [3, 7]);
    let covered: Vec<Option<CheckpointId>> = checker.suspects.iter().map(|suspect| suspect.progress.covered).collect();
    assert_eq!(covered, [Some(id(5)), Some(id(5)), Some(id(9))]);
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
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1, "the chain shows it challenged");
    // A reorganisation undoes the challenge.
    fake.open.lock().unwrap().clear();
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false"], "paged again");
    assert_eq!(fake.challenged(), [3, 3], "and challenged again");
    // Once a vote decides the challenge, the suspect stays for an hour of the chain's time before it goes.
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

#[tokio::test]
async fn a_challenge_is_sent_only_while_the_latest_block_holds_the_rule_set_and_checkpoint_that_judged_it() {
    let dir = data_dir("watch-quotes-latest");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // The timelock's change to rule set 2 lands between the poll's agreed block and the send.
    *fake.latest_rules.lock().unwrap() = Some(2);
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent under rule set 2");
    // The next poll moves the suspect onto rule set 2, whose window and tolerance are rule set 1's. At the latest
    // block, the store holds another checkpoint at seq 5, with another prefix.
    *fake.rules.lock().unwrap() = (2, 15);
    *fake.latest_rules.lock().unwrap() = None;
    fake.latest_prefixes.lock().unwrap().insert(5, B256::repeat_byte(0x55));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects[0].rules_version, 2);
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent in another checkpoint");
    fake.latest_prefixes.lock().unwrap().clear();
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "sent once the latest block holds what judged it");
}

#[tokio::test]
async fn a_challenge_whose_receipt_does_not_read_is_counted_and_waited_for() {
    let dir = data_dir("watch-quotes-unread-receipt");
    let fake = Fake::holding(&[5]);
    *fake.receipts_fail.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let counted = || checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get();
    assert_eq!((fake.challenged(), counted()), (vec![3], 1), "counted once it went out");
    assert_eq!(checker.suspects[0].progress.landed, Some(NOW), "waited for as one that landed is");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "not sent again: the chain shows it");
    assert_eq!(checker.suspects[0].progress.challenge, Some(1));
}

#[tokio::test]
async fn a_suspect_whose_challenge_ended_without_deciding_it_is_let_go_not_challenged_again() {
    for (name, status) in [("inconclusive", RESOLVED), ("closed", CLOSED)] {
        let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
        let dir = data_dir(&format!("watch-quotes-ended-{name}"));
        let fake = Fake::holding(&[5]);
        let mut checker = checker(&dir, true);
        checker.suspects.push(judged(3, true));
        poll(&mut checker, &fake, &[5]).await;
        poll(&mut checker, &fake, &[]).await;
        assert_eq!(checker.suspects[0].progress.challenge, Some(1), "{name}: the open challenge's id kept");
        // The vote ends with no quorum, or the challenge closes. The subject is not open any more, and nothing decided
        // it.
        fake.end(&judged(3, true), status);
        while alerts.try_recv().is_ok() {}
        poll_at(&mut checker, &fake, NOW + 3_599, &[]).await;
        assert!(raised(&mut alerts, "alert").is_empty(), "{name}: not paged again");
        assert_eq!(checker.suspects.len(), 1, "{name}: kept for an hour");
        poll_at(&mut checker, &fake, NOW + 3_600, &[]).await;
        assert!(checker.suspects.is_empty(), "{name}: let go");
        assert_eq!(fake.challenged(), [3], "{name}: never challenged again");
    }
}

#[tokio::test]
async fn a_challenge_that_reverts_counts_nothing_and_holds_nothing_back() {
    let dir = data_dir("watch-quotes-reverted");
    let fake = Fake::holding(&[5]);
    *fake.reverts.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker
        .suspects
        .push(Suspect { progress: Progress { refused: true, ..judged(3, true).progress }, ..judged(3, true) });
    poll(&mut checker, &fake, &[5]).await;
    let counted = checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get();
    let progress = &checker.suspects[0].progress;
    assert_eq!((fake.challenged(), counted), (vec![3], 0), "sent, mined and reverted: no challenge was opened");
    assert_eq!(
        (progress.refused, progress.landed, progress.challenges_before),
        (false, None, None),
        "no refusal read at this poll, nothing waited for, and no challenge looked for"
    );
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3, 3], "tried again at the next poll");
}

#[tokio::test]
async fn a_challenge_sent_before_a_restart_that_lost_its_landing_is_found_and_not_sent_again() {
    let dir = data_dir("watch-quotes-recovered");
    let fake = Fake::holding(&[5]);
    *fake.peek.lock().unwrap() = Some(dir.join("quotes.json"));
    let mut first = checker(&dir, true);
    first.suspects.push(judged(3, true));
    poll(&mut first, &fake, &[5]).await;
    assert_eq!(fake.challenged(), [3]);
    let peeked: Kept = serde_json::from_str(&fake.peeked.lock().unwrap()[0]).unwrap();
    assert_eq!(peeked.suspects[0].progress.challenges_before, Some(0), "the count before it kept before it went out");
    drop(first);
    // The watcher stopped as the challenge went out, before it stored its landing. Meanwhile, the vote ends with no
    // quorum.
    let file = KeptFile::in_dir(&dir);
    let mut kept = file.load().unwrap();
    kept.suspects[0].progress.landed = None;
    file.save(&kept).unwrap();
    fake.end(&judged(3, true), RESOLVED);
    let mut again = checker(&dir, true);
    poll(&mut again, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "not sent again");
    let progress = &again.suspects[0].progress;
    assert_eq!((progress.challenge, progress.challenges_before, progress.taken_since), (Some(1), None, Some(NOW)));
}

#[tokio::test]
async fn a_challenge_whose_broadcast_failed_keeps_its_count_and_is_found_rather_than_sent_again() {
    let dir = data_dir("watch-quotes-unbroadcast");
    let fake = Fake::holding(&[5]);
    *fake.broadcast_fails.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(fake.challenged(), [3], "a provider took it, though none answered");
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.challenges_before, progress.landed), (Some(0), None), "its count kept");
    let counted = |checker: &Checker| checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get();
    assert_eq!(counted(&checker), 0, "not counted while it may not have gone out");
    *fake.broadcast_fails.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "found open, not sent again");
    assert_eq!(checker.suspects[0].progress.challenge, Some(1));
    assert_eq!(counted(&checker), 1, "counted once its receipt shows it landed");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(counted(&checker), 1, "and once only");
}

#[tokio::test]
async fn a_challenge_lost_by_a_restart_is_looked_for_past_the_first_ids_and_none_sent_meanwhile() {
    let dir = data_dir("watch-quotes-searched");
    let fake = Fake::holding(&[5]);
    let sent = Progress { challenges_before: Some(0), ..judged(3, true).progress };
    let suspect = Suspect { progress: sent, ..judged(3, true) };
    // Sixty-four other challenges landed after the count was read. The watcher's challenge landed next, and its vote
    // ended inconclusive.
    *fake.ids.lock().unwrap() = 70;
    fake.ended.lock().unwrap().insert(65, (Fake::subject_of(&suspect), RESOLVED));
    let mut checker = checker(&dir, true);
    checker.suspects.push(suspect);
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent while ids are left to look through");
    assert_eq!(checker.suspects[0].progress.challenges_before, Some(64), "the search's place");
    let kept = KeptFile::in_dir(&dir).load().unwrap();
    assert_eq!(kept.suspects[0].progress.challenges_before, Some(64), "kept across a restart");
    poll(&mut checker, &fake, &[]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nor once it is found");
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.challenge, progress.challenges_before), (Some(65), None));
    assert_eq!(progress.taken_since, Some(NOW));
}

#[tokio::test]
async fn a_challenge_whose_nonce_the_agreed_block_has_not_passed_holds_back_every_other() {
    let dir = data_dir("watch-quotes-nonce-held");
    let fake = Fake::holding(&[5, 8]);
    // The challenge lands, but the agreed block is behind its landing.
    (*fake.ignores.lock().unwrap(), *fake.unmined.lock().unwrap()) = (true, true);
    let mut checker = checker(&dir, true);
    checker.suspects.extend([judged(3, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 8]).await;
    assert_eq!(fake.challenged(), [3], "one a poll");
    let kept: Vec<u64> =
        Nonces::open(&dir, (31_337, VAULT)).unwrap().kept().iter().map(|kept| kept.sent.nonce).collect();
    assert_eq!(kept, [0], "its nonce kept across a restart");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "none while the first, at the nonce it took, may still hold it");
    *fake.unmined.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3, 7], "the second goes once the agreed block passes the first's nonce");
    assert!(checker.nonces.kept().len() == 1 && checker.nonces.kept()[0].sent.nonce == 1, "the first's let go");
}

#[tokio::test]
async fn a_rivals_challenge_of_the_same_quote_holds_its_nonce_until_the_agreed_block_passes_it() {
    let dir = data_dir("watch-quotes-nonce-rival");
    let fake = Fake::holding(&[5, 8]);
    (*fake.ignores.lock().unwrap(), *fake.unmined.lock().unwrap()) = (true, true);
    let mut checker = checker(&dir, true);
    checker.suspects.extend([judged(3, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 8]).await;
    assert_eq!(fake.challenged(), [3]);
    // Another account's challenge of the same quote shows first, while the watcher's may still take its nonce. The next
    // challenge needs its bond approved again, and the approval waits too.
    fake.open_of(&judged(3, true));
    *fake.allowance.lock().unwrap() = U256::ZERO;
    poll(&mut checker, &fake, &[]).await;
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.taken_since, progress.landed, progress.challenges_before), (Some(NOW), None, None));
    assert_eq!(fake.sent.lock().unwrap().len(), 1, "the rival's challenge takes the quote, not the nonce");
    *fake.unmined.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    let sent: Vec<(Address, u64)> = fake.sent.lock().unwrap().iter().map(|(to, nonce, _)| (*to, *nonce)).collect();
    assert_eq!(sent, [(VOTE, 0), (USDC, 1), (VOTE, 2)], "the approval and the second once the first's nonce is passed");
    assert_eq!(fake.challenged(), [3, 7]);
}

#[tokio::test]
async fn an_unbroadcast_challenge_behind_a_rivals_busy_checkpoint_holds_others_back_only_while_its_nonce_is_unmined() {
    let dir = data_dir("watch-quotes-nonce-unbroadcast");
    let fake = Fake::holding(&[5, 8]);
    *fake.drops.lock().unwrap() = true;
    let clock = Arc::new(TestClock::at(TS + 40_000));
    let mut checker = checker_clocked(&dir, true, Sources::open(&SourcesSection::default()).unwrap(), clock.clone());
    checker.suspects.extend([judged(4, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 8]).await;
    assert!(fake.challenged().is_empty(), "no provider took the challenge of 4, nor answered");
    assert_eq!(checker.suspects[0].progress.challenges_before, Some(0), "its count kept");
    // Another account's challenge of the quote at seq 3, in the same checkpoint, makes the checkpoint busy before the
    // search for seq 4's challenge runs.
    checker.suspects.push(judged(3, true));
    fake.open_of(&judged(3, true));
    poll(&mut checker, &fake, &[]).await;
    assert!(fake.challenged().is_empty(), "nothing new while the first's nonce may be held");
    // The providers take the challenge once it is sent again, and the next agreed block shows its nonce mined.
    *fake.drops.lock().unwrap() = false;
    clock.advance(std::time::Duration::from_secs(30));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [4], "sent again, unchanged");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [4, 7], "the quote in another checkpoint goes once the nonce is mined");
    assert!(checker.suspects.iter().any(|suspect| suspect.seq == 4), "4 itself still waits behind the busy checkpoint");
}

#[tokio::test]
async fn an_approval_the_providers_refuse_is_paged_and_one_left_unanswered_holds_its_nonce() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-approval-refused");
    let fake = Fake::holding(&[5]);
    *fake.allowance.lock().unwrap() = U256::ZERO;
    *fake.refuses_broadcast.lock().unwrap() = Some("insufficient funds for gas * price + value".into());
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects[0].progress.refused, "refused as its challenge is");
    let warned: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"] == "watch_quote_challenge_refused")
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0]["message"].contains("approving the bond"), "{}", warned[0]["message"]);
    assert!(checker.nonces.kept().is_empty(), "a refused approval holds no nonce");
    *fake.refuses_broadcast.lock().unwrap() = None;
    *fake.drops.lock().unwrap() = true;
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.nonces.kept().len(), 1, "one left unanswered is kept, as it may have gone out");
    assert!(!checker.suspects[0].progress.refused, "and is no refusal");
    *fake.drops.lock().unwrap() = false;
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing new while its nonce may be held");
}

#[tokio::test]
async fn a_broadcast_the_providers_refuse_warns_with_their_reason_and_lets_its_count_go() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-broadcast-refused");
    let fake = Fake::holding(&[5]);
    *fake.refuses_broadcast.lock().unwrap() = Some("insufficient funds for gas * price + value".into());
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.refused, progress.challenges_before, progress.landed), (true, None, None));
    let warned: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"] == "watch_quote_challenge_refused")
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0]["message"].contains("insufficient funds for gas"), "{}", warned[0]["message"]);
    *fake.refuses_broadcast.lock().unwrap() = None;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "sent once the providers take it");
}

#[tokio::test]
async fn a_prepared_challenge_is_not_sent_once_a_later_suspect_finds_its_checkpoint_busy() {
    let dir = data_dir("watch-quotes-busy-after-prepare");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    checker.suspects.push(judged(4, true));
    // Another account has challenged the later quote, in the same checkpoint at 5.
    fake.open_of(&judged(4, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.challenged().is_empty(), "nothing sent while another challenge holds the checkpoint");
    let first = checker.suspects.iter().find(|suspect| suspect.seq == 3).expect("the first suspect");
    assert_eq!(first.progress.challenges_before, None, "its search cursor cleared, since nothing went out");
}
