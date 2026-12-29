//! A suspect's course by where its covering checkpoint stands, and by what the rule set and the copy say before it is
//! challenged.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

#[tokio::test]
async fn a_suspect_no_checkpoint_covers_waits_and_is_warned_of_after_an_hour() {
    let dir = data_dir("watch-quotes-uncovered");
    let (fake, mut checker) = (Fake::holding(&[]), checker(&dir, true));
    checker.suspects.push(Suspect { found_at: NOW - 3_600, ..judged(3, true) });
    poll(&mut checker, &fake, &[]).await;
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.covered, progress.uncovered_warned), (None, true), "kept, and warned of once");
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing to challenge it in");
}

#[tokio::test]
async fn a_suspect_whose_checkpoint_is_past_its_window_settles() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-settled");
    let fake = Fake::holding(&[5]);
    fake.checkpoints.lock().unwrap().insert(5, (1, NOW - 1));
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects.is_empty() && fake.sent.lock().unwrap().is_empty(), "let go unchallenged");
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_false"]);
}

#[tokio::test]
async fn a_suspect_challenged_already_is_kept_unchallenged_and_its_page_ends() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-taken");
    let fake = Fake::holding(&[5]);
    fake.open.lock().unwrap().insert(Fake::subject_of(&judged(3, true)));
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "another challenger's challenge stands");
    assert_eq!(checker.suspects[0].progress.taken_since, Some(NOW), "kept while it stands");
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_false"]);
}

#[tokio::test]
async fn a_suspect_open_to_challenge_is_challenged_in_the_checkpoint_kept_after_it_leaves_the_scan() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-open");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.suspects[0].progress.covered, Some((5, root(5))), "covered");
    // The judge says nothing more of the posting, and a watcher with a challenger takes the suspect up from its kept
    // file.
    let mut checker = super::checker(&dir, true);
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "challenged in the checkpoint the suspect keeps");
    let call = challengeCall::abi_decode(&fake.sent.lock().unwrap().last().unwrap().2).unwrap();
    assert_eq!((call.checkpointSeq, call.quote.mid.as_str(), call.quote.contractCode.as_str()), (5, "102.5", ""));
    assert_eq!(checker.suspects[0].progress.landed, Some(NOW));
    assert!(raised(&mut resolutions, "alert_resolved").is_empty(), "the page stands until the chain shows it");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects[0].progress.taken_since, Some(NOW), "the chain shows it");
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_false"]);
    assert_eq!(checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get(), 1);
}

#[tokio::test]
async fn a_new_rule_set_before_the_challenge_judges_the_suspect_again() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-rules");
    let fake = Fake::holding(&[5]);
    // Rule set 2 tolerates 50 bps of crypto, and 102.5 lies about 49 bps above the record's 102.
    *fake.rules.lock().unwrap() = (2, 50);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects.is_empty() && fake.sent.lock().unwrap().is_empty(), "let go unchallenged");
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_false"]);
    // Under 20 bps the record still puts it outside, so its history judges it again before any challenge: with no
    // history read, it is let go.
    *fake.rules.lock().unwrap() = (3, 20);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects.is_empty() && fake.sent.lock().unwrap().is_empty(), "not challenged on its old history");
}

#[tokio::test]
async fn the_copy_is_read_again_before_a_suspect_is_paged_or_challenged() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-copy");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    // The copy is set aside: nothing is paged or challenged until a checked copy holds the quote, and the page raised
    // before stands.
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    checker.suspects.extend([judged(3, false), judged(4, true)]);
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.suspects.len(), 2, "both wait");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert_eq!(paged.len(), 1, "{paged:?}");
    assert!(paged[0]["message"].contains("at seq 4,"), "the paged one alone: {}", paged[0]["message"]);
    assert!(fake.sent.lock().unwrap().is_empty());
    // The copy checked afresh holds other quotes at both seqs.
    write_segment(
        &dir.join("copy"),
        1,
        &[listing(1, BTC, AssetClass::Crypto), prices(3, BTC, &[]), prices(4, BTC, &[])],
    );
    mark_checked(&dir.join("copy"));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects.is_empty(), "both let go: {:?}", checker.suspects);
    assert!(raised(&mut alerts, "alert").is_empty(), "the unpaged one not paged");
    assert_eq!(raised(&mut resolutions, "alert_resolved"), ["watch_quote_false"], "the page ends");
    assert!(fake.sent.lock().unwrap().is_empty(), "the paged one not challenged");
}
