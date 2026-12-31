//! Where a replay that derives a command's rows again starts: from the newest daily snapshot the node holds that
//! is early enough, its engine at the snapshot's checkpoint, or from genesis, with an empty engine, when none is.
//! The replay reads only the log after where it starts, so the segments before that need not be on this host. Only
//! a snapshot listed under its canonical name whose file the host holds is taken: one the archive's bucket keeps in
//! its place is older than the host's window, which keeps a snapshot before each of its commands
//! (`daily_snapshots::upload`). A snapshot's file is the host's, of any format: each command's logged events must be
//! the ones it gives, among them each rollover's `financing_applied` and its root over the rows, against which a read
//! checks the rows.

use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::Engine;
use engine_core::event::Event;
use engine_core::types::Millis;
use tracing::{info, warn};

use crate::daily_snapshots::{self, Listed};
use crate::log::CommandEntry;

/// How many of the newest snapshots that are early enough a replay tries before it starts from genesis.
const ATTEMPTS: usize = 3;

/// The engine a replay starts from: at the checkpoint of the newest snapshot listed in `snapshots` that `fits`,
/// or empty, before genesis, when there is none or none of the newest `ATTEMPTS` loads, each that does not
/// warned of.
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

/// The newest `ATTEMPTS` snapshots listed in `dir` that `fits` and whose file the host holds, newest first; none when
/// the listing cannot be read.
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

/// Whether a replay whose engine stands at `at`, none before genesis, goes on to the command at `seq`: it is
/// before it, and the newest snapshot in `snapshots` before it, if any, is not past the engine.
pub(crate) fn goes_on(at: Option<u64>, seq: u64, snapshots: Option<&Path>) -> bool {
    let newest = snapshots.and_then(|dir| newest(dir, |listing| listing.seq < seq).into_iter().next());
    at < Some(seq) && newest.is_none_or(|listing| Some(listing.seq) <= at)
}

/// Applies `logged`, a command the log holds, to `engine`, checking the events it gives against those it logs.
/// Error cases:
/// - the command does not apply, or its logged events differ from the engine's
pub(crate) fn apply_logged(engine: &mut Engine, logged: &CommandEntry) -> anyhow::Result<Vec<Event>> {
    let at = logged.sequenced.seq;
    let events = engine.apply(&logged.sequenced).with_context(|| format!("re-deriving at seq {at}"))?;
    // No root is computed, the only thing that drains the engine's record of changed keys, so it is dropped
    // here or it grows with every order the log ever held.
    engine.discard_changed_keys();
    ensure!(
        logged.events.as_ref().is_none_or(|logged| *logged == events),
        "events logged at seq {at} differ from the events replay gives"
    );
    Ok(events)
}
