//! When binaries expire: dailies every day at 08:00 UTC, weeklies every Friday at 08:00 UTC.

use super::ExpiryKind;
use crate::types::Millis;

const HOUR_MS: Millis = 3_600_000;
const DAY_MS: Millis = 24 * HOUR_MS;
/// The hour of the day, UTC, a bet expires at.
pub const EXPIRY_HOUR: Millis = 8;
/// The Unix epoch, 1970-01-01, was a Thursday; Friday is the day after it, counted from the epoch modulo seven.
const FRIDAY_FROM_EPOCH: Millis = 1;

/// The first expiry of `kind` strictly after `after_ms`.
pub fn next_expiry(kind: ExpiryKind, after_ms: Millis) -> Millis {
    let mut day = after_ms.div_euclid(DAY_MS);
    loop {
        let expiry = day * DAY_MS + EXPIRY_HOUR * HOUR_MS;
        let on_day = match kind {
            ExpiryKind::Daily => true,
            ExpiryKind::Weekly => day.rem_euclid(7) == FRIDAY_FROM_EPOCH,
        };
        if expiry > after_ms && on_day {
            return expiry;
        }
        day += 1;
    }
}

/// Whether `ms` is an expiry of `kind`.
pub fn is_expiry(kind: ExpiryKind, ms: Millis) -> bool {
    next_expiry(kind, ms - 1) == ms
}
