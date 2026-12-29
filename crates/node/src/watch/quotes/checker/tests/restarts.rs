//! What the check keeps and takes back across a restart, what waits for its window, and the vote it reads.

use engine_core::price::SourceQuote;

use super::*;
use crate::metrics::SourceLabel;
use crate::test_support::capture_alerts_and_resolutions;

#[tokio::test]
async fn a_restart_neither_pages_nor_challenges_a_quote_again() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-restart");
    let fake = Fake::holding(&[5]);
    let mut first = checker(&dir, true);
    first.suspects.push(judged(3, false));
    poll(&mut first, &fake, &[5]).await;
    assert_eq!((raised(&mut alerts, "alert"), fake.challenged()), (vec!["watch_quote_false".to_owned()], vec![3]));
    drop(first);
    let mut again = checker(&dir, true);
    poll(&mut again, &fake, &[5]).await;
    assert!(raised(&mut alerts, "alert").is_empty(), "not paged again");
    assert_eq!(fake.challenged(), [3], "nor challenged again");
    assert_eq!(again.suspects[0].progress.taken_since, Some(NOW));
    // A watcher without a challenger keeps its page across a restart too.
    let dir = data_dir("watch-quotes-restart-paged");
    let mut first = checker(&dir, false);
    first.suspects.push(judged(4, false));
    poll(&mut first, &fake, &[5]).await;
    assert_eq!(raised(&mut alerts, "alert"), ["watch_quote_false"]);
    drop(first);
    let mut again = checker(&dir, false);
    poll(&mut again, &fake, &[5]).await;
    assert!(raised(&mut alerts, "alert").is_empty() && again.suspects[0].progress.paged);
}

#[tokio::test]
async fn a_quote_stamped_far_ahead_is_unchecked_at_once_and_holds_back_no_other() {
    let dir = data_dir("watch-quotes-ahead");
    let fake = Fake::holding(&[]);
    let mut checker = checker(&dir, false);
    let logged = |seq, stamp, ts, mid| Logged {
        seq,
        stamp,
        market: BTC,
        quote: SourceQuote { source: "coinbase".into(), mid: fixed(mid), ts, contract: None },
    };
    let crypto = Some(AssetClass::Crypto);
    checker.queue([
        (logged(8, TS, TS + 365 * 86_400_000, "101"), crypto),
        (logged(9, TS + 100_000, TS + 100_500, "101"), crypto),
        (logged(10, TS, TS, "101"), crypto),
    ]);
    poll(&mut checker, &fake, &[]).await;
    let coinbase = SourceLabel { market: BTC, source: "coinbase".into() };
    assert_eq!(checker.metrics.unchecked.get_or_create(&coinbase).get(), 1, "the quote a year ahead, at once");
    assert_eq!(checker.metrics.checked.get_or_create(&MarketLabel { market: BTC }).get(), 1, "the quote at TS");
    assert_eq!(checker.waiting.len(), 1, "the quote whose window is still open waits, though read first");
    // Past the most that wait, the soonest due is let go unchecked.
    checker.waiting = Waiting::with_cap(1);
    checker.queue([
        (logged(11, TS + 100_000, TS + 100_000, "101"), crypto),
        (logged(12, TS + 100_000, TS + 100_400, "101"), crypto),
    ]);
    assert_eq!((checker.waiting.len(), checker.metrics.unchecked.get_or_create(&coinbase).get()), (1, 2));
}

#[tokio::test]
async fn a_source_left_unchecked_before_a_restart_resolves_once_quiet() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-unrecorded");
    let now = TS + 40_000;
    let unrecorded = |source: &str, last_ms| Unrecorded { market: BTC, source: source.into(), last_ms };
    let kept = Kept {
        suspects: Vec::new(),
        unrecorded: vec![unrecorded("okx", now - 600_001), unrecorded("bitstamp", now - 60_000)],
    };
    KeptFile::in_dir(&dir).save(&kept).unwrap();
    let mut checker = checker(&dir, false);
    poll(&mut checker, &Fake::holding(&[]), &[]).await;
    let resolved = resolutions.try_recv().expect("a resolution");
    assert_eq!((resolved["alert_resolved"].as_str(), resolved["source"].as_str()), ("watch_source_unchecked", "okx"));
    let open = alerts.try_recv().expect("a warning");
    assert_eq!((open["alert"].as_str(), open["source"].as_str()), ("watch_source_unchecked", "bitstamp"));
    let left = KeptFile::in_dir(&dir).load().unwrap().unrecorded;
    assert_eq!(left, [unrecorded("bitstamp", now - 60_000)], "kept until it too is quiet");
}

#[test]
fn the_kept_file_keeps_what_it_is_given_whole() {
    let dir = scratch_dir("watch-quotes-kept");
    std::fs::create_dir_all(&dir).unwrap();
    let file = KeptFile::in_dir(&dir);
    assert_eq!(file.load().unwrap(), Kept::default(), "nothing kept yet");
    let mut suspect = judged(3, true);
    suspect.progress = Progress { covered: Some(5), landed: Some(NOW), refused: true, ..suspect.progress };
    let kept =
        Kept { suspects: vec![suspect], unrecorded: vec![Unrecorded { market: 1, source: "okx".into(), last_ms: 7 }] };
    file.save(&kept).unwrap();
    assert_eq!(file.load().unwrap(), kept);
    std::fs::write(dir.join("quotes.json"), b"{\"suspects\":[],\"other\":1}").unwrap();
    assert!(file.load().is_err(), "a file holding what the check does not keep is refused");
}

#[tokio::test]
async fn a_price_vote_over_another_store_stops_the_check() {
    let dir = data_dir("watch-quotes-store");
    let fake = Fake::holding(&[]);
    let other = Address::repeat_byte(0x99);
    *fake.store.lock().unwrap() = Some(other);
    let mut checker = checker(&dir, false);
    let error = checker.poll(&fake, (AT, NOW), &[]).await.expect_err("another store's vote");
    let text = format!("{error:#}");
    assert!(text.contains(&other.to_string()) && text.contains(&vault_store().to_string()), "{text}");
}
