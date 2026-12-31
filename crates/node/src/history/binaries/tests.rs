use std::sync::Arc;

use engine_core::binary::BinaryExpiry;
use engine_core::command::{Command, Sequenced};
use tokio::sync::watch;

use super::*;
use crate::history::derived::{DerivedRows, Deriver};
use crate::log::{CommandEntry, LogEntry, Manifest, SegmentedLog};
use crate::test_support::scratch_dir;

const WEEK: Millis = 7 * 24 * 3_600_000;
const KEY: [u8; 32] = [7; 32];

#[test]
fn a_listing_is_kept_with_its_place_in_the_log_across_a_restart() {
    let dir = scratch_dir("binary-terms-restart");
    let terms = BinaryTerms::open(&dir, WEEK, &KEY);
    assert_eq!((terms.through(), terms.get(7)), (None, None));
    terms.fold(5, &[Event::AdminApplied, listed(7, 100)]);
    terms.fold(6, &[Event::AdminApplied]);
    let question = terms.get(7).expect("listed");
    assert_eq!((question.underlying, question.strike, question.expiry_ms), (1, Fixed::from_int(100), 1_000));
    assert_eq!(question.listed, Some(Offset { seq: 5, index: 1 }));
    assert_eq!(terms.through(), Some(6));
    drop(terms);
    // Only a listing or a marker is written, so a restart reads from the last of them again.

    let again = BinaryTerms::open(&dir, WEEK, &KEY);
    assert_eq!(again.get(7), Some(question), "the listing outlives the process");
    assert_eq!(again.through(), Some(5), "so does how far the log was read, to the last line written");
}

#[test]
fn a_damaged_line_is_dropped_and_a_strike_long_past_is_forgotten() {
    let dir = scratch_dir("binary-terms-forget");
    let terms = BinaryTerms::open(&dir, WEEK, &KEY);
    terms.fold(1, &[listed(7, 100)]);
    terms.fold(2, &[Event::BinaryListed(BinaryListed { expiry_ms: 5 * WEEK, market: 8, ..unlisted(100) })]);
    drop(terms);
    let mut text = std::fs::read_to_string(dir.join(FILE)).unwrap();
    text.push_str("{not json\n");
    std::fs::write(dir.join(FILE), text).unwrap();

    let again = BinaryTerms::open(&dir, WEEK, &KEY);
    assert!(again.get(7).is_none(), "expired before the newest one's expiry less the retention and the lead");
    assert!(again.get(8).is_some());
    assert_eq!(again.through(), Some(2));
    let rewritten = BinaryTerms::open(&dir, WEEK, &KEY);
    assert!(rewritten.get(7).is_none() && rewritten.get(8).is_some(), "the file was rewritten without it");
}

#[test]
fn a_strike_is_kept_for_the_retention_and_the_longest_listing_lead() {
    let dir = scratch_dir("binary-terms-lead");
    let terms = BinaryTerms::open(&dir, WEEK, &KEY);
    // Strike 7's rows stay within the retention until a week after its expiry. A weekly listed then expires at most
    // the lead after that.
    terms.fold(1, &[listed(7, 100)]);
    let newest = 1_000 + WEEK + LISTED_AHEAD_MS;
    terms.fold(2, &[Event::BinaryListed(BinaryListed { expiry_ms: newest, market: 8, ..unlisted(100) })]);
    drop(terms);
    let again = BinaryTerms::open(&dir, WEEK, &KEY);
    assert!(again.get(7).is_some(), "its rows are still within the retention");
    again.fold(3, &[Event::BinaryListed(BinaryListed { expiry_ms: newest + 1, market: 9, ..unlisted(100) })]);
    drop(again);
    let later = BinaryTerms::open(&dir, WEEK, &KEY);
    assert!(later.get(7).is_none(), "expired a millisecond more than the retention and the lead before the newest");
    assert!(later.get(8).is_some() && later.get(9).is_some());
}

#[test]
fn the_lead_covers_a_week_and_the_longest_cut_off_an_expiry_takes() {
    let longest = BinaryExpiry { cutoff_ms: LISTED_AHEAD_MS - WEEK - 1, ..expiry() };
    assert_eq!(longest.validate(), Ok(()));
    let past = BinaryExpiry { cutoff_ms: LISTED_AHEAD_MS - WEEK, ..expiry() };
    assert!(past.validate().is_err(), "no cut-off reaches past the lead");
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

    let terms = Arc::new(BinaryTerms::open(&history, WEEK, &KEY));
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

#[test]
fn a_line_the_host_changed_is_dropped_with_those_after_it_and_read_again_from_the_log() {
    let dir = scratch_dir("binary-terms-tamper");
    let history = scratch_dir("binary-terms-tamper-log");
    let entries: Vec<CommandEntry> = (0..8)
        .map(|seq| {
            command(
                seq,
                if seq == 2 || seq == 5 { vec![listed(7 + seq as u32, 100)] } else { vec![Event::AdminApplied] },
            )
        })
        .collect();
    let mut log = SegmentedLog::open(&history, |_| Ok(()))
        .unwrap()
        .into_writer(100, watch::channel(Manifest::default()).0)
        .unwrap();
    for entry in &entries {
        log.append(&LogEntry::Command(entry.clone())).unwrap();
    }
    log.flush().unwrap();
    let terms = BinaryTerms::open(&dir, WEEK, &KEY);
    for entry in &entries[..7] {
        terms.fold(entry.sequenced.seq, entry.events.as_deref().unwrap());
    }
    assert_eq!(terms.get(9).map(|question| question.strike), Some(Fixed::from_int(100)));
    drop(terms);

    // The host raises the first strike on disk: its line fails its tag, and the line after it goes with it.
    let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
    let changed = text.replacen("100", "999", 1);
    assert_ne!(text, changed);
    std::fs::write(dir.join(FILE), changed).unwrap();
    let reopened = BinaryTerms::open(&dir, WEEK, &KEY);
    assert!(reopened.get(9).is_none() && reopened.get(12).is_none(), "nothing the host wrote is served");
    assert_eq!(reopened.through(), Some(0), "only the line before the changed one holds");
    drop(reopened);

    // The index takes the next command, and the terms read the log from its start for the listings they lost.
    let (_, manifest) = watch::channel(Manifest::default());
    let terms = Arc::new(BinaryTerms::open(&dir, WEEK, &KEY));
    let mut deriver =
        Deriver::new(watch::channel(DerivedRows::default()).1, Some((history, manifest))).with_terms(terms.clone());
    deriver.rows(&entries[7]).unwrap();
    assert_eq!(terms.get(9).map(|question| question.strike), Some(Fixed::from_int(100)), "derived again, as logged");
    assert!(terms.get(12).is_some());
    assert_eq!(terms.through(), Some(7));
    let foreign = BinaryTerms::open(&dir, WEEK, &[8; 32]);
    assert!(foreign.get(9).is_none() && foreign.through().is_none(), "a file another key tagged is not served");
}

#[test]
fn the_live_strikes_of_a_state_are_taken_once_and_kept_authenticated() {
    let dir = scratch_dir("binary-terms-seed");
    let terms = BinaryTerms::open(&dir, WEEK, &KEY);
    terms.fold(3, &[listed(7, 100)]);
    let spec = |strike: i64| BinarySpec {
        underlying: 1,
        kind: ExpiryKind::Weekly,
        strike: Fixed::from_int(strike),
        expiry_ms: 2_000,
        terms: Box::new(expiry()),
        model: 0,
    };
    let (other, same) = (spec(200), spec(555));
    terms.seed_from([(8, &other), (7, &same)].into_iter());
    let seeded = terms.get(8).expect("a live strike the store lacked");
    assert_eq!((seeded.kind, seeded.strike, seeded.listed), (ExpiryKind::Weekly, Fixed::from_int(200), None));
    assert_eq!(terms.get(7).map(|question| question.strike), Some(Fixed::from_int(100)), "a listing is not replaced");
    drop(terms);
    let again = BinaryTerms::open(&dir, WEEK, &KEY);
    assert_eq!(again.get(8), Some(seeded), "kept across a restart, its tag verified");
}

fn expiry() -> BinaryExpiry {
    BinaryExpiry {
        kind: ExpiryKind::Weekly,
        settlement_window_ms: 1,
        cutoff_ms: 1,
        rung_spacing_sd_bps: 1,
        strike_steps_tenths: Vec::new(),
        strike_step_whole_multiple_of_daily: true,
        ladder_half_length_sd_bps: 1,
        base_spread_bps: 1,
        max_spread_bps: 1,
        max_strike_payout_tenth_bps: 1,
        max_expiry_payout_tenth_bps: 1,
        strike_offset_of_daily_rung_bps: 0,
        max_strike_payout_usdc: Fixed::ONE,
    }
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
