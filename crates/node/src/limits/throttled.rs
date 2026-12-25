//! An alert raised at most once a minute, for the caps a flood of clients fills.

use std::fmt::Display;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use tracing::warn;

use crate::limits::ALERT_EVERY;

/// A Warning alert raised at most once per `ALERT_EVERY`, so a flood or a failure that repeats logs
/// one line rather than one per occurrence.
pub(crate) struct ThrottledAlert {
    name: &'static str,
    message: &'static str,
    last: Mutex<Option<Instant>>,
}

impl ThrottledAlert {
    /// An alert named `name` that logs `message`, not yet raised.
    pub(crate) fn new(name: &'static str, message: &'static str) -> Self {
        Self { name, message, last: Mutex::new(None) }
    }

    /// Raises the alert with `detail`, unless it was raised within `ALERT_EVERY`.
    pub(crate) fn raise(&self, detail: &dyn Display) {
        if self.due(Instant::now()) {
            warn!(alert = self.name, "{}: {detail}", self.message);
        }
    }

    /// Whether a refusal at `now` raises the alert, recording `now` when it does.
    pub(crate) fn due(&self, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let due = last.is_none_or(|at| now.saturating_duration_since(at) >= ALERT_EVERY);
        if due {
            *last = Some(now);
        }
        due
    }
}
