use super::*;

#[test]
fn an_encoded_date_and_time_are_parsed_without_chrono_s_parser() {
    assert_eq!(date("2026-11-26"), NaiveDate::from_ymd_opt(2026, 11, 26));
    let at = NaiveDate::from_ymd_opt(2026, 11, 27).and_then(|day| day.and_hms_opt(13, 0, 0));
    assert_eq!(encoded_date_time("2026-11-27T13:00:00"), at);
    // A string of another shape, and a value that chrono's constructors reject, go to chrono's parser.
    assert_eq!(date("2026-11-26 "), None);
    assert_eq!(encoded_date_time("2026-12-31T23:59:60"), None);
}

#[test]
fn a_date_decodes_as_chrono_s_decoder_decodes_it() {
    for text in [
        "2026-11-26",
        "2024-02-29",
        "0000-01-01",
        "9999-12-31",
        // Dates that do not exist, and strings of another shape, go to chrono's parser, which decides them.
        "2026-02-29",
        "2026-13-01",
        "2026-00-10",
        "2026-01-00",
        "2026-1-26",
        " 2026-11-26",
        "2026-11-26 ",
        "+2026-11-26",
        "-0001-01-01",
        "20261126",
        "2026/11/26",
        "2026-11-2x",
        "２０２６-11-26",
        "",
    ] {
        let json = serde_json::to_string(text).expect("a string encodes");
        let ours = serde_json::from_str::<Date>(&json).map(|Date(date)| date);
        same(text, ours, serde_json::from_str::<NaiveDate>(&json));
    }
    for json in ["5", "null", "[]"] {
        same(json, serde_json::from_str::<Date>(json).map(|Date(date)| date), serde_json::from_str::<NaiveDate>(json));
    }
}

#[test]
fn a_date_and_time_decodes_as_chrono_s_decoder_decodes_it() {
    #[derive(Debug, Deserialize)]
    struct Fast(#[serde(deserialize_with = "date_time")] NaiveDateTime);
    for text in [
        "2026-11-27T13:00:00",
        "2026-11-27T23:59:59",
        "0000-01-01T00:00:00",
        // A leap second, values that do not exist, and strings of another shape go to chrono's parser, which decides
        // them.
        "2026-12-31T23:59:60",
        "2026-11-27T24:00:00",
        "2026-11-27T13:60:00",
        "2026-02-30T00:00:00",
        "2026-11-27t13:00:00",
        "2026-11-27 13:00:00",
        "2026-11-27T13:00:00.5",
        "2026-11-27T13:00:00 ",
        "2026-11-27T13:00",
        "2026-11-27T13:00:0x",
        "2026-11-27T13:0é:0",
        "",
    ] {
        let json = serde_json::to_string(text).expect("a string encodes");
        let ours = serde_json::from_str::<Fast>(&json).map(|Fast(at)| at);
        same(text, ours, serde_json::from_str::<NaiveDateTime>(&json));
    }
    for json in ["5", "null", "{}"] {
        same(json, serde_json::from_str::<Fast>(json).map(|Fast(at)| at), serde_json::from_str::<NaiveDateTime>(json));
    }
}

// ── Helpers ──

/// Checks that two decodes of `input` give the same value, or fail with the same message.
fn same<T: PartialEq + fmt::Debug>(
    input: &str,
    ours: Result<T, serde_json::Error>,
    theirs: Result<T, serde_json::Error>,
) {
    match (ours, theirs) {
        (Ok(ours), Ok(theirs)) => assert_eq!(ours, theirs, "{input}"),
        (Err(ours), Err(theirs)) => assert_eq!(ours.to_string(), theirs.to_string(), "{input}"),
        (ours, theirs) => panic!("{input}: {ours:?} against {theirs:?}"),
    }
}
