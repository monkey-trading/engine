//! Implements a token bucket on the sequencer's timestamps. A bucket contains up to a burst of tokens, and refills at
//! a rate of tokens a minute. It stores what it has used rather than what it contains. A bucket that has never been
//! spent is therefore its default, which uses no room in a leaf.

use serde::{Deserialize, Serialize};

use crate::types::Millis;

/// The units in one token. A rate of `per_minute` tokens a minute drains `per_minute` units each millisecond.
const UNITS_PER_TOKEN: u64 = 60_000;

/// A rate of tokens a minute, with the most tokens that a bucket contains at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    /// The tokens a bucket regains each minute.
    pub per_minute: u64,
    /// The most tokens that a bucket contains.
    pub burst: u64,
}

impl Rate {
    /// Returns a rate of `per_second` tokens a second, whose burst is `seconds` seconds of the rate.
    pub const fn per_second(per_second: u64, seconds: u64) -> Self {
        Rate { per_minute: per_second * 60, burst: per_second * seconds }
    }

    /// Returns the units in a full bucket.
    fn capacity(self) -> u64 {
        self.burst.saturating_mul(UNITS_PER_TOKEN)
    }
}

/// A bucket's spending. `used` is the units in use at `at`, which drain at the bucket's rate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The units in use at `at`. Zero for a full bucket.
    pub used: u64,
    /// The time `used` was last set.
    pub at: Millis,
}

impl Bucket {
    /// Returns whether the bucket has never been spent.
    pub fn is_default(&self) -> bool {
        *self == Bucket::default()
    }

    /// Returns the units in use at `now`, after the rate has drained them since `at`.
    fn used_at(&self, now: Millis, rate: Rate) -> u64 {
        let elapsed = u64::try_from(now.saturating_sub(self.at)).unwrap_or(0);
        self.used.saturating_sub(elapsed.saturating_mul(rate.per_minute))
    }

    /// Returns whether the bucket contains a whole token at `now`.
    pub fn holds(&self, now: Millis, rate: Rate) -> bool {
        self.used_at(now, rate).saturating_add(UNITS_PER_TOKEN) <= rate.capacity()
    }

    /// Takes a token at `now` if the bucket contains one, and returns whether it did.
    pub fn take(&mut self, now: Millis, rate: Rate) -> bool {
        if !self.holds(now, rate) {
            return false;
        }
        *self = Bucket { used: self.used_at(now, rate) + UNITS_PER_TOKEN, at: now };
        true
    }

    /// Takes a token at `now` if the bucket contains one. Otherwise the bucket stays as it is.
    pub fn spend(&mut self, now: Millis, rate: Rate) {
        let _ = self.take(now, rate);
    }

    /// Returns the milliseconds from `now` until the bucket contains a whole token. The result is zero when it contains
    /// one.
    pub fn wait_ms(&self, now: Millis, rate: Rate) -> u64 {
        let short = self.used_at(now, rate).saturating_add(UNITS_PER_TOKEN).saturating_sub(rate.capacity());
        short.div_ceil(rate.per_minute.max(1))
    }
}

#[cfg(test)]
mod tests;
