//! The first open ahead of a shut market, found from the instants a schedule can turn open rather than minute by
//! minute, so a span of a day costs a handful of checks.

use chrono::{DateTime, Datelike, Duration, NaiveDateTime, NaiveTime, TimeZone, Utc};

use super::{MINUTES_PER_DAY, Schedule};
use crate::types::Millis;

impl Schedule {
    /// The first instant after `after`, and no later than `limit`, at which the venue turns from shut to open;
    /// `None` if there is none, or for a schedule that is always open. A schedule turns open at a weekly window's open
    /// on its day, at a local midnight (where a closed date ends), at the end of a closure and at the start of a
    /// special session, so only those instants are checked: a few for each day of the span, whatever its length in
    /// minutes. An open inside a local hour the clocks skip is not one of them.
    pub(crate) fn next_open_after(&self, after: Millis, limit: Millis) -> Option<Millis> {
        let Schedule::Weekly { tz, windows, closures, special_sessions, .. } = self else { return None };
        let local =
            |ts: Millis| DateTime::<Utc>::from_timestamp_millis(ts).map(|utc| utc.with_timezone(tz).naive_local());
        let (first, last) = (local(after)?.date() - Duration::days(1), local(limit)?.date() + Duration::days(1));
        let mut candidates: Vec<NaiveDateTime> =
            closures.iter().map(|p| p.to).chain(special_sessions.iter().map(|p| p.from)).collect();
        let mut day = first;
        while day <= last {
            candidates.push(day.and_time(NaiveTime::MIN));
            for window in windows {
                let minute = window.open.0;
                if minute / MINUTES_PER_DAY == day.weekday().num_days_from_monday() {
                    let time = NaiveTime::from_hms_opt(minute % MINUTES_PER_DAY / 60, minute % 60, 0)?;
                    candidates.push(day.and_time(time));
                }
            }
            day += Duration::days(1);
        }
        let first_millisecond =
            |at: DateTime<_>| at.timestamp_millis() + i64::from(!at.timestamp_subsec_nanos().is_multiple_of(1_000_000));
        candidates
            .into_iter()
            .flat_map(|at| {
                let at = tz.from_local_datetime(&at);
                [at.earliest(), at.latest()]
            })
            .flatten()
            .map(first_millisecond)
            .filter(|at| after < *at && *at <= limit)
            .filter(|at| self.is_open(*at) && !self.is_open(*at - 1))
            .min()
    }
}
