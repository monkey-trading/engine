//! When `apply` counts a command's units, and how: not at all where the bound keeps it clear of the horizon, in place
//! unit by unit where the bound keeps the guard from falling due, else first on a copy of the engine for the verdict.

use crate::command::Sequenced;
use crate::engine::Engine;
use crate::event::Event;
use crate::machine::horizon::{Mode, Standing, TAIL_UNITS_PER_FILLED_ACCOUNT, Unit, Verdict};
use crate::machine::{CommandInput, Continuation};
use crate::protocol::ProtocolVersion;
use crate::types::Millis;

/// How `apply` runs a command from `V120` (`Engine::foresee`).
pub(crate) enum Foresight {
    /// Uncounted: its bound keeps it below the units `Engine::counts` names.
    Uncounted,
    /// Unit by unit on the engine, counted as it runs: its bound keeps the guard from falling due.
    InPlace,
    /// Counted first on a copy of the engine, with the verdict the count gives, `None` where it fits.
    Copied(Option<Verdict>),
}

impl Engine {
    /// The fewest units at which the guard can be due for a command stamped `ts`: the horizon less its reserve, less,
    /// where a catch-up boundary falls before the stamp, the room a boundary's point keeps when every account is one a
    /// fill touched. With none before it, a command keeps no boundary's point.
    pub(crate) fn guard_floor(&self, ts: Millis) -> u64 {
        if !self.boundary_before(ts) {
            return self.horizon.guard_at();
        }
        let room = (self.accounts.len() as u64).saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
        self.horizon.guard_at().saturating_sub(room)
    }

    /// Whether `apply` counts a command stamped `ts` whose bound is `bound`: one that could take a sixteenth of the
    /// horizon, or reach the fewest units the guard can be due at.
    pub(crate) fn counts(&self, bound: u64, ts: Millis) -> bool {
        bound >= self.horizon.near().min(self.guard_floor(ts))
    }

    /// From `V120`, how `apply` runs `sequenced` when the bound says its trace could take a sixteenth of the horizon or
    /// reach the guard's floor (`Engine::counts`): in place, unit by unit, where the bound keeps it below the fewest
    /// units the guard can be due at with every account's room taken, so no return can fall due; else counted unit by
    /// unit on a copy of this engine first, for the verdict the count gives.
    pub(crate) fn foresee(&mut self, sequenced: &Sequenced) -> Foresight {
        self.trace_units = None;
        if self.protocol_version < ProtocolVersion::V120 {
            return Foresight::Uncounted;
        }
        let bound = self.trace_bound(sequenced);
        if !self.counts(bound, sequenced.ts) {
            return Foresight::Uncounted;
        }
        let room = (self.accounts.len() as u64).saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
        if bound < self.horizon.guard_at().saturating_sub(room) {
            return Foresight::InPlace;
        }
        let (units, verdict) = self.count(sequenced);
        self.trace_units = Some(units);
        Foresight::Copied(verdict)
    }

    /// Runs `sequenced` on this engine unit by unit, counting its units, as `foresee` decided: the guard cannot fall due
    /// below its floor, so the units are `apply`'s, and their events its. `apply` has checked the command's seq and
    /// stamp.
    pub(crate) fn apply_in_place(&mut self, sequenced: &Sequenced) -> Vec<Event> {
        let input = CommandInput::new(sequenced.clone(), None);
        let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
        // As a step takes its unit, at the command's stamp with the derived indexes built.
        self.command_ms = sequenced.ts;
        self.ensure_hot_indexes();
        let mut events = Vec::new();
        while continuation.halted.is_none() {
            match self.unit(&mut continuation, &input, Mode::Count, Standing::default()) {
                Ok(Unit::Ran(report)) => {
                    events.extend(report.events);
                    continuation.units += 1;
                }
                Ok(Unit::Due(_)) => unreachable!("below its floor the guard is never due"),
                Err(error) => unreachable!("each unit apply takes runs from the last: {error}"),
            }
        }
        self.trace_units = Some(continuation.units);
        events
    }

    /// The units `sequenced` takes from this state, counted on a copy of the engine, up to where the guard returns it
    /// to a restore point: for tests that hold the bound to the count.
    #[doc(hidden)]
    pub fn count_units(&self, sequenced: &Sequenced) -> u64 {
        self.count(sequenced).0
    }

    /// Counts `sequenced`'s units on a copy of this engine to its halt, or to the guard and the verdict there.
    fn count(&self, sequenced: &Sequenced) -> (u64, Option<Verdict>) {
        let mut copy = self.trace_copy(sequenced.ts);
        let input = CommandInput::new(sequenced.clone(), None);
        let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
        while continuation.halted.is_none() {
            // The copy holds this engine's state, at which `apply` checked the command's seq and stamp: each unit it
            // takes, `apply` takes.
            match copy
                .unit(&mut continuation, &input, Mode::Count, Standing::default())
                .expect("the copy takes every unit apply takes")
            {
                Unit::Ran(_) => continuation.units += 1,
                Unit::Due(verdict) => return (continuation.units, Some(verdict)),
            }
        }
        (continuation.units, None)
    }

    /// A copy of this engine at its horizon, for `foresee`'s count of a command stamped `ts`.
    fn trace_copy(&self, ts: Millis) -> Engine {
        // Every field is a map, list, string or integer.
        let state = serde_json::to_vec(self).expect("the engine encodes");
        let mut copy = Engine { horizon: self.horizon, ..Engine::default() };
        copy.restore_state(&state, ts);
        copy
    }
}
