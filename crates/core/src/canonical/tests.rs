use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate};

use super::*;

#[test]
fn a_schedule_s_encoding_reads_as_the_schedule() {
    for schedule in schedules() {
        let json = serde_json::to_vec(&schedule).expect("a schedule encodes");
        assert_eq!(super::schedule(&json), Some(schedule), "{}", String::from_utf8_lossy(&json));
    }
}

#[test]
fn json_of_another_shape_reads_as_nothing_or_as_its_decoding() {
    // Each byte of each encoding is replaced, removed or doubled. An encoding over 2,000 bytes has every 37th byte
    // changed in this way instead. The reader gives nothing, or what decoding gives.
    let read: usize = schedules()
        .iter()
        .map(|schedule| {
            let json = serde_json::to_vec(schedule).expect("a schedule encodes");
            read_as_decoded(&json, if json.len() > 2_000 { 37 } else { 1 }, b" \"\\09},x", super::schedule)
        })
        .sum();
    assert!(read > 100, "{read} changed variants read");
}

#[test]
fn strings_the_encoder_never_writes_read_as_nothing() {
    let weekly = |windows: &str, dates: &str, rest: &str| {
        format!(r#"{{"kind":"weekly","tz":"UTC","windows":[{windows}],"closed_dates":[{dates}]{rest}}}"#)
    };
    let window = |open: &str| format!(r#"{{"open":"{open}","close":"Mon 10:00"}}"#);
    for json in [
        weekly(&window("Mon 9:30"), "", ""),
        weekly(&window("Mon 24:00"), "", ""),
        weekly(&window("Mon 09:60"), "", ""),
        weekly(&window("mon 09:30"), "", ""),
        weekly(&window(r"Mon 09:3\u0030"), "", ""),
        weekly("", r#""2026-02-30""#, ""),
        weekly("", r#""26-02-03""#, ""),
        weekly("", "", r#","closures":[]"#),
        weekly("", "", r#","closures":[{"from":"2026-12-24T12:30:00.5","to":"2026-12-24T16:30:00"}]"#),
        weekly("", "", r#","special_sessions":[{"from":"2026-12-24T23:59:60","to":"2026-12-25T00:00:00"}]"#),
        r#"{"kind":"weekly","tz":"Nowhere/Here","windows":[],"closed_dates":[]}"#.into(),
        r#"{"kind":"weekly","windows":[],"tz":"UTC","closed_dates":[]}"#.into(),
        r#"{"kind":"weekly","tz":"UTC","windows":[]}"#.into(),
        r#"{"kind":"always_open","tz":"UTC"}"#.into(),
    ] {
        assert_eq!(super::schedule(json.as_bytes()), None, "{json}");
    }
    let canonical = weekly(&window("Mon 09:30"), r#""2026-02-03""#, "");
    assert!(super::schedule(canonical.as_bytes()).is_some(), "{canonical}");
}

#[test]
fn quotes_encoding_reads_as_the_quotes() {
    for quotes in quote_sets() {
        let json = serde_json::to_vec(&quotes).expect("quotes encode");
        assert_eq!(super::quotes(&json), Some(quotes), "{}", String::from_utf8_lossy(&json));
    }
}

#[test]
fn quotes_json_of_another_shape_reads_as_nothing_or_as_its_decoding() {
    let read: usize = quote_sets()
        .iter()
        .map(|quotes| {
            let json = serde_json::to_vec(quotes).expect("quotes encode");
            read_as_decoded(&json, 1, b" \"\\09-},x", super::quotes)
        })
        .sum();
    assert!(read > 100, "{read} changed variants read");
    for json in [r#"{"a":{"source":"a","mid":"1","ts":01}}"#, r#"{"a":{"source":"a","mid":"1","ts":-0}}"#] {
        assert_eq!(super::quotes(json.as_bytes()), None, "{json}");
    }
    let too_large = r#"{"a":{"source":"a","mid":"1","ts":9223372036854775808}}"#;
    assert_eq!(super::quotes(too_large.as_bytes()), None);
    let least = r#"{"a":{"source":"a","mid":"1","ts":-9223372036854775808}}"#;
    assert_eq!(super::quotes(least.as_bytes()).expect("reads")["a"].ts, i64::MIN);
}

#[test]
fn contracts_encoding_reads_as_the_contracts() {
    for contracts in contract_lists() {
        let json = serde_json::to_vec(&contracts).expect("contracts encode");
        assert_eq!(super::contracts(&json), Some(contracts), "{}", String::from_utf8_lossy(&json));
    }
}

#[test]
fn contracts_json_of_another_shape_reads_as_nothing_or_as_its_decoding() {
    let read: usize = contract_lists()
        .iter()
        .map(|contracts| {
            let json = serde_json::to_vec(contracts).expect("contracts encode");
            read_as_decoded(&json, if json.len() > 2_000 { 13 } else { 1 }, b" \"\\09Z},x", super::contracts)
        })
        .sum();
    assert!(read > 100, "{read} changed variants read");
    let fraction = r#"[{"contract":"ESZ6","from":"2027-01-04T00:00:00.5Z"}]"#;
    assert_eq!(super::contracts(fraction.as_bytes()), None, "a fraction of a second is left to decoding");
}

// ── Helpers ──

/// Returns lists of futures contracts: none, one, and sixty-four with codes and times of every shape.
fn contract_lists() -> Vec<Vec<FuturesContract>> {
    let contract = |n: usize| {
        let code = ["ESZ6", "é", "quotes", "a b", "binary"][n % 5].to_owned() + &n.to_string();
        let from = chrono::DateTime::from_timestamp(1_700_000_000 + 86_461 * n as i64, 0).expect("a time");
        FuturesContract { contract: code, from }
    };
    vec![Vec::new(), (0..1).map(contract).collect(), (0..64).map(contract).collect()]
}

/// Returns sets of quotes: none, one, and sixteen with names, contracts, amounts and times of every shape.
fn quote_sets() -> Vec<BTreeMap<String, SourceQuote>> {
    let quote = |n: usize| {
        let source = ["venue", "é", "quotes", "binary", "a b", "z"][n % 6].to_owned() + &n.to_string();
        let mid = ["100", "0.000001", "-12.5", "99500.25"][n % 4].parse().expect("an amount");
        let ts = [0, 1_700_000_000_123, -5, i64::MAX][n % 4];
        let contract = (n % 3 == 0).then(|| format!("ESZ{n}"));
        (source.clone(), SourceQuote { source, mid, ts, contract })
    };
    vec![BTreeMap::new(), (0..1).map(quote).collect(), (0..16).map(quote).collect()]
}

/// Checks `read` against decoding on every `step`th byte of `json`. Each of those bytes is replaced by each of
/// `bytes` and by a control character, removed and doubled. For each changed JSON that `read` reads, the test requires
/// the value that decoding gives. Returns how many changed JSON `read` read.
fn read_as_decoded<T>(json: &[u8], step: usize, bytes: &[u8], read: fn(&[u8]) -> Option<T>) -> usize
where
    T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let mut read_count = 0;
    for at in (0..json.len()).step_by(step) {
        let replaced = bytes.iter().chain(&[0x01]).map(|byte| [&json[..at], &[*byte], &json[at + 1..]].concat());
        let mut variants: Vec<Vec<u8>> = replaced.collect();
        variants.push([&json[..at], &json[at + 1..]].concat());
        variants.push([&json[..=at], &json[at..]].concat());
        for variant in variants.iter().filter(|variant| **variant != json) {
            let Some(found) = read(variant) else { continue };
            let decoded = serde_json::from_slice::<T>(variant).expect("JSON the reader takes decodes");
            assert_eq!(found, decoded, "{}", String::from_utf8_lossy(variant));
            read_count += 1;
        }
    }
    read_count
}

/// Returns schedules of each kind: always open, a weekly schedule that wraps over the week's end, one that writes every
/// field, and one with every list at its size cap.
fn schedules() -> Vec<Schedule> {
    let window = |open: &str, close: &str| Window {
        open: open.parse().expect("a week time"),
        close: close.parse().expect("a week time"),
    };
    let at = |text: &str| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").expect("a time");
    let fx = Schedule::Weekly {
        tz: chrono_tz::America::New_York,
        windows: vec![window("Sun 17:00", "Fri 17:00")],
        closed_dates: Vec::new(),
        closures: Vec::new(),
        special_sessions: Vec::new(),
    };
    let every_field = Schedule::Weekly {
        tz: chrono_tz::Europe::London,
        windows: vec![window("Mon 08:00", "Mon 16:30"), window("Sun 23:59", "Tue 00:00")],
        closed_dates: vec![NaiveDate::from_ymd_opt(2026, 12, 25).expect("a date")],
        closures: vec![Period { from: at("2026-12-24T12:30:00"), to: at("2026-12-24T16:30:00") }],
        special_sessions: vec![Period { from: at("2026-12-27T10:00:00"), to: at("2026-12-27T12:00:00") }],
    };
    vec![Schedule::AlwaysOpen, fx, every_field, at_caps()]
}

/// Returns a weekly schedule with every list at its size cap.
fn at_caps() -> Schedule {
    use crate::bounds::{MAX_CLOSED_DATES, MAX_DATED_CLOSURES, MAX_SPECIAL_SESSIONS, MAX_WEEKLY_WINDOWS};
    let day = |n: usize| ["Mon", "Tue", "Wed", "Thu", "Fri"][n % 5];
    let windows = (0..MAX_WEEKLY_WINDOWS)
        .map(|n| {
            let (open, close) = (format!("{} {:02}:00", day(n), n / 5), format!("{} {:02}:30", day(n), n / 5));
            Window { open: open.parse().expect("a week time"), close: close.parse().expect("a week time") }
        })
        .collect();
    let first = NaiveDate::from_ymd_opt(2027, 1, 4).expect("a date");
    let closed_dates = (0..MAX_CLOSED_DATES as i64).map(|n| first + Duration::days(n * 7 + 1)).collect();
    let period = |n: i64, hour: u32| {
        let day = first + Duration::weeks(n);
        let (from, to) = (day.and_hms_opt(hour, 0, 0), day.and_hms_opt(hour, 10, 59));
        Period { from: from.expect("a time"), to: to.expect("a time") }
    };
    let closures = (0..MAX_DATED_CLOSURES as i64).map(|n| period(n, 0)).collect();
    let special_sessions = (0..MAX_SPECIAL_SESSIONS as i64).map(|n| period(n, 12)).collect();
    Schedule::Weekly { tz: chrono_tz::America::New_York, windows, closed_dates, closures, special_sessions }
}
