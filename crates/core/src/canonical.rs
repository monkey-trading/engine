//! Reads values from their JSON, byte by byte, with no JSON parser.
//!
//! A micro-step in the replay dispute's guest reads the trading hours, futures contracts and quotes of every market its
//! witness gives. Serde's parser spends more of the guest's cycles on that JSON than these readers do. The step reads
//! each value from the JSON that the market's leaf commits, which the encoder wrote. Each reader accepts JSON of one
//! shape:
//!
//! - it has no whitespace between its tokens, though a string may hold spaces;
//! - its fields come in the order their types list them;
//! - each integer has no leading zero, and each amount is a string;
//! - a window's times read as `Mon 09:30`, a date as `2026-11-26`, and a date and time as `2026-11-27T13:00:00`;
//! - each of its strings holds no escape and no control character.
//!
//! For JSON of that shape, a reader returns the value that serde decodes from the same JSON. For any other JSON, it
//! returns `None`, and its caller decodes the JSON with serde. So a reader never changes the value read.
//!
//! The shape is not exactly what the encoder writes. A reader accepts an amount in any form that `Fixed` parses, such
//! as `"1.0"`, which serde decodes to the same value. A reader returns `None` for some JSON that the encoder writes,
//! such as a string with an escape or a time with a fraction of a second. Serde then decodes that JSON.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use chrono_tz::Tz;

use crate::Fixed;
use crate::futures::FuturesContract;
use crate::price::SourceQuote;
use crate::session::decode::time::{date, encoded_date_time};
use crate::session::{DAYS, MINUTES_PER_DAY, Period, Schedule, WeekTime, Window};

/// Reads JSON forward from a place in it.
struct Reader<'a> {
    json: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// Returns whether the JSON goes on with `text`, and moves past it when it does.
    fn take(&mut self, text: &[u8]) -> bool {
        let taken = self.json[self.at..].starts_with(text);
        if taken {
            self.at += text.len();
        }
        taken
    }

    /// Moves past `text`, or returns `None` when the JSON does not go on with it.
    fn expect(&mut self, text: &[u8]) -> Option<()> {
        self.take(text).then_some(())
    }

    /// Returns the characters of the string whose opening quotation mark the reader has passed, and moves past its
    /// closing one. Returns `None` for a string that does not end, or that holds an escape or a control character.
    fn string(&mut self) -> Option<&'a [u8]> {
        let rest = &self.json[self.at..];
        let length = rest.iter().position(|byte| *byte == b'"' || *byte == b'\\' || *byte < 0x20)?;
        if rest[length] != b'"' {
            return None;
        }
        self.at += length + 1;
        Some(&rest[..length])
    }

    /// Returns the integer written at the reader's place, as the encoder writes it: a minus sign for one below zero,
    /// and digits with no leading zero. Returns `None` for any other text, or an integer outside an `i64`.
    fn integer(&mut self) -> Option<i64> {
        let negative = self.take(b"-");
        let length =
            self.json[self.at..].iter().position(|byte| !byte.is_ascii_digit()).unwrap_or(self.json.len() - self.at);
        let digits = &self.json[self.at..self.at + length];
        if digits.is_empty() || (digits[0] == b'0' && (digits.len() > 1 || negative)) {
            return None;
        }
        self.at += length;
        let magnitude = digits
            .iter()
            .try_fold(0i64, |number, digit| number.checked_mul(10)?.checked_sub(i64::from(digit - b'0')))?;
        if negative { Some(magnitude) } else { magnitude.checked_neg() }
    }

    /// Returns each item that `item` reads of a list, and moves past its closing bracket.
    fn list<T>(&mut self, item: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        self.expect(b"[")?;
        let mut items = Vec::new();
        if self.take(b"]") {
            return Some(items);
        }
        loop {
            items.push(item(self)?);
            if self.take(b"]") {
                return Some(items);
            }
            self.expect(b",")?;
        }
    }

    /// Returns whether the reader has read the whole JSON.
    fn end(&self) -> bool {
        self.at == self.json.len()
    }
}

/// Returns the schedule that `json` encodes. Returns `None` for JSON of any other shape than the one that the module
/// doc gives.
pub(crate) fn schedule(json: &[u8]) -> Option<Schedule> {
    let mut reader = Reader { json, at: 0 };
    if reader.take(br#"{"kind":"always_open"}"#) {
        return reader.end().then_some(Schedule::AlwaysOpen);
    }
    reader.expect(br#"{"kind":"weekly","tz":""#)?;
    let tz: Tz = std::str::from_utf8(reader.string()?).ok()?.parse().ok()?;
    reader.expect(br#","windows":"#)?;
    let windows = reader.list(|reader| {
        reader.expect(br#"{"open":""#)?;
        let open = week_time(reader.string()?)?;
        reader.expect(br#","close":""#)?;
        let close = week_time(reader.string()?)?;
        reader.expect(b"}")?;
        Some(Window { open, close })
    })?;
    reader.expect(br#","closed_dates":"#)?;
    let closed_dates = reader.list(|reader| {
        reader.expect(b"\"")?;
        parsed_date(reader.string()?)
    })?;
    let mut closures = Vec::new();
    if reader.take(br#","closures":"#) {
        closures = non_empty(reader.list(period)?)?;
    }
    let mut special_sessions = Vec::new();
    if reader.take(br#","special_sessions":"#) {
        special_sessions = non_empty(reader.list(period)?)?;
    }
    reader.expect(b"}")?;
    reader.end().then_some(Schedule::Weekly { tz, windows, closed_dates, closures, special_sessions })
}

/// Returns the venue quotes that `json` encodes, by source. Returns `None` for JSON of any other shape than the one
/// that the module doc gives.
pub(crate) fn quotes(json: &[u8]) -> Option<BTreeMap<String, SourceQuote>> {
    let mut reader = Reader { json, at: 0 };
    reader.expect(b"{")?;
    let mut quotes = BTreeMap::new();
    if reader.take(b"}") {
        return reader.end().then_some(quotes);
    }
    loop {
        reader.expect(b"\"")?;
        let name = text(reader.string()?)?;
        reader.expect(br#":{"source":""#)?;
        let source = text(reader.string()?)?;
        reader.expect(br#","mid":""#)?;
        let mid: Fixed = std::str::from_utf8(reader.string()?).ok()?.parse().ok()?;
        reader.expect(br#","ts":"#)?;
        let ts = reader.integer()?;
        let mut contract = None;
        if reader.take(br#","contract":""#) {
            contract = Some(text(reader.string()?)?);
        }
        reader.expect(b"}")?;
        // The encoder writes each source once, in order. A source out of order is left to serde.
        if quotes.last_key_value().is_some_and(|(last, _): (&String, _)| *last >= name) {
            return None;
        }
        quotes.insert(name, SourceQuote { source, mid, ts, contract });
        if reader.take(b"}") {
            return reader.end().then_some(quotes);
        }
        reader.expect(b",")?;
    }
}

/// Returns the futures contracts that `json` encodes. Returns `None` for JSON of any other shape than the one that the
/// module doc gives.
pub(crate) fn contracts(json: &[u8]) -> Option<Vec<FuturesContract>> {
    let mut reader = Reader { json, at: 0 };
    let contracts = reader.list(|reader| {
        reader.expect(br#"{"contract":""#)?;
        let contract = text(reader.string()?)?;
        reader.expect(br#","from":""#)?;
        // The encoder writes a time in UTC with a `Z`. A time with a fraction of a second is left to serde.
        let [time @ .., b'Z'] = reader.string()? else { return None };
        let from = encoded_date_time(std::str::from_utf8(time).ok()?)?.and_utc();
        reader.expect(b"}")?;
        Some(FuturesContract { contract, from })
    })?;
    reader.end().then_some(contracts)
}

/// Returns the period that the reader's place holds, written `{"from":"2026-11-27T13:00:00","to":"2026-11-27T16:00:00"}`.
fn period(reader: &mut Reader<'_>) -> Option<Period> {
    reader.expect(br#"{"from":""#)?;
    let from = encoded_date_time(std::str::from_utf8(reader.string()?).ok()?)?;
    reader.expect(br#","to":""#)?;
    let to = encoded_date_time(std::str::from_utf8(reader.string()?).ok()?)?;
    reader.expect(b"}")?;
    Some(Period { from, to })
}

/// Returns `bytes` as text, or `None` for bytes that are not UTF-8.
fn text(bytes: &[u8]) -> Option<String> {
    String::from_utf8(bytes.to_vec()).ok()
}

/// Returns a date written `2026-11-26`.
fn parsed_date(text: &[u8]) -> Option<NaiveDate> {
    date(std::str::from_utf8(text).ok()?)
}

/// Returns a week time written `Mon 09:30`. The day is named as the encoder names it, and the hour and the minute have
/// two digits each.
fn week_time(text: &[u8]) -> Option<WeekTime> {
    let [d0, d1, d2, b' ', h0, h1, b':', m0, m1] = *text else { return None };
    let day = DAYS.iter().position(|day| *day.as_bytes() == [d0, d1, d2])? as u32;
    let two = |tens: u8, ones: u8| {
        (tens.is_ascii_digit() && ones.is_ascii_digit()).then(|| u32::from(tens - b'0') * 10 + u32::from(ones - b'0'))
    };
    let (hour, minute) = (two(h0, h1)?, two(m0, m1)?);
    (hour <= 23 && minute <= 59).then_some(WeekTime::at_minute(day * MINUTES_PER_DAY + hour * 60 + minute))
}

/// Returns `list`, or `None` when it is empty. The encoder writes such a list only when it holds an item.
fn non_empty<T>(list: Vec<T>) -> Option<Vec<T>> {
    (!list.is_empty()).then_some(list)
}

#[cfg(test)]
mod tests;
