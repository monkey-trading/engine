use engine_core::price::SourceQuote;
use engine_core::types::AssetClass;
use serde_json::json;

use super::*;
use crate::test_support::scratch_dir;
use crate::vote::SourcesSection;
use crate::vote::tests::sources::{coinbase, coinbase_trade, public};
use crate::vote::tests::{BTC, TS, fixed, node_config};

/// The deployment's crypto tolerance and window, under rule set 1.
fn rules() -> Rules {
    Rules { version: 1, window_secs: 30, tolerance_bps: [5, 10, 10, 10, 10, 10, 10, 15] }
}

fn logged(source: &str, mid: &str) -> Logged {
    let quote = SourceQuote { source: source.into(), mid: fixed(mid), ts: TS, contract: None };
    Logged { seq: 7, stamp: TS, market: BTC, quote }
}

/// A record whose Coinbase BTC series reads 100 a second before the quote, 101 at its time and 102 a second after.
fn record() -> Record {
    let mut record = Record::new(3_600_000);
    let key = SeriesKey { source: "coinbase".into(), market: BTC, contract: None };
    record.declare(key.clone());
    for (ts, mid) in [(TS - 1_000, "100"), (TS, "101"), (TS + 1_500, "102")] {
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
    assert_eq!(first(&record, &logged("kraken", "101"), crypto, &rules()), First::Unrecorded);
    let late =
        Logged { quote: SourceQuote { ts: TS + 3_600_000, ..logged("coinbase", "101").quote }, ..logged("", "1") };
    assert_eq!(first(&record, &late, crypto, &rules()), First::NoBook);
    assert_eq!(first(&record, &logged("coinbase", "101"), None, &rules()), First::NoClass);
}

#[test]
fn a_quote_inside_the_record_within_its_tolerance_is_inside_and_its_distance_from_the_book_is_counted() {
    let crypto = Some(AssetClass::Crypto);
    assert_eq!(first(&record(), &logged("coinbase", "101"), crypto, &rules()), First::Inside { difference_bps: 0 });
    // 0.1 above the range's top of 102 is about 10 bps, inside crypto's 15, and about 108 bps above the book of 101.
    assert_eq!(first(&record(), &logged("coinbase", "102.1"), crypto, &rules()), First::Inside { difference_bps: 108 });
}

#[test]
fn a_quote_past_its_tolerance_of_the_record_is_a_suspect_naming_what_a_challenge_names() {
    let First::Outside { difference_bps, suspect } =
        first(&record(), &logged("coinbase", "102.5"), Some(AssetClass::Crypto), &rules())
    else {
        panic!("102.5 is 24 bps above the record's 102");
    };
    assert_eq!(difference_bps, 148);
    assert_eq!(
        suspect,
        Suspect {
            seq: 7,
            market: BTC,
            source: "coinbase".into(),
            mid: "102.5".into(),
            ts: u64::try_from(TS).unwrap(),
            contract: None,
            rules_version: 1,
            window_from: TS - 30_000,
            window_to: TS + 30_000,
            tolerance_bps: 15,
            record: ("100".into(), "102".into()),
        }
    );
}

#[tokio::test]
async fn the_second_check_judges_a_suspect_on_the_published_history_by_its_tolerance() {
    // Coinbase's trades in the window run from 100,000 to 101,499.
    let (url, _) = coinbase((0..1_500).map(coinbase_trade).collect(), json!({})).await;
    let sources = Sources::open(&SourcesSection { coinbase: public(&url), ..SourcesSection::default() }).unwrap();
    let venues = crate::vote::load_venues(&node_config(&scratch_dir("watch-quotes-second"))).unwrap();
    let suspect = |mid: &str| Suspect {
        seq: 7,
        market: BTC,
        source: "coinbase".into(),
        mid: mid.into(),
        ts: u64::try_from(TS).unwrap(),
        contract: None,
        rules_version: 1,
        window_from: TS - 30_000,
        window_to: TS + 30_000,
        tolerance_bps: 15,
        record: ("1".into(), "1".into()),
    };
    assert!(matches!(second(&sources, &venues, &suspect("102000")).await.unwrap(), Second::Outside(_)));
    assert!(matches!(second(&sources, &venues, &suspect("101600")).await.unwrap(), Second::Inside(_)));
    let elsewhere = Suspect { market: 99, ..suspect("102000") };
    assert_eq!(
        second(&sources, &venues, &elsewhere).await.unwrap(),
        Second::Unjudged("no product of the source for the market")
    );
    let unread = Suspect { source: "kraken".into(), ..suspect("102000") };
    assert_eq!(
        second(&sources, &venues, &unread).await.unwrap(),
        Second::Unjudged("a venue whose history the watcher does not read")
    );
}
