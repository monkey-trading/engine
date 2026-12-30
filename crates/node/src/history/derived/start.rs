//! This module chooses where a replay that derives a command's rows again starts.
//!
//! The replay starts from the newest daily snapshot that the node holds and that is early enough, with its engine
//! at the snapshot's checkpoint. When no snapshot is early enough, the replay starts from genesis with an empty
//! engine. The replay reads only the log after its start, so the segments before that need not be on this host.
//!
//! Only a snapshot listed under its canonical name, whose file the host holds, is used. A snapshot that the
//! archive's bucket holds in place of the host is older than the host's window. The window holds a snapshot before
//! each of its commands (`daily_snapshots::upload`).
//!
//! A snapshot's file comes from the host and may be of any format. Each command's logged events must therefore be
//! the events that the replay gives. Those events include each rollover's `financing_applied` and its root over the
//! rows, against which a read checks the rows.
//!
//! This module does not store the rows that the replay derives. `derived::store` stores them.

use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::Engine;
use engine_core::event::Event;
use tracing::{info, warn};

use crate::daily_snapshots::{self, Listed};
use crate::log::CommandEntry;

/// How many of the newest snapshots that are early enough a replay tries before it starts from genesis, 3.
const ATTEMPTS: usize = 3;

/// Returns the engine that a replay starts from, which is the engine at the checkpoint of the newest snapshot
/// listed in `snapshots` that `fits`. Each snapshot that does not load raises a warning.
///
/// The engine is empty, which is the state before genesis, in two cases:
///
/// - no snapshot fits;
/// - none of the newest `ATTEMPTS` snapshots that fit loads.
pub(crate) fn engine_from(snapshots: Option<&Path>, fits: impl Fn(&Listed) -> bool) -> Engine {
    let Some(dir) = snapshots else { return Engine::new() };
    for listing in newest(dir, fits) {
        match daily_snapshots::load(&dir.join(&listing.file)) {
            Ok(snapshot) => {
                info!(seq = listing.seq, "re-deriving rows from the daily snapshot at seq {}", listing.seq);
                return snapshot.engine;
            }
            Err(e) => warn!(seq = listing.seq, "a daily snapshot does not load, so an earlier one is tried: {e:#}"),
        }
    }
    Engine::new()
}

/// Returns the newest `ATTEMPTS` snapshots listed in `dir` that `fits` and whose file the host holds, newest first.
/// Returns none when the listing cannot be read.
pub(crate) fn newest(dir: &Path, fits: impl Fn(&Listed) -> bool) -> Vec<Listed> {
    match daily_snapshots::read_manifest(dir) {
        Ok(listed) => listed
            .into_iter()
            .rev()
            .filter(|listing| fits(listing) && daily_snapshots::canonical(listing) && dir.join(&listing.file).exists())
            .take(ATTEMPTS)
            .collect(),
        Err(e) => {
            warn!("the daily snapshots cannot be listed, so rows are derived from genesis: {e:#}");
            Vec::new()
        }
    }
}

/// Returns whether a replay whose engine stands at `at` goes on to the command at `seq`. An `at` of `None` means
/// the engine is before genesis.
///
/// The replay goes on when both of these hold:
///
/// - its engine is before `seq`;
/// - the newest snapshot in `snapshots` before `seq` is not past the engine, or there is no such snapshot.
pub(crate) fn goes_on(at: Option<u64>, seq: u64, snapshots: Option<&Path>) -> bool {
    let newest = snapshots.and_then(|dir| newest(dir, |listing| listing.seq < seq).into_iter().next());
    at < Some(seq) && newest.is_none_or(|listing| Some(listing.seq) <= at)
}

/// Applies `logged`, a command that the log holds, to `engine`, and returns the events. The events that the engine
/// gives must match those that the command logs.
/// Error cases:
/// - the command does not apply
/// - the command's logged events differ from the engine's
pub(crate) fn apply_logged(engine: &mut Engine, logged: &CommandEntry) -> anyhow::Result<Vec<Event>> {
    let at = logged.sequenced.seq;
    let events = engine.apply(&logged.sequenced).with_context(|| format!("re-deriving at seq {at}"))?;
    // No root is computed here, and computing a root is the only thing that drains the engine's record of changed
    // keys. The record is therefore dropped here, or it would grow with every order the log ever held.
    engine.discard_changed_keys();
    ensure!(
        logged.events.as_ref().is_none_or(|logged| *logged == events),
        "events logged at seq {at} differ from the events replay gives"
    );
    Ok(events)
}
