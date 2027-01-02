//! Parses a schedule's dates and times without chrono's general format parser.
//!
//! The encoder writes a date as `2026-11-26` and a date and time as `2026-11-27T13:00:00`, with no fraction of a
//! second. For a string of exactly that shape, the parse reads the digits in place and builds the value with chrono's
//! checked constructors. chrono's parser gives the same value for such a string whenever those constructors accept it.
//! Every other string goes to chrono's parser, which gives its own value or error. So do digits that the constructors
//! reject, such as a leap second or the 30th of February. The decoders here therefore accept exactly the strings that
//! chrono's decoders accept, with the same values and messages.

use std::fmt;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use serde::de::{Error, Visitor};
use serde::{Deserialize, Deserializer};

/// A date. It decodes to the value, or fails with the message, that chrono's decoder for `NaiveDate` gives.
pub(super) struct Date(pub(super) NaiveDate);

impl<'de> Deserialize<'de> for Date {
    /// Decodes a date string.
    /// Error cases:
    /// - a value that is not a string, or a string that chrono does not parse as a date
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(DateVisitor).map(Date)
    }
}

/// Reads a date string.
struct DateVisitor;

impl Visitor<'_> for DateVisitor {
    type Value = NaiveDate;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a formatted date string")
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<NaiveDate, E> {
        date(text).map_or_else(|| text.parse().map_err(E::custom), Ok)
    }
}

/// Decodes a date and time to the value, or fails with the message, that chrono's decoder for `NaiveDateTime` gives. A
/// field uses it through `deserialize_with`.
/// Error cases:
/// - a value that is not a string, or a string that chrono does not parse as a date and time
pub(in crate::session) fn date_time<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NaiveDateTime, D::Error> {
    deserializer.deserialize_str(DateTimeVisitor)
}

/// Reads a date and time string.
struct DateTimeVisitor;

impl Visitor<'_> for DateTimeVisitor {
    type Value = NaiveDateTime;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a formatted date and time string")
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<NaiveDateTime, E> {
        encoded_date_time(text).map_or_else(|| text.parse().map_err(E::custom), Ok)
    }
}

/// Returns the date that `text` writes as `YYYY-MM-DD`. Returns `None` when `text` has another shape. Also returns
/// `None` for a date that does not exist.
pub(crate) fn date(text: &str) -> Option<NaiveDate> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = i32::try_from(digits(&bytes[..4])?).ok()?;
    NaiveDate::from_ymd_opt(year, digits(&bytes[5..7])?, digits(&bytes[8..])?)
}

/// Returns the date and time that `text` writes as `YYYY-MM-DDTHH:MM:SS`. Returns `None` when `text` has another
/// shape. Also returns `None` for a value that chrono's constructors reject.
pub(crate) fn encoded_date_time(text: &str) -> Option<NaiveDateTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 19 || bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let time = NaiveTime::from_hms_opt(digits(&bytes[11..13])?, digits(&bytes[14..16])?, digits(&bytes[17..])?)?;
    Some(date(text.get(..10)?)?.and_time(time))
}

/// Returns the number that `bytes` writes in decimal digits, or `None` when any byte is not a digit.
fn digits(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0, |number, byte| byte.is_ascii_digit().then(|| number * 10 + u32::from(byte - b'0')))
}

#[cfg(test)]
mod tests;
