//! The pre-open window, from `V112`.
//!
//! Prices come from outside, so a market that reopens has no price to discover: its problems are the race for
//! the first price, stale intentions after a rollback, and the triggers that would all fire on that first price.
//! A market therefore reopens through a window in which nothing fills, then at one price:
//!
//! - **Entry.** After a rollback, the node's `ResumeAfterRollback` puts every market in the window for the parameters'
//!   `rollback_ms` (`rollback`). Before every open of its session, a market enters it once it is shut and opens within
//!   `session_ms`, so the window ends at the open and delays nothing. In protocol version `V115` and later, any open
//!   within `session_ms` counts, whether or not the session still runs at the end of that span. The engine finds that
//!   open with `Schedule::next_open_after` (`session/opens.rs`), from the instants at which a schedule can turn open.
//!   When the span crosses a change of the market's UTC offset, the engine instead checks the span a minute at a time.
//!   It then misses an open that falls between two whole minutes. In protocol versions up to `V114`, a market enters
//!   the window only when its session has it open at the end of that span. A market marked before that opens with no
//!   window before it, as when no command fell inside one or its whole closure fell between two commands, enters a
//!   window that has already ended. An always-open market enters it only after a rollback. Windows that overlap run to
//!   the later end.
//! - **Window.** The market reads as shut while its window runs, so no resting order, level or close-out fills
//!   in it and it takes no mark. It takes orders, cancels and level changes: a market order waits as an order
//!   of its own kind, using a resting-order slot, and a guaranteed stop, which is not set while a market cannot
//!   trade, is refused on it. A close-all entry for the market is rejected as `MarketClosed`, because a close-all
//!   fills at once and does not wait. A multi-leg order with a leg in the market is rejected as `MarketClosed` for
//!   the same reason.
//! - **Reopening.** At the first stamp from the window's end at which the market is in its session and has an
//!   index, it takes that index as its one reopening price (`reopen`); until then it reads as shut. Its guaranteed
//!   stops the price passes fill at their levels first, as on any price, then the waiting and triggered reduce-only
//!   orders and the levels the price reaches, together in sequence order (an order's id, a level's
//!   `PositionLevels::sequence`), then every other waiting and triggered order in order id order. A waiting market
//!   order fills at the reopening price with no slippage check against the price it quoted. A level a fill's move
//!   of the stress level brings within reach fills before the next order, among the closes left, and the levels are
//!   counted once more after the last order. From `V115` the levels a triggered fill attaches take their
//!   turn among the closes left, not at once. Each fill pays the spread of the stress level in force;
//!   house caps and margin apply to each in that order, and the market's close-outs then run at the same price.

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

mod bounds;
pub(crate) use bounds::spend_pre_open_notice;
mod place;
mod reopen;
pub(crate) use reopen::{Awaiting, GUARANTEED_STOP_WAITING, ReopenStage, Reopening};
mod rollback;
pub use rollback::{Rollback, RollbackRecord};

/// The longest either window may run: a day.
pub const MAX_PRE_OPEN_WINDOW_MS: Millis = 24 * 60 * 60 * 1000;

/// How long a market's pre-open window runs: after a rollback, and before an open of its session, ending at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PreOpenWindows {
    pub rollback_ms: Millis,
    pub session_ms: Millis,
}

/// A market's pre-open window: nothing fills in the market from `from`, the sequenced time it entered the window,
/// until its reopening, the first stamp from `until` at which it is in its session and has an index. A window that
/// another extends keeps its `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PreOpen {
    pub from: Millis,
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
    /// For an activation to `version`: crossing `V115` starts the sessions' refresh time at the activation's stamp
    /// where no refresh has set it, so a closure between the activation and the first refresh is read as one.
    pub(crate) fn start_sessions_refresh(&mut self, version: ProtocolVersion) {
        if self.protocol_version < ProtocolVersion::V115 && version >= ProtocolVersion::V115 {
            self.sessions_at.get_or_insert(self.now);
        }
    }

    /// The pre-open windows in force: from `V112`, those the parameters name.
    pub(crate) fn pre_open_windows(&self) -> Option<PreOpenWindows> {
        if self.protocol_version < ProtocolVersion::V112 {
            return None;
        }
        self.params.as_ref().and_then(|params| params.pre_open)
    }

    /// Whether a market order in `market` waits for its reopening rather than filling: from `V112`, while the
    /// market is in a pre-open window, or after its end while it is in its session waiting for its reopening price.
    /// A window that ended while the market is shut takes none: it reopens through its next opening's window.
    pub(crate) fn waits_for_reopening(&self, market: MarketId) -> bool {
        let state = &self.markets[&market];
        let in_session = || state.spec.schedule().is_open(self.now) && !state.corporate_action_blocked;
        self.protocol_version >= ProtocolVersion::V112
            && state.pre_open.is_some_and(|window| self.now < window.until || in_session())
    }

    /// From `V112`, brings `market`'s pre-open window to the sequenced time, given whether its session has it
    /// open (`scheduled`), and returns whether it reads as open: in its session and in no window, or opened for
    /// its reopening once its window ended (`Engine::open_reopenings`). A market shut now that opens within the
    /// session window enters one ending at the open, marked or not; one in its session that read as shut, was in no
    /// window and has been marked before enters one that has already ended, so it reopens through it. A market
    /// listed afresh and never marked, found in its session, opens as it always has.
    pub(crate) fn refresh_pre_open(&mut self, market: MarketId, scheduled: bool, events: &mut Events) -> bool {
        let state = &self.markets[&market];
        let (now, was_open) = (self.now, state.open);
        let mut until = state.pre_open.map(|window| window.until);
        if let Some(windows) = self.pre_open_windows()
            && !state.spec.derived_mark()
            && !state.corporate_action_blocked
        {
            let schedule = state.spec.schedule();
            let ahead = now.saturating_add(windows.session_ms);
            // A window ending after every open the scan could find already covers them.
            if !scheduled && until.is_none_or(|until| until < ahead) {
                if self.protocol_version < ProtocolVersion::V115 {
                    // Shut now and open a window on: the open, which `next_change` finds, is within it.
                    if schedule.is_open(ahead)
                        && let Some(opens) = schedule.next_change(now, ahead)
                    {
                        until = until.max(Some(opens));
                    }
                } else if !until
                    .is_some_and(|until| until > now && schedule.is_open(until) && !schedule.is_open(until - 1))
                    && let Some(opens) = schedule.next_open_after(now, ahead)
                {
                    // From `V115` an open anywhere in the lookahead counts, whether the session still runs at
                    // its end; a window already ending at an open is not scanned again.
                    until = until.max(Some(opens));
                }
            } else if scheduled && !was_open && until.is_none() && state.mark.is_some() {
                until = Some(now);
            }
        }
        if let Some(until) = until {
            self.extend_pre_open(market, until, events);
        }
        scheduled && until.is_none_or(|until| now >= until && was_open)
    }

    /// From `V112`, whether `market` was in a pre-open window at `at`, a boundary the command walks to at or before the
    /// sequenced time: in one now that it entered by `at`. One a resumption after a rollback opened after `at`, which
    /// then fell in the span rolled back or before it, does not cover `at`. A market still waiting for its reopening
    /// price at its close is in its window then.
    pub(crate) fn in_window_at(&self, market: MarketId, at: Millis) -> bool {
        self.markets[&market].pre_open.is_some_and(|window| window.from <= at)
    }

    /// From `V112`, whether `market` is in its session past its pre-open window's end, waiting for the index it reopens
    /// at: it reads as shut, though a price is due, so it counts as unpriced as an open market does.
    pub fn awaits_reopening(&self, market: MarketId) -> bool {
        self.markets.get(&market).is_some_and(|state| {
            !state.open
                && state.pre_open.is_some_and(|window| self.now >= window.until)
                && state.spec.schedule().is_open(self.now)
                && !state.corporate_action_blocked
        })
    }

    /// From `V112`, opens each market whose pre-open window has ended for its reopening, once it is in its session
    /// and has an index to reopen at, emitting the open: until then it reads as shut, so a level is measured from its
    /// mark and nothing fills. Its reopening runs as it is processed at that index (`Engine::reopen`).
    pub(crate) fn open_reopenings(&mut self, events: &mut Events) {
        if self.protocol_version < ProtocolVersion::V112 {
            return;
        }
        let now = self.now;
        let due: Vec<MarketId> = self
            .markets
            .iter()
            .filter(|(_, market)| !market.open && market.pre_open.is_some_and(|window| now >= window.until))
            .filter(|(_, market)| market.spec.schedule().is_open(now) && !market.corporate_action_blocked)
            .map(|(id, _)| *id)
            .filter(|id| self.priced_index(*id).is_some())
            .collect();
        for market in due {
            self.markets.get_mut(&market).expect("listed").open = true;
            events.push(Event::MarketOpened { market });
        }
    }

    /// From `V112`, reads as shut each marked market that its session shut and opened again since every session was
    /// last brought up (`Engine::sessions_at`), with no refresh reading it shut, so that refreshing its session now
    /// puts it into a pre-open window that has ended (`Engine::refresh_pre_open`): every reopening after a closure goes
    /// through one, observed or not. Called as the sessions are refreshed, at a command's time or at a boundary it
    /// walks to, so a boundary before the closure finds the market as it was. A derived mark takes no window, as at an
    /// observed open. It checks each minute of the span since the last refresh once for each open market, so the first
    /// refresh after a long outage walks the whole gap and the next walks nothing.
    pub(crate) fn enter_crossed_closures(&mut self, events: &mut Events) {
        let now = self.now;
        let Some(since) = self.sessions_at.filter(|since| *since < now) else { return };
        if self.pre_open_windows().is_none() {
            return;
        }
        let crossed: Vec<MarketId> = self
            .markets
            .iter()
            .filter(|(_, market)| market.open && market.pre_open.is_none() && market.mark.is_some())
            .filter(|(_, market)| !market.spec.derived_mark() && !market.corporate_action_blocked)
            .filter(|(_, market)| {
                market.spec.schedule().is_open(now) && !market.spec.schedule().open_throughout(since, now)
            })
            .map(|(id, _)| *id)
            .collect();
        for market in crossed {
            self.markets.get_mut(&market).expect("listed").open = false;
            events.push(Event::MarketClosed { market });
        }
    }

    /// Runs `market`'s pre-open window to at least `until`, from the sequenced time if it is in none, emitting the
    /// window's end when it moves: windows that overlap run to the later end, from the first one's start.
    pub(crate) fn extend_pre_open(&mut self, market: MarketId, until: Millis, events: &mut Events) {
        let held = self.markets[&market].pre_open;
        if held.is_some_and(|window| window.until >= until) {
            return;
        }
        let from = held.map_or(self.now, |window| window.from);
        self.markets.get_mut(&market).expect("listed").pre_open = Some(PreOpen { from, until });
        events.push(Event::MarketPreOpen { market, until });
    }
}
