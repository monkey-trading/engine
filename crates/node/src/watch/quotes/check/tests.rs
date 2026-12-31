use engine_core::price::SourceQuote;
use engine_core::types::AssetClass;
use serde_json::json;

use super::*;
use crate::test_support::scratch_dir;
use crate::vote::SourcesSection;
use crate::vote::tests::sources::{coinbase, coinbase_trade, public};
use crate::vote::tests::{BTC, TS, fixed, node_config};

/// Returns rule set 1, with the deployment's crypto tolerance and window.
fn rules() -> Rules {
    Rules { version: 1, window_secs: 30, tolerance_bps: [5, 10, 10, 10, 10, 10, 10, 15] }
}

/// The agreed block's time, in seconds, at which the tests find suspects.
const FOUND: u64 = 1_797_517_900;

/// Returns the suspect that the first check finds of a Coinbase quote at `mid`, under rule set 1.
fn suspect_at(mid: &str) -> Suspect {
    Suspect {
        seq: 7,
        market: BTC,
        source: "coinbase".into(),
        mid: mid.into(),
        ts: u64::try_from(TS).unwrap(),
        contract: None,
        class: AssetClass::Crypto,
        rules_version: 1,
        window_from: TS - 30_000,
        window_to: TS + 30_000,
        tolerance_bps: 15,
        record: ("100".into(), "102".into()),
        found_at: FOUND,
        progress: Progress::default(),
    }
}

fn logged(source: &str, mid: &str) -> Logged {
    let quote = SourceQuote { source: source.into(), mid: fixed(mid), ts: TS, contract: None };
    Logged { seq: 7, stamp: TS, market: BTC, quote }
}

/// Returns a record whose Coinbase BTC series reads 100 from before the quote's window until a second before the
/// quote. The series reads 101 at the quote's time and 102 a second and a half after.
fn record() -> Record {
    let mut record = Record::new(3_600_000);
    let key = SeriesKey { source: "coinbase".into(), market: BTC, contract: None };
    record.declare(key.clone());
    for (ts, mid) in [(TS - 40_000, "100"), (TS - 1_000, "100"), (TS, "101"), (TS + 1_500, "102")] {
        record.insert(&key, fixed(mid), ts);
    }
    record
}

#[test]
fn a_rule_set_spans_its_window_either_side_and_gives_each_class_its_tolerance() {
    assert_eq!(rules().window(TS), Window { from: TS - 30_000, to: TS + 30_000 });
    assert_eq!((rules().tolerance(AssetClass::Crypto), rules().tolerance(AssetClass::Fx)), (15, 5));
}

#[test]
fn the_first_check_tells_an_unrecorded_source_an_empty_window_and_an_unknown_class_apart() {
    let (record, crypto) = (record(), Some(AssetClass::Crypto));
    assert_eq!(first(&record, &logged("kraken", "101"), crypto, &rules(), FOUND), First::Unrecorded);
    let late =
        Logged { quote: SourceQuote { ts: TS + 3_600_000, ..logged("coinbase", "101").quote }, ..logged("", "1") };
    assert_eq!(first(&record, &late, crypto, &rules(), FOUND), First::NoBook);
    assert_eq!(first(&record, &logged("coinbase", "101"), None, &rules(), FOUND), First::NoClass);
}

#[test]
fn a_quote_inside_the_record_within_its_tolerance_is_inside_and_its_distance_from_the_book_is_counted() {
    let crypto = Some(AssetClass::Crypto);
    let inside = |mid| first(&record(), &logged("coinbase", mid), crypto, &rules(), FOUND);
    assert_eq!(inside("101"), First::Inside { difference_bps: Some(0) });
    // A quote 0.1 above the range's top of 102 is about 10 bps outside the range, within crypto's tolerance of 15 bps.
    // The quote lies about 108 bps above the book of 101.
    assert_eq!(inside("102.1"), First::Inside { difference_bps: Some(108) });
    // A quote before the record's first book has no book at or before its time. The first check therefore gives no
    // distance.
    let early = Logged { quote: SourceQuote { ts: TS - 40_500, ..logged("coinbase", "100").quote }, ..logged("", "1") };
    assert_eq!(first(&record(), &early, crypto, &rules(), FOUND), First::Inside { difference_bps: None });
}

#[test]
fn a_quote_past_its_tolerance_of_the_record_is_a_suspect_naming_what_a_challenge_names() {
    let First::Outside { difference_bps, suspect } =
        first(&record(), &logged("coinbase", "102.5"), Some(AssetClass::Crypto), &rules(), FOUND)
    else {
        panic!("102.5 is about 49 bps above the record's 102");
    };
    assert_eq!(difference_bps, Some(148));
    assert_eq!(*suspect, suspect_at("102.5"));
    assert_eq!(suspect.named().contract, "", "no contract named as the empty code");
}

#[test]
fn a_new_rule_set_moves_a_suspect_by_its_class_and_lets_it_go_once_the_record_puts_it_inside() {
    let record = record();
    let with = |version, window_secs, crypto| {
        let mut tolerance_bps = rules().tolerance_bps;
        tolerance_bps[AssetClass::Crypto as usize] = crypto;
        Rules { version, window_secs, tolerance_bps }
    };
    let judged = || Suspect {
        progress: Progress { history: Some(("100".into(), "101".into())), ..Progress::default() },
        ..suspect_at("102.5")
    };
    let mut same = judged();
    assert_eq!(rebase(&record, &mut same, &rules()), Rebased::Unchanged);
    assert_eq!(rebase(&record, &mut same, &with(2, 30, 15)), Rebased::Unchanged, "a new version, the same rules");
    assert_eq!((same.rules_version, same.progress.history.is_some()), (2, true), "its history still judges it");
    // A quote of 102.5 lies about 49 bps above the record's 102. It is inside a tolerance of 50 bps, and outside one of
    // 20 bps.
    assert_eq!(rebase(&record, &mut judged(), &with(2, 30, 50)), Rebased::Inside);
    let mut moved = judged();
    assert_eq!(rebase(&record, &mut moved, &with(2, 30, 20)), Rebased::Moved);
    assert_eq!((moved.tolerance_bps, moved.progress.history.clone()), (20, None), "judged on its history again");
    let mut wider = judged();
    assert_eq!(rebase(&record, &mut wider, &with(3, 60, 15)), Rebased::Moved);
    assert_eq!((wider.window_from, wider.window_to, wider.published_at()), (TS - 60_000, TS + 60_000, TS + 360_000));
    let mut fx = Suspect { class: AssetClass::Fx, ..judged() };
    rebase(&record, &mut fx, &with(2, 30, 50));
    assert_eq!(fx.tolerance_bps, 5, "by the class it was judged under");
}

#[test]
fn a_suspect_is_judged_again_on_its_stored_range_under_its_own_window_and_on_the_record_under_a_new_one() {
    // The record holds no book of the quote's window, as after a start.
    let empty = Record::new(3_600_000);
    let with = |window_secs, crypto| {
        let mut tolerance_bps = rules().tolerance_bps;
        tolerance_bps[AssetClass::Crypto as usize] = crypto;
        Rules { version: 2, window_secs, tolerance_bps }
    };
    // The stored range of 100 to 102 puts a quote of 102.5, about 49 bps above it, inside 50 bps and outside 20 bps.
    assert_eq!(rebase(&empty, &mut suspect_at("102.5"), &with(30, 50)), Rebased::Inside);
    assert_eq!(recheck(&empty, &mut suspect_at("102.5"), &with(30, 50)), Rebased::Inside, "a decision made again");
    let mut outside = suspect_at("102.5");
    assert_eq!(rebase(&empty, &mut outside, &with(30, 20)), Rebased::Moved);
    assert_eq!(outside.record, ("100".to_owned(), "102".to_owned()), "the stored range kept");
    // The stored range says nothing of a new window, and the empty record holds no book of it.
    assert_eq!(rebase(&empty, &mut suspect_at("102.5"), &with(60, 50)), Rebased::Unjudged);
    assert_eq!(rebase(&record(), &mut suspect_at("102.5"), &with(60, 50)), Rebased::Inside, "a record that holds it");
}

#[tokio::test]
async fn the_second_check_judges_a_suspect_on_the_published_history_by_its_tolerance() {
    // Coinbase's trades in the window run from 100,000 to 101,499.
    let (url, _) = coinbase((0..1_500).map(coinbase_trade).collect(), json!({})).await;
    let sources = Sources::open(&SourcesSection { coinbase: public(&url), ..SourcesSection::default() }).unwrap();
    let venues = crate::vote::load_venues(&node_config(&scratch_dir("watch-quotes-second"))).unwrap();
    let suspect = suspect_at;
    // The closure makes the history read that the checker makes, then judges what the read gives.
    let checked = async |suspect: &Suspect| match history_of(&sources, &venues, suspect) {
        Err(unjudged) => unjudged,
        Ok(product) => second(suspect, sources.reference(&product, suspect.window()).await.unwrap()).unwrap(),
    };
    assert!(matches!(checked(&suspect("102000")).await, Second::Outside(_)));
    assert!(matches!(checked(&suspect("101600")).await, Second::Inside(_)));
    let elsewhere = Suspect { market: 99, ..suspect("102000") };
    assert_eq!(checked(&elsewhere).await, Second::Unjudged("no product of the source for the market"));
    let unread = Suspect { source: "kraken".into(), ..suspect("102000") };
    assert_eq!(checked(&unread).await, Second::Unjudged("a venue whose history the watcher does not read"));
    assert_eq!(second(&suspect("102000"), None).unwrap(), Second::Unjudged("no published price in the window"));
}
