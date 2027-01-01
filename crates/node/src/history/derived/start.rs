//! This module chooses where a replay that derives a command's rows again starts.
//!
//! The replay starts from a daily snapshot that the node holds and that is early enough, with its engine at the
//! snapshot's checkpoint. It tries up to `ATTEMPTS` of the newest such snapshots, newest first, and starts from the
//! first that loads. When none loads, or none is early enough, the replay starts from genesis with an empty engine.
//! The replay reads only the log after its start, so the segments before that need not be on this host.
//!
//! Only a snapshot listed under its canonical name, whose file the host holds, is used. With `[archive]`, the host
//! can remove a snapshot once the bucket holds it (`daily_snapshots::upload`). The host keeps every snapshot inside
//! the local window, which is the `local_window` of `[daily_snapshots]`, counted back from the newest snapshot. The
//! host also keeps the newest snapshot before that window.
//!
//! A snapshot's file comes from the host and may be of any format. Each command's logged events must therefore be
//! the events that the replay gives. Those events include each rollover's `financing_applied` and its root over the
//! rows, against which a read checks the rows. A log entry that holds no events applies without this check
//! (`apply_logged`).
//!
//! This module does not store the rows that the replay derives. `derived::store` stores them.

use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::Engine;
use engine_core::event::Event;
use engine_core::types::Millis;
use tracing::{info, warn};

use crate::daily_snapshots::{self, Listed};
use crate::log::CommandEntry;

/// How many of the newest snapshots that are early enough a replay tries before it starts from genesis, 3.
const ATTEMPTS: usize = 3;

/// Returns the engine that a replay starts from. The engine is at the checkpoint of a snapshot listed in `snapshots`,
/// chosen from those that `newest` gives. Those snapshots are tried newest first, and the first that loads is used.
/// Each snapshot that does not load raises a warning.
///
/// The engine is empty, which is the state before genesis, in these cases:
///
/// - `snapshots` is `None`;
/// - `newest` gives no snapshot, as when the listing cannot be read;
/// - none of the snapshots that `newest` gives loads.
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

/// Returns the engine that the binary questions store starts from when it holds no command, before the command at
/// `seq`. `since` is the oldest instant whose rows the history serves.
///
/// The store starts at the newest daily snapshot stamped before `since` after which the host holds the log in `log`.
/// A strike with a served row was live at that snapshot, or was listed after it. When the host holds no such
/// snapshot, the store starts from genesis if the host holds the log from its start. Otherwise it starts at the oldest
/// snapshot before `seq` after which the host holds the log, which is the earliest point the host can read the log
/// from. With no log to read, it starts at the newest snapshot before `seq`.
pub(crate) fn terms_start(snapshots: Option<&Path>, log: Option<&Path>, seq: u64, since: Millis) -> Engine {
    let Some(log) = log else { return engine_from(snapshots, |listing| listing.seq < seq) };
    let held = |from: u64| crate::log::ensure_local(log, from).is_ok();
    let engine = engine_from(snapshots, |listing| listing.seq < seq && listing.ts < since && held(listing.seq + 1));
    if engine.last_seq().is_some() || held(0) {
        return engine;
    }
    let oldest = snapshots.and_then(|dir| oldest(dir, |listing| listing.seq < seq && held(listing.seq + 1)));
    engine_from(snapshots, |listing| oldest.as_ref().is_some_and(|oldest| listing.seq <= oldest.seq))
}

/// Returns the oldest snapshot listed in `dir` that `fits` and whose file the host holds. Returns none when there is
/// none, or when the listing cannot be read.
fn oldest(dir: &Path, fits: impl Fn(&Listed) -> bool) -> Option<Listed> {
    let listed = daily_snapshots::read_manifest(dir).ok()?;
    listed
        .into_iter()
        .find(|listing| fits(listing) && daily_snapshots::canonical(listing) && dir.join(&listing.file).exists())
}

/// Returns up to `ATTEMPTS` of the newest snapshots listed in `dir`, newest first. `fits` is the caller's test of a
/// listing, and each snapshot returned passes it. Each snapshot returned is also listed under its canonical name, and
/// its file is on the host. Returns an empty list, and raises a warning, when the listing cannot be read.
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

/// Applies `logged`, a command that the log holds, to `engine`, and returns the events that the engine gives. When
/// the log entry holds events, they must match the engine's. An entry that holds no events applies with no
/// comparison.
/// Error cases:
/// - the command does not apply
/// - the entry's logged events differ from the engine's
pub(crate) fn apply_logged(engine: &mut Engine, logged: &CommandEntry) -> anyhow::Result<Vec<Event>> {
    let at = logged.sequenced.seq;
    let events = engine.apply(&logged.sequenced).with_context(|| format!("re-deriving at seq {at}"))?;
    // This replay computes no state root, and it passes its changed keys to no state tree held apart from the engine.
    // The engine's record of changed keys is therefore dropped here, or it would grow with every order the log ever
    // held.
    engine.discard_changed_keys();
    ensure!(
        logged.events.as_ref().is_none_or(|logged| *logged == events),
        "events logged at seq {at} differ from the events replay gives"
    );
    Ok(events)
}
