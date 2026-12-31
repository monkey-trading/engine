//! These tests cover the alerts, which are raised at every poll while their cause stands. They check:
//!
//! - that the alerts are raised by market and source, and raised again after a restart;
//! - that a page that the copy does not bear out is let go without a challenger;
//! - that a poll that cannot read the rule set checks nothing, challenges nothing, and ends every refusal;
//! - that the watcher warns once three polls in a row have not read the rule set;
//! - that a start resolves what an earlier run may have left open.

use engine_core::price::SourceQuote;

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

#[tokio::test]
async fn a_page_is_raised_at_every_poll_and_again_after_a_restart() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-page-restart");
    let fake = Fake::holding(&[5]);
    let mut first = checker(&dir, false);
    first.suspects.push(judged(4, false));
    poll(&mut first, &fake, &[5]).await;
    poll(&mut first, &fake, &[]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false", "watch_quote_false"], "at every poll");
    drop(first);
    // A page that the router did not store before the watcher stopped is raised again by the next run.
    let mut again = checker(&dir, false);
    poll(&mut again, &fake, &[]).await;
    let page = alerts.try_recv().expect("raised again");
    let fields = (page["alert"].as_str(), page["market"].as_str(), page["source"].as_str());
    assert_eq!(fields, ("watch_quote_false", "1", "coinbase"));
    assert!(page["message"].contains("at seq 4,"), "{}", page["message"]);
    assert!(resolved(&mut resolutions, "watch_quote_false").is_empty(), "the page not resolved");
}

#[tokio::test]
async fn the_false_quotes_of_one_market_and_source_raise_one_alert_naming_their_seqs() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-page-span");
    let fake = Fake::holding(&[]);
    let mut checker = checker(&dir, false);
    // The copy has not reached these seqs, so each page stands until the copy does.
    checker.suspects.extend((10..60).map(|seq| Suspect { seq, ..judged(3, true) }));
    checker.suspects.push(Suspect { seq: 70, source: "kraken".into(), ..judged(3, true) });
    poll(&mut checker, &fake, &[]).await;
    let pages: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let keys: Vec<(&str, &str, &str)> =
        pages.iter().map(|page| (page["alert"].as_str(), page["market"].as_str(), page["source"].as_str())).collect();
    assert_eq!(keys, [("watch_quote_false", "1", "coinbase"), ("watch_quote_false", "1", "kraken")], "one a source");
    let message = &pages[0]["message"];
    assert!(message.contains("50 quotes from coinbase for market 1, from seq 10 to 59,"), "{message}");
    assert!(message.contains("the latest, at seq 59, is 102.5 at"), "{message}");
    assert!(pages[1]["message"].contains("a quote from kraken for market 1, at seq 70,"), "{}", pages[1]["message"]);
}

#[tokio::test]
async fn a_page_the_copy_no_longer_bears_out_ends_without_a_challenger() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-page-copy");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, false));
    poll(&mut checker, &fake, &[5]).await;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false", "watch_quote_false"]);
    // The copy is set aside and replaced by one whose command at 3 holds another quote, as after a promotion.
    let copy = dir.join("copy");
    std::fs::remove_file(copy.join(crate::standby::backfill::CHECKED)).unwrap();
    let entries = [listing(1, BTC, AssetClass::Crypto), prices(3, BTC, &[("coinbase", "101", TS, None)])];
    write_segment(&copy, 1, &entries);
    mark_checked(&copy);
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.suspects.is_empty(), "let go");
    assert!(raised(&mut alerts, "alert").is_empty());
    let ended = resolved(&mut resolutions, "watch_quote_false");
    let fields: Vec<_> = ended.iter().map(|alert| (alert["market"].as_str(), alert["source"].as_str())).collect();
    assert_eq!(fields, [("1", "coinbase")]);
}

#[tokio::test]
async fn a_poll_that_cannot_read_the_rule_set_checks_and_challenges_nothing_and_warns_after_three() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-rules-unread");
    let fake = Fake::holding(&[5]);
    *fake.rules_fail.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    let quote = SourceQuote { source: "coinbase".into(), mid: fixed("101"), ts: TS, contract: None };
    checker.queue([(Logged { seq: 4, stamp: TS, market: BTC, quote }, Some(AssetClass::Crypto))]);
    let unread = |alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>| {
        let raised: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
        raised.into_iter().filter(|alert| alert["alert"] == "watch_quote_rules_unread").collect::<Vec<_>>()
    };
    poll(&mut checker, &fake, &[5]).await;
    poll(&mut checker, &fake, &[5]).await;
    assert!(unread(&mut alerts).is_empty(), "two polls are no alert");
    poll(&mut checker, &fake, &[5]).await;
    let warned = unread(&mut alerts);
    assert_eq!(warned.len(), 1, "the third is");
    assert_eq!(warned[0]["contract"], VOTE.to_string(), "naming the price vote");
    assert!(warned[0]["message"].contains("no quorum on the rule set"), "and the error: {}", warned[0]["message"]);
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(unread(&mut alerts).len(), 1, "raised at every poll while it stands");
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing challenged");
    assert_eq!(checker.waiting.len(), 1, "the quote waits");
    assert_eq!(checker.metrics.checked.get_or_create(&MarketLabel { market: BTC }).get(), 0, "unchecked");
    // The rule set reads again. The warning resolves, the quote is checked, and the suspect is challenged.
    *fake.rules_fail.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(resolved(&mut resolutions, "watch_quote_rules_unread").len(), 1);
    assert_eq!(checker.metrics.checked.get_or_create(&MarketLabel { market: BTC }).get(), 1);
    assert_eq!(fake.challenged(), [3]);
}

#[tokio::test]
async fn a_start_resolves_what_an_earlier_run_may_have_left_open_once() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-start-resolves");
    let fake = Fake::holding(&[]);
    // An earlier run resolved okx's warning a minute ago, and may have stopped before the router took the resolution.
    let resolved_at = Some(TS + 40_000 - 60_000);
    let okx = Unrecorded { market: BTC, source: "okx".into(), last_ms: TS - 600_000, resolved_ms: resolved_at };
    KeptFile::in_dir(&dir).save(&Kept { unrecorded: vec![okx], ..Kept::default() }).unwrap();
    let mut checker = checker(&dir, false);
    poll(&mut checker, &fake, &[]).await;
    let ended: Vec<(String, String)> = std::iter::from_fn(|| resolutions.try_recv().ok())
        .map(|alert| {
            let named = alert.get("contract").or(alert.get("source")).cloned().unwrap_or_default();
            (alert["alert_resolved"].clone(), named)
        })
        .collect();
    let expected = [
        ("watch_quote_rules_unread", VOTE.to_string()),
        ("watch_quote_false", "coinbase".to_owned()),
        ("watch_quote_challenge_refused", "coinbase".to_owned()),
        ("watch_quotes_dropped", "coinbase".to_owned()),
        ("watch_source_unchecked", "okx".to_owned()),
    ]
    .map(|(name, named)| (name.to_owned(), named));
    assert_eq!(
        ended, expected,
        "the rule set's warning at its first read, the record's one market and source, and okx"
    );
    assert!(raised(&mut alerts, "alert").is_empty(), "nothing raised");
    poll(&mut checker, &fake, &[]).await;
    assert!(resolutions.try_recv().is_err(), "a later poll resolves none of them again");
}

#[tokio::test]
async fn a_rule_set_that_moves_a_paged_quotes_window_withdraws_its_page_until_both_checks_find_it_false_again() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-rebase-page");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false"]);
    // Rule set 2 widens the window to 400 s on either side. The record still puts the quote outside, and the wider
    // window's published history is not out yet.
    (*fake.rules.lock().unwrap(), *fake.window.lock().unwrap()) = ((2, 15), 400);
    poll(&mut checker, &fake, &[]).await;
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.paged, progress.refused, &progress.history), (false, false, &None), "its verdicts withdrawn");
    assert!(raised(&mut alerts, "alert").is_empty(), "not paged under rule set 2 before its checks find it false");
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1, "the page ends");
}

#[tokio::test]
async fn a_refused_quote_waiting_behind_a_busy_checkpoint_is_no_longer_refused() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-refusal-waits");
    let fake = Fake::holding(&[5]);
    *fake.refuses.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects[0].progress.refused);
    assert!(raised(&mut alerts, "alert").contains(&"watch_quote_challenge_refused".to_owned()));
    // Another account has challenged a quote of the same checkpoint, so the refused challenge waits behind it.
    let taken = Progress { taken_since: Some(NOW), covered: Some(id(5)), ..judged(4, false).progress };
    let other = Suspect { progress: taken, ..judged(4, false) };
    fake.open_of(&other);
    checker.suspects.push(other);
    poll(&mut checker, &fake, &[]).await;
    assert!(!checker.suspects[0].progress.refused, "no refusal read at this poll");
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent while the checkpoint is busy");
    assert_eq!(resolved(&mut resolutions, "watch_quote_challenge_refused").len(), 1, "its warning ends");
}

#[tokio::test]
async fn a_refusal_kept_from_an_earlier_run_ends_where_no_challenge_is_tried() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-refusal-unchallenged");
    let fake = Fake::holding(&[5]);
    // The earlier run's challenger was refused. This run has no challenger.
    let mut checker = checker(&dir, false);
    checker
        .suspects
        .push(Suspect { progress: Progress { refused: true, ..judged(3, true).progress }, ..judged(3, true) });
    poll(&mut checker, &fake, &[5]).await;
    poll(&mut checker, &fake, &[5]).await;
    assert!(!checker.suspects[0].progress.refused, "no refusal read");
    assert!(!raised(&mut alerts, "alert").contains(&"watch_quote_challenge_refused".to_owned()));
    assert_eq!(resolved(&mut resolutions, "watch_quote_challenge_refused").len(), 1);
}

#[tokio::test]
async fn a_refusal_ends_at_a_poll_that_cannot_read_the_rule_set() {
    let (_guard, _alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-refusal-unread-rules");
    let fake = Fake::holding(&[5]);
    *fake.refuses.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects[0].progress.refused);
    // The challenger is funded, and the rule set then fails to read.
    *fake.refuses.lock().unwrap() = false;
    *fake.rules_fail.lock().unwrap() = true;
    poll(&mut checker, &fake, &[]).await;
    assert!(!checker.suspects[0].progress.refused, "no refusal read at this poll");
    assert_eq!(resolved(&mut resolutions, "watch_quote_challenge_refused").len(), 1, "its warning ends");
    assert!(!KeptFile::in_dir(&dir).load().unwrap().suspects[0].progress.refused, "and the kept file says so");
}
