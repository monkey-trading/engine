//! This module raises Warning `watchers_below_two` while fewer than two of the listed watchers are healthy. A false
//! checkpoint may then go unchallenged, as too few watchers may see it.

use tracing::{info, warn};

use crate::watchers::{WatchersView, state};

/// Whether this process has raised `watchers_below_two`, and whether a round has run yet.
#[derive(Default)]
pub(super) struct Below {
    raised: bool,
    observed: bool,
}

impl Below {
    /// Raises the alert once when `view` has fewer than two healthy watchers, and resolves it once two are. The first
    /// round that finds two resolves it under its key whatever this process raised, since an episode an earlier process
    /// left open ends there too. The episode's key is its name alone, so the counts, which change within it, are in its
    /// message only.
    pub(super) fn observe(&mut self, view: &WatchersView) {
        let first = !std::mem::replace(&mut self.observed, true);
        if view.healthy < 2 {
            if !std::mem::replace(&mut self.raised, true) {
                let others: Vec<String> = view
                    .watchers
                    .iter()
                    .filter(|watcher| state(&watcher.health) != "healthy")
                    .map(|watcher| format!("{} is {}", watcher.url, state(&watcher.health)))
                    .collect();
                warn!(
                    alert = "watchers_below_two",
                    "{} of the {} listed watchers are healthy, fewer than two, so a false checkpoint may go \
                     unchallenged: {}; see GET /v1/watchers for each watcher's reasons",
                    view.healthy,
                    view.watchers.len(),
                    others.join("; ")
                );
            }
        } else if std::mem::replace(&mut self.raised, false) || first {
            info!(
                alert_resolved = "watchers_below_two",
                "{} of the {} listed watchers are healthy",
                view.healthy,
                view.watchers.len()
            );
        }
    }

    /// Raises the alert for a list that names no watcher, because no watcher is then known to check the trading server.
    pub(super) fn raise_empty(&mut self) {
        self.raised = true;
        warn!(
            alert = "watchers_below_two",
            "[[watchers]] lists no watcher, so no watcher is known to check this trading server's checkpoints"
        );
    }

    /// Ends the episode that this process raised, if one is open, as the node's turn ends. The member in the next turn
    /// reports the watchers and raises its own episode.
    pub(super) fn stop(&mut self) {
        if std::mem::replace(&mut self.raised, false) {
            info!(
                alert_resolved = "watchers_below_two",
                "this node's turn has ended, so it no longer reports the watchers; the node in its turn reports them"
            );
        }
    }
}
