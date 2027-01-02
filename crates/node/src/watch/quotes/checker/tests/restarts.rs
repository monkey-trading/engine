//! These tests cover what the check stores and reads back across a restart, and what waits for its window. They also
//! check how many suspects and unrecorded sources the check stores, and the vote that it reads.

use engine_core::price::SourceQuote;

use super::*;
use crate::metrics::SourceLabel;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::quotes::unchecked::{MAX_UNRECORDED, OTHER};

/// Returns the label of `market` and `source`.
fn label(market: impl ToString, source: &str) -> SourceLabel {
    SourceLabel { market: market.to_string(), source: source.to_owned() }
}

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
    let coinbase = label(BTC, "coinbase");
    assert_eq!(checker.metrics.unchecked.get_or_create(&coinbase).get(), 1, "the quote a year ahead, at once");
    assert_eq!(checker.metrics.checked.get_or_create(&MarketLabel { market: BTC }).get(), 1, "the quote at TS");
    assert_eq!(checker.waiting.len(), 1, "the quote whose window is still open waits, though read first");
    // Past the most quotes that wait, the soonest due quote is let go unchecked.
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
        ..Kept::default()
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
        unrecorded_other: Some(Unchecked { last_ms: 8, resolved_ms: None }),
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
async fn the_suspects_of_a_market_and_source_are_capped_and_those_past_it_counted_unchecked_and_paged() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-capped");
    let mut checker = checker(&dir, false);
    let quote = SourceQuote { source: "coinbase".into(), mid: fixed("102.5"), ts: TS, contract: None };
    let outside = |seq| (Logged { seq, stamp: TS, market: BTC, quote: quote.clone() }, Some(AssetClass::Crypto));
    checker.queue((100..100 + MAX_PER_SOURCE as u64 + 6).map(outside));
    // The poll comes before the quotes' published history is out, so each suspect waits for it.
    poll_at(&mut checker, &Fake::holding(&[]), (TS as u64 + 40_000) / 1_000, &[]).await;
    let coinbase = label(BTC, "coinbase");
    let unchecked = checker.metrics.unchecked.get_or_create(&coinbase).get();
    assert_eq!((checker.suspects.len(), unchecked), (MAX_PER_SOURCE, 6), "the rest counted unchecked");
    assert_eq!(KeptFile::in_dir(&dir).load().unwrap().suspects.len(), MAX_PER_SOURCE, "kept");
    let dropped: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"] == "watch_quotes_dropped")
        .collect();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert!(dropped[0]["message"].starts_with("6 quotes from coinbase for market 1"), "{}", dropped[0]["message"]);
    poll_at(&mut checker, &Fake::holding(&[]), (TS as u64 + 40_000) / 1_000, &[]).await;
    assert_eq!(resolved(&mut resolutions, "watch_quotes_dropped").len(), 1, "resolved by a poll that drops none");
}

#[test]
fn the_suspects_kept_in_all_are_capped_and_a_quote_kept_already_is_found_by_its_name() {
    let mut suspects = Suspects::default();
    let of =
        |at: usize| Suspect { seq: at as u64, source: format!("source-{}", at / MAX_PER_SOURCE), ..judged(3, true) };
    assert!((0..MAX_SUSPECTS).all(|at| suspects.add(of(at)) == Added::New));
    assert_eq!(suspects.add(of(MAX_SUSPECTS)), Added::Full, "past the most in all, and no nearer than any kept");
    assert_eq!(suspects.add(of(0)), Added::Known, "one kept already");
    // A suspect further outside takes the place of a nearer one, in a source of its own.
    let far = Suspect { mid: "110".into(), ..of(MAX_SUSPECTS + MAX_PER_SOURCE) };
    let Added::Displaced(nearer) = suspects.add(far) else { panic!("kept in a nearer one's place") };
    assert_eq!(nearer.mid, "102.5");
    assert_eq!(suspects.len(), MAX_SUSPECTS);
    assert!(suspects.iter().any(|suspect| suspect.mid == "110"));
}

#[tokio::test]
async fn the_sources_not_recorded_are_kept_and_labelled_within_a_bound_and_the_rest_counted_as_other() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-unrecorded-bound");
    let mut checker = checker(&dir, false);
    let logged = |source: String, market, ts| Logged {
        seq: 100,
        stamp: TS,
        market,
        quote: SourceQuote { source, mid: fixed("101"), ts, contract: None },
    };
    let listed = Some(AssetClass::Crypto);
    // The quotes name more sources for a listed market than are named one by one. They also name one source for a
    // market that nothing names. A quote of an unknown source is stamped a year ahead.
    let sources = (0..MAX_UNRECORDED + 6).map(|at| (logged(format!("venue-{at}"), BTC, TS), listed));
    let unlisted = (logged("venue-0".into(), 999, TS), None);
    let ahead = (logged("venue-x".into(), 998, TS + 365 * 86_400_000), None);
    checker.queue(sources.chain([unlisted, ahead]));
    poll(&mut checker, &Fake::holding(&[]), &[]).await;
    let count = |market: &dyn ToString, source: &str| {
        checker.metrics.unchecked.get_or_create(&label(market.to_string(), source)).get()
    };
    assert_eq!(count(&BTC, "venue-0"), 1, "named one by one");
    assert_eq!(count(&OTHER, OTHER), 8, "the sources past the bound, the unlisted market and the quote ahead");
    let kept = KeptFile::in_dir(&dir).load().unwrap();
    assert_eq!(kept.unrecorded.len(), MAX_UNRECORDED);
    assert_eq!(kept.unrecorded_other.map(|other| other.resolved_ms), Some(None), "other kept, standing");
    let warned: BTreeSet<(String, String)> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"] == "watch_source_unchecked")
        .map(|alert| (alert["market"].clone(), alert["source"].clone()))
        .collect();
    assert_eq!(warned.len(), MAX_UNRECORDED + 1, "one episode each, and one for other");
    assert!(warned.contains(&(OTHER.to_owned(), OTHER.to_owned())));
}

#[tokio::test]
async fn a_quote_both_checks_found_false_keeps_its_place_and_its_page_past_the_cap() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-confirmed-kept");
    let mut checker = checker(&dir, false);
    // The false quote at seq 3 lies nearer the record than the unconfirmed suspects that fill the rest of its market
    // and source.
    checker.suspects.push(judged(3, true));
    let unconfirmed = |seq| Suspect { seq, mid: "104".into(), progress: Progress::default(), ..judged(3, false) };
    checker.suspects.extend((100..99 + MAX_PER_SOURCE as u64).map(unconfirmed));
    // A new quote lies further out than the false one, and nearer than the rest.
    let quote = SourceQuote { source: "coinbase".into(), mid: fixed("103"), ts: TS, contract: None };
    checker.queue([(Logged { seq: 300, stamp: TS, market: BTC, quote }, Some(AssetClass::Crypto))]);
    poll_at(&mut checker, &Fake::holding(&[]), (TS as u64 + 40_000) / 1_000, &[]).await;
    assert!(checker.suspects.iter().any(|suspect| suspect.seq == 3), "the false quote kept");
    assert!(!checker.suspects.iter().any(|suspect| suspect.seq == 300), "the new one let go");
    assert!(raised(&mut alerts, "alert").contains(&"watch_quote_false".to_owned()), "its page stands");
    assert!(resolved(&mut resolutions, "watch_quote_false").is_empty());
}

#[test]
fn a_quote_a_fraction_of_a_basis_point_further_outside_takes_a_nearer_ones_place() {
    let mut suspects = Suspects::default();
    // Against the record's 102, a quote of 102.155 lies 15.2 bps outside, and one of 102.159 lies 15.6 bps outside.
    // Both are 15 bps in whole basis points.
    let of = |seq, mid: &str| Suspect { seq, mid: mid.into(), progress: Progress::default(), ..judged(3, false) };
    assert!((0..MAX_PER_SOURCE as u64).all(|seq| suspects.add(of(seq, "102.155")) == Added::New));
    let Added::Displaced(nearer) = suspects.add(of(100, "102.159")) else { panic!("kept in a nearer one's place") };
    assert_eq!(nearer.mid, "102.155");
}

#[tokio::test]
async fn a_source_forgotten_a_day_after_its_warning_resolves_takes_its_label_out_of_the_metric() {
    let dir = data_dir("watch-quotes-unrecorded-label");
    let clock = Arc::new(TestClock::at(TS + 40_000));
    let sources = Sources::open(&crate::vote::SourcesSection::default()).unwrap();
    let mut checker = checker_clocked(&dir, false, sources, clock.clone());
    let quote = SourceQuote { source: "venue-0".into(), mid: fixed("101"), ts: TS, contract: None };
    checker.queue([(Logged { seq: 100, stamp: TS, market: BTC, quote }, Some(AssetClass::Crypto))]);
    let fake = Fake::holding(&[]);
    poll(&mut checker, &fake, &[]).await;
    let venue = label(BTC, "venue-0");
    assert_eq!(checker.metrics.unchecked.get(&venue).map(|counter| counter.get()), Some(1));
    clock.advance(std::time::Duration::from_millis(600_001));
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.metrics.unchecked.get(&venue).is_some(), "kept while resolved, for a day");
    clock.advance(std::time::Duration::from_millis(86_400_001));
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.metrics.unchecked.get(&venue).is_none(), "the label goes with the source");
    assert!(KeptFile::in_dir(&dir).load().unwrap().unrecorded.is_empty());
}

#[tokio::test]
async fn a_suspect_found_before_a_run_stops_on_a_checkpoint_read_is_kept_across_the_restart() {
    let dir = data_dir("watch-quotes-found-kept");
    let fake = Fake::holding(&[5]);
    let mut first = checker(&dir, false);
    let quote = SourceQuote { source: "coinbase".into(), mid: fixed("102.5"), ts: TS, contract: None };
    first.queue([(Logged { seq: 3, stamp: TS, market: BTC, quote }, Some(AssetClass::Crypto))]);
    first.read_listings();
    let mut found = Judged::open(&dir).unwrap();
    found.note((5, root(5)), Judgment::Agrees { prefix: prefix(5) }, NOW);
    // The read of the checkpoint over the new suspect waits, and the run stops there.
    *fake.stalls.lock().unwrap() = true;
    let stopped =
        tokio::time::timeout(std::time::Duration::from_millis(300), first.poll(&fake, (AT, NOW), &mut found)).await;
    assert!(stopped.is_err(), "the poll waits on the read");
    drop(first);
    let again = checker(&dir, false);
    let seqs: Vec<u64> = again.suspects.iter().map(|suspect| suspect.seq).collect();
    assert_eq!(seqs, [3], "the quote the first check found outside is kept, though the copy's read is past it");
}

#[tokio::test]
async fn a_source_forgotten_keeps_its_label_while_a_series_the_watcher_records_shares_its_market_and_source() {
    let dir = data_dir("watch-quotes-unrecorded-shared-label");
    let clock = Arc::new(TestClock::at(TS + 40_000));
    let sources = Sources::open(&crate::vote::SourcesSection::default()).unwrap();
    let mut checker = checker_clocked(&dir, false, sources, clock.clone());
    // The quotes are of a contract of Coinbase's BTC that the record does not hold, and of the held series with no book
    // near the quote.
    let quote = |contract: Option<&str>, ts| SourceQuote {
        source: "coinbase".into(),
        mid: fixed("101"),
        ts,
        contract: contract.map(str::to_owned),
    };
    let logged = |seq, quote| (Logged { seq, stamp: TS, market: BTC, quote }, Some(AssetClass::Crypto));
    checker.queue([logged(100, quote(Some("BTC-0326"), TS)), logged(101, quote(None, TS - 7_200_000))]);
    let fake = Fake::holding(&[]);
    poll(&mut checker, &fake, &[]).await;
    let coinbase = label(BTC, "coinbase");
    assert_eq!(checker.metrics.unchecked.get(&coinbase).map(|counter| counter.get()), Some(2), "one label for both");
    clock.advance(std::time::Duration::from_millis(600_001));
    poll(&mut checker, &fake, &[]).await;
    clock.advance(std::time::Duration::from_millis(86_400_001));
    poll(&mut checker, &fake, &[]).await;
    assert!(KeptFile::in_dir(&dir).load().unwrap().unrecorded.is_empty(), "the source not recorded is forgotten");
    assert_eq!(
        checker.metrics.unchecked.get(&coinbase).map(|counter| counter.get()),
        Some(2),
        "the recorded series keeps the label and its count"
    );
}
