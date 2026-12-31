//! The binaries' settlement windows: each counted forward before a command acts, the next one past found in order from
//! the last, and, from `V109`, an expiry's strikes marked at what they pay once it has passed.

use std::collections::BTreeMap;
use std::ops::Bound;

use serde::{Deserialize, Serialize};

use super::{BINARY_ID_BASE, ExpiryKind, SettlementWindow};
use crate::Fixed;
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

/// An underlying's expiry of one kind: what settles together.
pub(super) type Due = (MarketId, Millis, ExpiryKind);

/// The marking of the expiries past: the one marked last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Marking {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<Due>,
}

impl Engine {
    /// The index mid `underlying` held when the last command, at `last_now`, left it and the time its quotes stop
    /// pricing it: when fewer than `min_sources` of them are still fresh. `None` while it has no index. From `V112` an
    /// underlying in a pre-open window, processed at no index while it cannot trade, holds the index its quotes gave
    /// then: the window holds trading, not the index a settlement averages.
    fn binary_index(&self, underlying: MarketId, last_now: Millis) -> Option<(Fixed, Millis)> {
        let market = self.markets.get(&underlying)?;
        let mid = match market.processed_index {
            Some(index) => index.mid,
            None if self.protocol_version >= ProtocolVersion::V112 && market.pre_open.is_some() => {
                market.index(last_now).ok()?.mid
            }
            None => return None,
        };
        let rules = market.spec.price_rules();
        let mut expiries: Vec<Millis> = market.quotes.values().map(|quote| quote.ts + rules.max_age_ms).collect();
        expiries.sort_unstable_by(|a, b| b.cmp(a));
        let valid_until = expiries.get(rules.min_sources.saturating_sub(1)).copied().unwrap_or(self.now);
        Some((mid, valid_until))
    }

    /// From `V107`, counts each settlement window forward to the sequenced time, or to its expiry, with the index its
    /// underlying held through the interval, which is the state the last command left: nothing changes between two
    /// commands, but its quotes age, and the interval after they stop pricing it counts as missing. Called before the
    /// command acts, `last_now` the last command's time. A window that expired by then was counted to its expiry by
    /// that command, as a ladder lists only once its window starts after the sequenced time, so the walk takes only
    /// the windows expiring after it.
    pub(crate) fn count_binary_windows(&mut self, last_now: Millis) {
        if self.protocol_version < ProtocolVersion::V107 || self.binaries.windows.is_empty() {
            return;
        }
        let now = self.now;
        let indices: BTreeMap<MarketId, Option<(Fixed, Millis)>> = self
            .binaries
            .windows
            .keys()
            .map(|underlying| (*underlying, self.binary_index(*underlying, last_now)))
            .collect();
        for (underlying, windows) in &mut self.binaries.windows {
            for (expiry, kinds) in windows.range_mut((Bound::Excluded(last_now), Bound::Unbounded)) {
                for window in kinds.values_mut() {
                    window.count(now.min(*expiry), indices[underlying]);
                }
            }
        }
    }

    /// Whether `due`'s window is held and its expiry is at or before `now`.
    pub(super) fn holds_expired(&self, (underlying, expiry, kind): Due, now: Millis) -> bool {
        let kinds = self.binaries.windows.get(&underlying).and_then(|windows| windows.get(&expiry));
        expiry <= now && kinds.is_some_and(|kinds| kinds.contains_key(&kind))
    }

    /// The expiry past after `after`, by underlying, time and kind, whose window is held, with whether it is void and
    /// its average: the windows are counted to their expiries, so each outcome is fixed whichever command settles it.
    /// It looks only past `after`: the other kinds of its expiry, its underlying's later expiries past, then each later
    /// underlying's first expiry past.
    pub(super) fn next_expired(&self, after: Option<Due>) -> Option<(Due, bool, Option<Fixed>)> {
        let (windows, now) = (&self.binaries.windows, self.now);
        let in_after = after.and_then(|(underlying, expiry, kind)| {
            let expiries = windows.get(&underlying).filter(|_| expiry <= now)?;
            let kinds = expiries.get(&expiry).and_then(|kinds| first(underlying, expiry, kinds, Bound::Excluded(kind)));
            kinds.or_else(|| {
                expiries
                    .range((Bound::Excluded(expiry), Bound::Included(now)))
                    .find_map(|(at, kinds)| first(underlying, *at, kinds, Bound::Unbounded))
            })
        });
        let from = after.map_or(Bound::Unbounded, |(underlying, ..)| Bound::Excluded(underlying));
        let found = in_after.or_else(|| {
            windows.range((from, Bound::Unbounded)).find_map(|(underlying, expiries)| {
                expiries.range(..=now).find_map(|(at, kinds)| first(*underlying, *at, kinds, Bound::Unbounded))
            })
        });
        found.map(|(due, window)| (due, window.void(window.window_ms), window.average()))
    }

    /// From `V109`, marks the strikes of `due`, an expiry past, at what a yes contract of each pays: 1 when the average
    /// is at or above its strike, else 0. A void expiry's strikes keep their marks. Only the engine lists binaries, at
    /// ids from `BINARY_ID_BASE`.
    pub(super) fn mark_due(&mut self, (underlying, expiry, kind): Due, void: bool, average: Option<Fixed>) {
        if void {
            return;
        }
        let strikes: Vec<(MarketId, Fixed)> = self
            .markets
            .range((Bound::Included(BINARY_ID_BASE), Bound::Unbounded))
            .filter(|(_, market)| market.spec.binary_underlying() == Some(underlying))
            .filter_map(|(id, market)| market.spec.binary().map(|binary| (*id, binary)))
            .filter(|(_, binary)| (binary.underlying, binary.expiry_ms, binary.kind) == (underlying, expiry, kind))
            .filter(|(_, binary)| binary.expiry_ms <= self.now)
            .map(|(id, binary)| (id, binary.strike))
            .collect();
        for (market, strike) in strikes {
            let pays = if yes_wins(void, average, strike) { Fixed::from_int(1) } else { Fixed::ZERO };
            if self.markets[&market].mark != Some(pays) {
                self.markets.get_mut(&market).expect("a due market is listed").mark = Some(pays);
            }
        }
    }
}

/// Whether a strike at `strike` pays its yes side: the expiry is not void and its average is at or above the strike.
pub(super) fn yes_wins(void: bool, average: Option<Fixed>, strike: Fixed) -> bool {
    !void && average.is_some_and(|average| average >= strike)
}

/// The first window of `kinds`, `underlying`'s expiry at `expiry`, from `from` on.
fn first(
    underlying: MarketId,
    expiry: Millis,
    kinds: &BTreeMap<ExpiryKind, SettlementWindow>,
    from: Bound<ExpiryKind>,
) -> Option<(Due, &SettlementWindow)> {
    kinds.range((from, Bound::Unbounded)).next().map(|(kind, window)| ((underlying, expiry, *kind), window))
}
