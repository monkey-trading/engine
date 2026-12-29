use chrono::{NaiveDate, NaiveDateTime};

use super::*;
use crate::session::tests::{us_equities, w};
use crate::session::{Period, Schedule};

#[test]
fn a_schedule_decodes_from_its_encoding_as_the_derived_decoder_decodes_it() {
    for schedule in schedules() {
        let json = serde_json::to_string(&schedule).expect("a schedule encodes");
        assert_eq!(serde_json::from_str::<Schedule>(&json).expect("it decodes"), schedule, "{json}");
        same(&json);
    }
}

#[test]
fn a_schedule_whose_tag_comes_first_is_read_in_place() {
    let read_in_place = |json: &str| {
        let before = READ_IN_PLACE.with(std::cell::Cell::get);
        serde_json::from_str::<Schedule>(json).expect("it decodes");
        READ_IN_PLACE.with(std::cell::Cell::get) - before
    };
    for schedule in schedules() {
        // Each kind of schedule maps to the tag `decode` reads. A kind added to `Schedule` needs a `Kind`, and a `Kind`
        // added fails to compile in `decode` until it is read there.
        let kind = match schedule {
            Schedule::AlwaysOpen => Kind::AlwaysOpen,
            Schedule::Weekly { .. } => Kind::Weekly,
        };
        let json = serde_json::to_string(&schedule).expect("a schedule encodes");
        let tag = serde_json::to_value(&schedule).expect("a schedule encodes")[TAG].clone();
        assert_eq!(serde_json::from_value::<Kind>(tag).expect("a tag"), kind, "{json}");
        assert_eq!(read_in_place(&json), 1, "{json}");
    }
    // An object whose tag is not its first key, and an always-open schedule with entries after its tag, go to the
    // derived decoder.
    assert_eq!(read_in_place(r#"{"tz":"UTC","windows":[],"kind":"weekly"}"#), 0);
    assert_eq!(read_in_place(r#"{"kind":"always_open","tz":"UTC"}"#), 0);
}

#[test]
fn every_order_of_a_weekly_schedule_s_entries_decodes_as_the_derived_decoder_decodes_it() {
    let entries = entries(&closing());
    for order in orders(entries.len()) {
        let object = order.iter().map(|at| entries[*at].as_str()).collect::<Vec<_>>().join(",");
        same(&format!("{{{object}}}"));
    }
    // Each entry, including the tag, is repeated in every place that can follow its first occurrence.
    for repeated in 0..entries.len() {
        for at in 0..=entries.len() {
            let mut object: Vec<&str> = entries.iter().map(String::as_str).collect();
            object.insert(at, entries[repeated].as_str());
            same(&format!("{{{}}}", object.join(",")));
        }
    }
}

#[test]
fn inputs_that_are_not_a_schedule_s_encoding_decode_or_fail_as_the_derived_decoder_s() {
    let weekly = r#""tz":"America/New_York","windows":[{"open":"Mon 09:30","close":"Mon 16:00"}]"#;
    for json in [
        // These objects give the tag after other entries, or give no tag.
        r#"{"tz":"UTC","kind":"always_open"}"#.to_owned(),
        r#"{}"#.to_owned(),
        format!("{{{weekly}}}"),
        // These objects give an unknown, misspelt or mistyped tag, or a tag whose key is escaped.
        r#"{"kind":"daily"}"#.to_owned(),
        r#"{"kind":0}"#.to_owned(),
        r#"{"kind":1,"tz":"UTC","windows":[]}"#.to_owned(),
        r#"{"kind":7}"#.to_owned(),
        r#"{"kind":null}"#.to_owned(),
        r#"{"k\u0069nd":"always_open"}"#.to_owned(),
        r#"{"kind":"weekl\u0079","tz":"UTC","windows":[]}"#.to_owned(),
        // This always-open schedule has other entries after the tag, which the derived decoder passes over.
        r#"{"kind":"always_open","tz":"not a zone","x":[1,{"y":null}]}"#.to_owned(),
        // These always-open schedules give a second tag, which the derived decoder rejects.
        r#"{"kind":"always_open","x":1,"kind":"weekly"}"#.to_owned(),
        r#"{"kind":"always_open","kind":"always_open"}"#.to_owned(),
        // These weekly schedules have an unknown field, a missing field or a value that does not decode.
        format!(r#"{{"kind":"weekly",{weekly},"holidays":[]}}"#),
        r#"{"kind":"weekly","tz":"UTC"}"#.to_owned(),
        r#"{"kind":"weekly","windows":[]}"#.to_owned(),
        r#"{"kind":"weekly","tz":"Mars/Olympus","windows":[]}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":[{"open":"Mon 25:00","close":"Mon 16:00"}]}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":{}}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":[],"closed_dates":null}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":[["Mon 09:30","Mon 16:00"]]}"#.to_owned(),
        // These schedules write a window or a period with too many or too few parts, or as a value of another type.
        // The derived decoder rejects each of them.
        r#"{"kind":"weekly","tz":"UTC","windows":[["Mon 09:30","Mon 16:00","Tue 09:30"]]}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":[["Mon 09:30"]]}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":[],"closures":[["2026-12-24T12:30:00","2026-12-24T16:30:00",1,2]]}"#
            .to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":[],"special_sessions":[{"from":"2026-12-27T10:00:00"}]}"#.to_owned(),
        r#"{"kind":"weekly","tz":"UTC","windows":"Mon 09:30"}"#.to_owned(),
        // These inputs are sequences, which the derived decoder reads with the tag first, and values that are not
        // objects.
        r#"["always_open"]"#.to_owned(),
        r#"["weekly","UTC",[]]"#.to_owned(),
        r#"[]"#.to_owned(),
        r#""always_open""#.to_owned(),
        r#"null"#.to_owned(),
        r#"7"#.to_owned(),
    ] {
        same(&json);
    }
}

#[test]
fn an_input_with_two_faults_fails_as_the_derived_decoder_s_input_fails() {
    // The derived decoder reports the second tag before it decodes any field, and this decoder reports the fault it
    // reads first. Both reject the input.
    for json in [
        r#"{"kind":"weekly","tz":"Mars/Olympus","windows":[],"kind":"weekly"}"#,
        r#"{"kind":"weekly","holidays":[],"kind":"weekly"}"#,
        r#"{"kind":"weekly","tz":"UTC","tz":"UTC","kind":"weekly"}"#,
    ] {
        assert!(serde_json::from_str::<Schedule>(json).is_err(), "{json}");
        assert!(serde_json::from_str::<Derived>(json).is_err(), "{json}");
    }
}

#[test]
fn a_string_that_is_not_utf_8_after_an_always_open_tag_fails_as_the_derived_decoder_s() {
    let mut json = br#"{"kind":"always_open","x":"#.to_vec();
    json.extend([b'"', 0xff, b'"', b'}']);
    let ours = serde_json::from_slice::<Schedule>(&json).expect_err("not UTF-8");
    let theirs = serde_json::from_slice::<Derived>(&json).err().expect("not UTF-8");
    assert_eq!(fault(&ours), fault(&theirs));
}

#[test]
fn a_schedule_in_toml_decodes_as_the_derived_decoder_decodes_it() {
    #[derive(Debug, Deserialize)]
    struct Ours {
        schedule: Schedule,
    }
    #[derive(Deserialize)]
    struct Theirs {
        schedule: Derived,
    }
    let weekly = r#"tz = "America/New_York"
windows = [{ open = "Sun 17:00", close = "Fri 17:00" }]
closures = [{ from = "2026-12-24T17:00:00", to = "2026-12-25T17:00:00" }]"#;
    for document in [
        "schedule = { kind = \"always_open\" }".to_owned(),
        format!("[schedule]\nkind = \"weekly\"\n{weekly}"),
        format!("[schedule]\n{weekly}\nkind = \"weekly\""),
        format!("[schedule]\n{weekly}"),
        format!("[schedule]\nkind = \"weekly\"\n{weekly}\nholidays = []"),
        // This document writes a window as an array of three elements, which the derived decoder rejects.
        "[schedule]\nkind = \"weekly\"\ntz = \"UTC\"\nwindows = [[\"Mon 09:30\", \"Mon 16:00\", \"Tue 09:30\"]]"
            .to_owned(),
        "[schedule]\nkind = \"weekly\"\ntz = \"UTC\"\nwindows = [[\"Mon 09:30\", \"Mon 16:00\"]]".to_owned(),
    ] {
        let ours = toml::from_str::<Ours>(&document).map(|ours| ours.schedule);
        let theirs = toml::from_str::<Theirs>(&document).map(|theirs| Schedule::from(theirs.schedule));
        match (ours, theirs) {
            (Ok(ours), Ok(theirs)) => assert_eq!(ours, theirs, "{document}"),
            (Err(ours), Err(theirs)) => assert_eq!(ours.message(), theirs.message(), "{document}"),
            (ours, theirs) => panic!("{document}: {ours:?} against {:?}", theirs.map(|_| ())),
        }
    }
}

// ── Helpers ──

/// Checks that `json` decodes to the same schedule as the derived decoder gives, or fails with the same fault. It
/// checks `json` alone, and inside an internally tagged command. A logged listing is decoded that way, from serde's
/// buffer.
fn same(json: &str) {
    #[derive(Debug, Deserialize)]
    #[serde(tag = "type")]
    enum Ours {
        Listing { schedule: Schedule },
    }
    #[derive(Deserialize)]
    #[serde(tag = "type")]
    enum Theirs {
        Listing { schedule: Derived },
    }
    let ours = serde_json::from_str::<Schedule>(json);
    agree(json, ours, serde_json::from_str::<Derived>(json).map(Schedule::from));
    let listing = format!(r#"{{"type":"Listing","schedule":{json}}}"#);
    let ours = serde_json::from_str::<Ours>(&listing).map(|Ours::Listing { schedule }| schedule);
    let theirs = serde_json::from_str::<Theirs>(&listing).map(|Theirs::Listing { schedule }| schedule.into());
    agree(&listing, ours, theirs);
}

/// Checks that two decodes of `input` give the same schedule, or fail with the same fault.
fn agree(input: &str, ours: Result<Schedule, serde_json::Error>, theirs: Result<Schedule, serde_json::Error>) {
    match (ours, theirs) {
        (Ok(ours), Ok(theirs)) => assert_eq!(ours, theirs, "{input}"),
        (Err(ours), Err(theirs)) => assert_eq!(fault(&ours), fault(&theirs), "{input}"),
        (ours, theirs) => panic!("{input}: {ours:?} against {theirs:?}"),
    }
}

/// Returns an error's message without the position, which depends on how far the decoder had read.
fn fault(error: &serde_json::Error) -> String {
    let message = error.to_string();
    message.split(" at line ").next().unwrap_or(&message).to_owned()
}

/// Returns schedules of every shape that the engine lists.
fn schedules() -> Vec<Schedule> {
    let fx = Schedule::Weekly {
        tz: chrono_tz::America::New_York,
        windows: vec![w("Sun 17:00", "Fri 17:00")],
        closed_dates: Vec::new(),
        closures: Vec::new(),
        special_sessions: Vec::new(),
    };
    vec![Schedule::AlwaysOpen, us_equities(), fx, closing()]
}

/// Returns a weekly schedule that writes every field.
fn closing() -> Schedule {
    let at = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").expect("a time");
    let period = |from, to| Period { from: at(from), to: at(to) };
    Schedule::Weekly {
        tz: chrono_tz::Europe::London,
        windows: vec![w("Mon 08:00", "Mon 16:30"), w("Tue 08:00", "Tue 16:30")],
        closed_dates: vec![NaiveDate::from_ymd_opt(2026, 12, 25).expect("a date")],
        closures: vec![period("2026-12-24T12:30:00", "2026-12-24T16:30:00")],
        special_sessions: vec![period("2026-12-27T10:00:00", "2026-12-27T12:00:00")],
    }
}

/// Returns each `"key":value` entry of `schedule`'s encoding, in the order the encoder writes them.
fn entries(schedule: &Schedule) -> Vec<String> {
    let Schedule::Weekly { tz, windows, closed_dates, closures, special_sessions } = schedule else {
        panic!("a weekly schedule");
    };
    vec![
        entry("kind", &"weekly"),
        entry("tz", tz),
        entry("windows", windows),
        entry("closed_dates", closed_dates),
        entry("closures", closures),
        entry("special_sessions", special_sessions),
    ]
}

/// Returns the entry `"key":value` with `value` encoded as JSON.
fn entry<T: serde::Serialize>(key: &str, value: &T) -> String {
    format!("\"{key}\":{}", serde_json::to_string(value).expect("a field encodes"))
}

/// Returns every order of `n` items.
fn orders(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut all = Vec::new();
    for order in orders(n - 1) {
        for at in 0..=order.len() {
            let mut longer = order.clone();
            longer.insert(at, n - 1);
            all.push(longer);
        }
    }
    all
}
