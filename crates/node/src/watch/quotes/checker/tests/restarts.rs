//! What the check keeps and takes back across a restart, what waits for its window, how many suspects it keeps, and the
//! vote it reads.

use engine_core::price::SourceQuote;

use super::*;
use crate::metrics::SourceLabel;
use crate::test_support::capture_alerts_and_resolutions;

#[tokio::test]
async fn a_restart_challenges_no_quote_again_and_ends_the_page_an_earlier_run_left_once_the_chain_shows_it() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-restart");
    let fake = Fake::holding(&[5]);
    let mut first = checker(&dir, true);
    first.suspects.push(judged(3, false));
    poll(&mut first, &fake, &[5]).await;
    assert_eq!((raised(&mut alerts, "alert"), fake.challenged()), (vec!["watch_quote_false".to_owned()], vec![3]));
    drop(first);
    let mut again = checker(&dir, true);
    poll(&mut again, &fake, &[]).await;
    assert!(raised(&mut alerts, "alert").is_empty(), "challenged, so not paged again");
    assert_eq!(fake.challenged(), [3], "nor challenged again");
    assert_eq!(again.suspects[0].progress.taken_since, Some(NOW));
    assert_eq!(resolved(&mut resolutions, "watch_quote_false").len(), 1, "the earlier run's page ends");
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
    let unrecorded =
        |source: &str, last_ms, resolved_ms| Unrecorded { market: BTC, source: source.into(), last_ms, resolved_ms };
    let kept = Kept {
        suspects: Vec::new(),
        unrecorded: vec![
            unrecorded("okx", now - 600_001, None),
            unrecorded("bitstamp", now - 60_000, None),
            unrecorded("kraken", now - 87_000_000, Some(now - 86_400_001)),
        ],
    };
    KeptFile::in_dir(&dir).save(&kept).unwrap();
    let mut checker = checker(&dir, false);
    poll(&mut checker, &Fake::holding(&[]), &[]).await;
    let quiet = resolved(&mut resolutions, "watch_source_unchecked");
    assert_eq!(quiet.iter().map(|alert| alert["source"].as_str()).collect::<Vec<_>>(), ["okx"]);
    let open = alerts.try_recv().expect("a warning");
    assert_eq!((open["alert"].as_str(), open["source"].as_str()), ("watch_source_unchecked", "bitstamp"));
    let left = KeptFile::in_dir(&dir).load().unwrap().unrecorded;
    let expected = [unrecorded("bitstamp", now - 60_000, None), unrecorded("okx", now - 600_001, Some(now))];
    assert_eq!(
        left, expected,
        "the one resolved now kept, marked resolved, the other until it too is quiet, and none a day on"
    );
}

#[test]
fn the_kept_file_keeps_what_it_is_given_whole() {
    let dir = scratch_dir("watch-quotes-kept");
    std::fs::create_dir_all(&dir).unwrap();
    let file = KeptFile::in_dir(&dir);
    assert_eq!(file.load().unwrap(), Kept::default(), "nothing kept yet");
    let mut suspect = judged(3, true);
    let progress = suspect.progress;
    suspect.progress = Progress {
        covered: Some(id(5)),
        challenge: Some(4),
        landed: Some(NOW),
        refused: true,
        history_tried_ms: Some(9),
        ..progress
    };
    let kept = Kept {
        suspects: vec![suspect],
        unrecorded: vec![Unrecorded { market: 1, source: "okx".into(), last_ms: 7, resolved_ms: Some(9) }],
    };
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
    let mut found = Judged::open(&dir).unwrap();
    let error = checker.poll(&fake, (AT, NOW), &mut found).await.expect_err("another store's vote");
    let text = format!("{error:#}");
    assert!(text.contains(&other.to_string()) && text.contains(&vault_store().to_string()), "{text}");
}

#[tokio::test]
async fn the_suspects_of_a_market_and_source_are_capped_and_those_past_it_counted_unchecked() {
    let dir = data_dir("watch-quotes-capped");
    let mut checker = checker(&dir, false);
    let quote = SourceQuote { source: "coinbase".into(), mid: fixed("102.5"), ts: TS, contract: None };
    let outside = |seq| (Logged { seq, stamp: TS, market: BTC, quote: quote.clone() }, Some(AssetClass::Crypto));
    checker.queue((100..100 + MAX_PER_SOURCE as u64 + 6).map(outside));
    // Before the quotes' published history is out, so each suspect waits for it.
    poll_at(&mut checker, &Fake::holding(&[]), (TS as u64 + 40_000) / 1_000, &[]).await;
    let coinbase = SourceLabel { market: BTC, source: "coinbase".into() };
    let unchecked = checker.metrics.unchecked.get_or_create(&coinbase).get();
    assert_eq!((checker.suspects.len(), unchecked), (MAX_PER_SOURCE, 6), "the rest counted unchecked");
    assert_eq!(KeptFile::in_dir(&dir).load().unwrap().suspects.len(), MAX_PER_SOURCE, "kept");
}

#[test]
fn the_suspects_kept_in_all_are_capped_and_a_quote_kept_already_is_found_by_its_name() {
    let mut suspects = Suspects::default();
    let of =
        |at: usize| Suspect { seq: at as u64, source: format!("source-{}", at / MAX_PER_SOURCE), ..judged(3, true) };
    assert!((0..MAX_SUSPECTS).all(|at| suspects.add(of(at)) == Added::New));
    assert_eq!(suspects.add(of(MAX_SUSPECTS)), Added::Full, "past the most in all");
    assert_eq!(suspects.add(of(0)), Added::Known, "one kept already");
    assert_eq!(suspects.len(), MAX_SUSPECTS);
}
