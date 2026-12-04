//! The rollover's time arithmetic.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};

use super::Rollover;
use crate::types::Millis;

impl Rollover {
    /// Checks the time exists.
    /// Error cases:
    /// - an hour above 23 or a minute above 59
    pub fn validate(&self) -> Result<(), String> {
        if self.hour > 23 || self.minute > 59 {
            return Err("invalid rollover time".into());
        }
        Ok(())
    }

    /// The first rollover strictly after `ts`. In a DST gap, where the wall time does not exist,
    /// the rollover happens an hour later in wall-clock terms.
    pub fn next_after(&self, ts: Millis) -> Millis {
        // `Engine::apply` refuses stamps past `types::MAX_STAMP_MS`, so the calendar always has a
        // representable next day here, whatever the time zone or a DST gap does to the wall clock.
        let mut date = self.local_date(ts);
        loop {
            if let Some(at) = self.on(date).filter(|at| *at > ts) {
                return at;
            }
            date = date.succ_opt().expect("date in range");
        }
    }

    /// The last rollover strictly before `ts`, as `next_after` places each.
    pub fn previous_before(&self, ts: Millis) -> Millis {
        let mut date = self.local_date(ts);
        loop {
            if let Some(at) = self.on(date).filter(|at| *at < ts) {
                return at;
            }
            // Engine stamps start in 1970, and the day before it is representable too.
            date = date.pred_opt().expect("date in range");
        }
    }

    /// The local calendar date at `ts`.
    fn local_date(&self, ts: Millis) -> NaiveDate {
        DateTime::<Utc>::from_timestamp_millis(ts).expect("engine time in range").with_timezone(&self.tz).date_naive()
    }

    /// The rollover on local `date`: its wall time there, or an hour later in a DST gap.
    fn on(&self, date: NaiveDate) -> Option<Millis> {
        // `validate` rules out an hour or minute that does not exist.
        let naive = date.and_hms_opt(self.hour, self.minute, 0).expect("validated time");
        let at = self
            .tz
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| self.tz.from_local_datetime(&(naive + Duration::hours(1))).earliest());
        at.map(|t| t.timestamp_millis())
    }
}
