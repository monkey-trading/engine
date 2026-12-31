//! Tests of a suspect's course. They check the course by where the suspect's covering checkpoint stands, and by what
//! the rule set and the copy say before the suspect is challenged.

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
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1);
}

#[tokio::test]
async fn a_suspect_challenged_already_is_kept_unchallenged_and_its_page_ends() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-taken");
    let fake = Fake::holding(&[5]);
    fake.open_of(&judged(3, true));
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "another challenger's challenge stands");
    assert_eq!(checker.suspects[0].progress.taken_since, Some(NOW), "kept while it stands");
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1);
}

#[tokio::test]
async fn a_suspect_open_to_challenge_is_challenged_in_the_checkpoint_kept_after_it_leaves_the_scan() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-open");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.suspects[0].progress.covered, Some(id(5)), "covered");
    // The judge says nothing more of the posting. A watcher with a challenger takes the suspect up from its stored
    // file.
    let mut checker = super::checker(&dir, true);
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.challenged(), [3], "challenged in the checkpoint the suspect keeps");
    let call = challengeCall::abi_decode(&fake.sent.lock().unwrap().last().unwrap().2).unwrap();
    assert_eq!((call.checkpointSeq, call.quote.mid.as_str(), call.quote.contractCode.as_str()), (5, "102.5", ""));
    assert_eq!(checker.suspects[0].progress.landed, Some(NOW));
    assert!(resolved(&mut resolutions, "watch_quote_false").is_empty(), "the page stands until the chain shows it");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects[0].progress.taken_since, Some(NOW), "the chain shows it");
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1);
    assert_eq!(checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get(), 1);
}

#[tokio::test]
async fn a_new_rule_set_before_the_challenge_judges_the_suspect_again() {
    let (_guard, _, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-rules");
    let fake = Fake::holding(&[5]);
    // Rule set 2 tolerates 50 bps for crypto, and the quote at 102.5 lies about 49 bps above the record's 102.
    *fake.rules.lock().unwrap() = (2, 50);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects.is_empty() && fake.sent.lock().unwrap().is_empty(), "let go unchallenged");
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1);
    // Under 20 bps, the record still puts the quote outside. Its history therefore judges it again before any
    // challenge. With no history read, the suspect is let go.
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
    // The copy is set aside. Nothing is paged or challenged until a checked copy holds the quote, and the page raised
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
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1, "the page ends");
    assert!(fake.sent.lock().unwrap().is_empty(), "the paged one not challenged");
}

#[tokio::test]
async fn a_copy_that_gives_the_market_another_class_judges_the_suspect_again_under_its_tolerance() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-reclassed");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // No checkpoint covers the quote yet, so the page stands and nothing is challenged.
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false"]);
    // The copy is replaced by one that holds the same quote, with its market listed as a share, as after a promotion.
    // The checkpoint over the quote is then agreed.
    let quotes = QUOTES.iter().map(|(seq, mid)| prices(*seq, BTC, &[("coinbase", mid, TS, None)]));
    let entries: Vec<_> = std::iter::once(listing(1, BTC, AssetClass::Equity)).chain(quotes).collect();
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    poll(&mut checker, &fake, &[5]).await;
    let suspect = &checker.suspects[0];
    let progress = &suspect.progress;
    assert_eq!((suspect.class, suspect.tolerance_bps), (AssetClass::Equity, 10), "under the share's tolerance");
    assert_eq!((progress.paged, &progress.history), (false, &None), "judged again from its published history");
    assert!(fake.sent.lock().unwrap().is_empty(), "not challenged under the class the copy no longer gives");
    assert!(raised(&mut alerts, "alert").is_empty());
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1, "its page ends");
    // A start over that copy also holds a stored suspect to it. The first read after the start judges the suspect
    // again.
    let file = KeptFile::in_dir(&dir);
    file.save(&Kept { suspects: vec![judged(3, true)], ..Kept::default() }).unwrap();
    let mut again = super::checker(&dir, true);
    poll(&mut again, &fake, &[]).await;
    let suspect = &again.suspects[0];
    assert_eq!((suspect.class, suspect.progress.paged), (AssetClass::Equity, false), "judged again after the start");
    assert!(fake.sent.lock().unwrap().is_empty());
}
