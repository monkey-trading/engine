use std::sync::Arc;

use engine_core::command::{Command, Sequenced};
use tokio::sync::watch;

use super::*;
use crate::history::derived::{DerivedRows, Deriver};
use crate::log::{CommandEntry, LogEntry, Manifest, SegmentedLog};
use crate::test_support::scratch_dir;

const WEEK: Millis = 7 * 24 * 3_600_000;

#[test]
fn a_listing_is_kept_with_its_place_in_the_log_across_a_restart() {
    let dir = scratch_dir("binary-terms-restart");
    let terms = BinaryTerms::open(&dir, WEEK);
    assert_eq!((terms.through(), terms.get(7)), (None, None));
    terms.fold(5, &[Event::AdminApplied, listed(7, 100)]);
    terms.fold(6, &[Event::AdminApplied]);
    let question = terms.get(7).expect("listed");
    assert_eq!((question.underlying, question.strike, question.expiry_ms), (1, Fixed::from_int(100), 1_000));
    assert_eq!(question.listed, Some(Offset { seq: 5, index: 1 }));
    assert_eq!(terms.through(), Some(6));
    drop(terms);
    // Only a listing or a marker is written, so a restart reads from the last of them again.

    let again = BinaryTerms::open(&dir, WEEK);
    assert_eq!(again.get(7), Some(question), "the listing outlives the process");
    assert_eq!(again.through(), Some(5), "so does how far the log was read, to the last line written");
}

#[test]
fn a_damaged_line_is_dropped_and_a_strike_long_past_is_forgotten() {
    let dir = scratch_dir("binary-terms-forget");
    let terms = BinaryTerms::open(&dir, WEEK);
    terms.fold(1, &[listed(7, 100)]);
    terms.fold(2, &[Event::BinaryListed(BinaryListed { expiry_ms: 3 * WEEK, market: 8, ..unlisted(100) })]);
    drop(terms);
    let mut text = std::fs::read_to_string(dir.join(FILE)).unwrap();
    text.push_str("{not json\n");
    std::fs::write(dir.join(FILE), text).unwrap();

    let again = BinaryTerms::open(&dir, WEEK);
    assert!(again.get(7).is_none(), "expired before the newest one's expiry less the retention and the lead");
    assert!(again.get(8).is_some());
    assert_eq!(again.through(), Some(2));
    let rewritten = BinaryTerms::open(&dir, WEEK);
    assert!(rewritten.get(7).is_none() && rewritten.get(8).is_some(), "the file was rewritten without it");
}

#[test]
fn a_deriver_names_each_command_once_and_reads_the_log_for_those_the_terms_missed() {
    let dir = scratch_dir("binary-terms-gap");
    let history = scratch_dir("binary-terms-gap-history");
    let entries: Vec<CommandEntry> = (0..6)
        .map(|seq| command(seq, if seq == 2 { vec![listed(7, 100)] } else { vec![Event::AdminApplied] }))
        .collect();
    let mut log =
        SegmentedLog::open(&dir, |_| Ok(())).unwrap().into_writer(100, watch::channel(Manifest::default()).0).unwrap();
    for entry in &entries {
        log.append(&LogEntry::Command(entry.clone())).unwrap();
    }
    log.flush().unwrap();

    let terms = Arc::new(BinaryTerms::open(&history, WEEK));
    let (_, manifest) = watch::channel(Manifest::default());
    let new = || Deriver::new(watch::channel(DerivedRows::default()).1, Some((dir.clone(), manifest.clone())));
    // The index takes seq 4 first, which the terms have never read: the listing at seq 2 comes from the log.
    new().with_terms(terms.clone()).rows(&entries[4]).unwrap();
    assert_eq!(terms.get(7).and_then(|question| question.listed), Some(Offset { seq: 2, index: 0 }));
    assert_eq!(terms.through(), Some(4));
    // A command the terms hold is not read again, and the next one follows it.
    new().with_terms(terms.clone()).rows(&entries[3]).unwrap();
    assert_eq!(terms.through(), Some(4));
    new().with_terms(terms.clone()).rows(&entries[5]).unwrap();
    assert_eq!(terms.through(), Some(5));
}

fn unlisted(strike: i64) -> BinaryListed {
    BinaryListed {
        market: 7,
        underlying: 1,
        kind: ExpiryKind::Daily,
        strike: Fixed::from_int(strike),
        expiry_ms: 1_000,
    }
}

fn listed(market: MarketId, strike: i64) -> Event {
    Event::BinaryListed(BinaryListed { market, ..unlisted(strike) })
}

fn command(seq: u64, events: Vec<Event>) -> CommandEntry {
    CommandEntry { sequenced: Sequenced { seq, ts: 0, cmd: Command::Tick }, events: Some(events), seal: None }
}
