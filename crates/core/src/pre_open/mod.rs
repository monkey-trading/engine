//! The pre-open window, from `V112`.
//!
//! Prices come from outside, so a market that reopens has no price to discover: its problems are the race for
//! the first price, stale intentions after a rollback, and the triggers that would all fire on that first price.
//! A market therefore reopens through a window in which nothing fills, then at one price:
//!
//! - **Entry.** After a rollback, the node's `ResumeAfterRollback` puts every market in the window for the
//!   parameters' `rollback_ms` (`rollback`). Before every open of its session, a market enters it once it is
//!   shut and opens within `session_ms`, so the window ends at the open and delays nothing. A market marked
//!   before that opens with no window before it, as when no command fell inside one, enters a window that has
//!   already ended. An always-open market enters it only after a rollback. Windows that overlap run to the later
//!   end.
//! - **Window.** The market reads as shut while its window runs, so no resting order, level or close-out fills
//!   in it and it takes no mark. It takes orders, cancels and level changes: a market order waits as an order
//!   of its own kind, using a resting-order slot, and a guaranteed stop, which is not set while a market cannot
//!   trade, is refused on it.
//! - **Reopening.** At the first stamp from the window's end at which the market is in its session and has an
//!   index, it takes that index as its one reopening price (`reopen`). Its guaranteed stops the price passes fill
//!   at their levels first, as on any price, then the waiting and triggered reduce-only orders in order id order,
//!   which is sequence order, then the levels the price reaches, in account order, then every other waiting
//!   and triggered order in order id order. Each fill pays the spread of the stress level in force; house caps
//!   and margin apply to each in that order, and the market's close-outs then run at the same price.

mod bounds;
mod reopen;
mod rollback;

pub(crate) use bounds::spend_pre_open_notice;
pub use rollback::{Rollback, RollbackRecord};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::event::Event;
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

/// The longest either window may run: a day.
pub const MAX_PRE_OPEN_WINDOW_MS: Millis = 24 * 60 * 60 * 1000;

/// How long a market's pre-open window runs: after a rollback, and before an open of its session, ending at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreOpenWindows {
    pub rollback_ms: Millis,
    pub session_ms: Millis,
}

/// A market's pre-open window: nothing fills in the market until its reopening, the first stamp from `until`
/// at which it is in its session and has an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreOpen {
    pub until: Millis,
}

impl PreOpenWindows {
    /// Checks both windows run, and for at most `MAX_PRE_OPEN_WINDOW_MS`.
    /// Error cases:
    /// - a window of zero or less, which would take no order before its reopening
    /// - a window longer than `MAX_PRE_OPEN_WINDOW_MS`
    pub fn validate(&self) -> Result<(), String> {
        for (name, ms) in [("rollback_ms", self.rollback_ms), ("session_ms", self.session_ms)] {
            if !(1..=MAX_PRE_OPEN_WINDOW_MS).contains(&ms) {
                return Err(format!("pre-open {name} must be in 1..={MAX_PRE_OPEN_WINDOW_MS}"));
            }
        }
        Ok(())
    }
}

impl Engine {
    /// The pre-open windows in force: from `V112`, those the parameters name.
    pub(crate) fn pre_open_windows(&self) -> Option<PreOpenWindows> {
        if self.protocol_version < ProtocolVersion::V112 {
            return None;
        }
        self.params.as_ref().and_then(|params| params.pre_open)
    }

    /// Whether a market order in `market` waits for its reopening rather than filling: from `V112`, while the
    /// market is in a pre-open window or waits for its reopening price after one.
    pub(crate) fn waits_for_reopening(&self, market: MarketId) -> bool {
        self.protocol_version >= ProtocolVersion::V112 && self.markets[&market].pre_open.is_some()
    }

    /// From `V112`, brings `market`'s pre-open window to the sequenced time, given whether its session has it
    /// open (`scheduled`), and returns whether it reads as open: in its session, and past any window's end. A
    /// market shut now that opens within the session window enters one ending at the open; one in its session
    /// that read as shut, was in no window and has been marked before enters one that has already ended, so it
    /// reopens through it. A market listed afresh, never marked, opens as it always has.
    pub(crate) fn refresh_pre_open(&mut self, market: MarketId, scheduled: bool, events: &mut Vec<Event>) -> bool {
        let state = &self.markets[&market];
        let mut until = state.pre_open.map(|window| window.until);
        if let Some(windows) = self.pre_open_windows()
            && !state.spec.derived_mark()
            && !state.corporate_action_blocked
        {
            let (now, schedule) = (self.now, &state.spec.schedule);
            let ahead = now.saturating_add(windows.session_ms);
            if !scheduled {
                // Shut now and open a window on: the open, which `next_change` finds, is within it.
                if schedule.is_open(ahead)
                    && let Some(opens) = schedule.next_change(now, ahead)
                {
                    until = until.max(Some(opens));
                }
            } else if !state.open && until.is_none() && state.mark.is_some() {
                until = Some(now);
            }
        }
        if let Some(until) = until {
            self.extend_pre_open(market, until, events);
        }
        scheduled && until.is_none_or(|until| self.now >= until)
    }

    /// Runs `market`'s pre-open window to at least `until`, emitting the window's end when it moves: windows
    /// that overlap run to the later end.
    pub(crate) fn extend_pre_open(&mut self, market: MarketId, until: Millis, events: &mut Vec<Event>) {
        let held = self.markets[&market].pre_open;
        if held.is_some_and(|window| window.until >= until) {
            return;
        }
        self.markets.get_mut(&market).expect("listed").pre_open = Some(PreOpen { until });
        events.push(Event::MarketPreOpen { market, until });
    }
}
