//! The dispute's horizon on the sequencer (`engine_core::machine::horizon`): Warning `trace_horizon_near` for a
//! command that took a sixteenth of it, Critical `trace_horizon_refused` for a command the engine undid and refused
//! at it, and Critical `trace_horizon_stalled` for a catch-up no later command moves past, one the guard could not
//! defer past its first boundary or a `Tick` refused at it, at which sequencing halts until a release raises the
//! horizon.

use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use tracing::{error, warn};

use crate::sequencer::Sequencer;

/// A production build runs to the release's horizon, whichever crate turned `engine-core`'s `short-horizon` on.
const _: () = assert!(
    !cfg!(feature = "production") || engine_core::machine::TRACE_HORIZON == 1 << 32,
    "no short-horizon in production"
);

impl Sequencer {
    /// Raises the horizon's alerts for `sequenced`, applied with `events`, and halts sequencing for a stalled
    /// catch-up: the command is logged, and nothing after it is stamped before a restart.
    pub(in crate::sequencer) fn note_trace(&mut self, sequenced: &Sequenced, events: &[Event]) {
        let horizon = self.engine.horizon();
        if self.engine.trace_units().is_some() {
            self.metrics.trace_counted.inc();
        }
        if let Some(units) = self.engine.trace_units().filter(|units| *units >= horizon.near()) {
            warn!(
                alert = "trace_horizon_near",
                "seq {} took {units} micro-steps of the dispute's horizon of {}; a sixteenth of it is {}",
                sequenced.seq,
                horizon.units,
                horizon.near()
            );
        }
        let Some(boundary) = events.iter().find_map(|event| match event {
            Event::TraceHorizonRefused { boundary, .. } => Some(*boundary),
            _ => None,
        }) else {
            return;
        };
        let kind = command_kind(sequenced);
        let tick = matches!(sequenced.cmd, Command::Tick);
        if boundary.is_none() && !tick {
            // Each refused instruction is an episode of its own.
            error!(
                alert = "trace_horizon_refused",
                kind,
                seq = sequenced.seq,
                "seq {} reached the dispute's horizon of {} micro-steps and was undone and refused",
                sequenced.seq,
                horizon.units
            );
            return;
        }
        self.horizon_stalled = true;
        self.metrics.trace_horizon_stalled.set(1);
        // Each command first catches up as far as its stamp, so none can pass the boundary this one stopped at.
        error!(
            alert = "trace_horizon_stalled",
            "seq {} ({kind}) reached the dispute's horizon of {} micro-steps {}; sequencing halts until a release \
             raises the horizon",
            sequenced.seq,
            horizon.units,
            boundary.map_or("as a tick".to_owned(), |at| format!(
                "in a catch-up it could not defer past its first boundary, at {at}"
            ))
        );
    }
}

/// The kind of `sequenced`'s command, the tag its canonical JSON carries.
fn command_kind(sequenced: &Sequenced) -> String {
    let tags = serde_json::to_value(&sequenced.cmd).ok();
    tags.as_ref().and_then(|tags| tags.get("type")?.as_str().map(str::to_owned)).unwrap_or_default()
}
