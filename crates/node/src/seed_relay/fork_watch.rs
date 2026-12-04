//! The fork watch: it warns ahead of an Ethereum fork the relay does not accept. The relay reads a state only of the
//! fork versions it was deployed with, and a fork that changed the `BeaconState`'s layout needs a relay that proves
//! along the new one (`contracts/src/SeedRelay.sol`), which takes the timelock's delay to repoint the receiver at.
//!
//! Each poll reads the beacon node's fork schedule and the relay the receiver names. The forks watched are the
//! current one and every scheduled fork within `fork_warn_lead` of the receiver's time. The earliest of them whose
//! version that relay does not accept raises `seed_relay_fork_unsupported`, a Warning, or a Critical inside
//! `fork_critical_lead` of it, up to and past its activation.
//!
//! The alert carries no field, so its episode has one key whichever fork, epoch or relay it names (the message
//! does): a process's first healthy poll, and the first after it raised the alert, log its resolve, which ends an
//! episode a restart with another relay left open. A schedule or relay read that fails, or a schedule that names no
//! current fork, leaves it as it was, and `seed_relay_fork_watch_unreadable` warns once that has gone on for
//! `UNREADABLE_AFTER`.
//!
//! The schedule is the beacon node's word alone, as the host reaches it: the host can hide a scheduled fork, so no
//! warning comes, or invent one, so a false one does, but it cannot change a seed, which `SeedRelay` proves on chain.

use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use tokio::time::Instant;
use tracing::{error, info, warn};

use super::schedule::{SECONDS_PER_SLOT, SLOTS_PER_EPOCH};
use super::standing::Standing;
use super::{ReceiverView, SeedChains, SeedRelayer};

/// How long the watch may stay unreadable before the relayer warns: no fork alert can fire meanwhile.
pub(super) const UNREADABLE_AFTER: Duration = Duration::from_secs(600);

/// Most distinct fork versions the watch asks the relay about in one poll: Ethereum has scheduled a handful of forks
/// ahead, so a schedule naming more is the host's, and it reads as unreadable.
const MAX_VERSIONS: usize = 8;

/// The longest the watch may take in one poll, so its reads never hold a seed's relay back for long: the relayer's
/// reads are bounded each, and this bounds them together.
const WATCH_DEADLINE: Duration = Duration::from_secs(30);

/// A fork the beacon node schedules: its `current_version` and the epoch it activates at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledFork {
    pub version: [u8; 4],
    pub epoch: u64,
}

/// Since when the watch has been unable to read, and whether each of its alerts is open.
#[derive(Default)]
pub(super) struct WatchState {
    unreadable_since: Option<Instant>,
    unreadable: Standing,
    unsupported: Standing,
}

/// A watched fork the relay refuses, with the time it activates at.
struct Unsupported {
    fork: ScheduledFork,
    time: u64,
    relay: Address,
}

impl<C: SeedChains> SeedRelayer<C> {
    /// Raises `seed_relay_fork_unsupported` for the earliest watched fork whose version the receiver's relay does not
    /// accept, and resolves it at a poll that finds none.
    pub(super) async fn watch_forks(&mut self, view: &ReceiverView) {
        match self.find_unsupported(view).await {
            Ok(Some(open)) => {
                self.recovered_fork_watch();
                self.fork_watch.unsupported.open();
                self.raise_fork(open, view.time);
            }
            Ok(None) => {
                self.recovered_fork_watch();
                if self.fork_watch.unsupported.clear() {
                    info!(
                        alert_resolved = "seed_relay_fork_unsupported",
                        "no fork within the lead is one the relay refuses"
                    );
                }
            }
            Err(error) => {
                let since = *self.fork_watch.unreadable_since.get_or_insert_with(Instant::now);
                warn!("the fork watch could not read: {error:#}");
                if since.elapsed() >= UNREADABLE_AFTER && self.fork_watch.unreadable.open() {
                    warn!(
                        alert = "seed_relay_fork_watch_unreadable",
                        "the seed relay's fork watch has been unreadable for {:?}, so seed_relay_fork_unsupported \
                         cannot fire: {error:#}",
                        since.elapsed()
                    );
                }
            }
        }
    }

    /// The earliest watched fork the relay refuses.
    /// Error cases:
    /// - the schedule or the relay cannot be read, or the reads take more than `WATCH_DEADLINE` together
    /// - the schedule names more than `MAX_VERSIONS` distinct versions within the lead
    /// - the schedule names no fork active at the receiver's time, so it cannot be told what is current
    async fn find_unsupported(&self, view: &ReceiverView) -> anyhow::Result<Option<Unsupported>> {
        tokio::time::timeout(WATCH_DEADLINE, self.read_forks(view))
            .await
            .map_err(|_| anyhow::anyhow!("the fork watch's reads took more than {WATCH_DEADLINE:?}"))?
    }

    /// `find_unsupported`'s reads: the schedule, and the relay once for each distinct version it names, the earliest
    /// fork of each version being the one that counts.
    async fn read_forks(&self, view: &ReceiverView) -> anyhow::Result<Option<Unsupported>> {
        let schedule = self.chains.fork_schedule().await?;
        let Some(mut watched) = watched(&schedule, view, self.fork_warn_lead) else {
            anyhow::bail!("the fork schedule names no fork active at the receiver's time {}", view.time);
        };
        let mut versions = std::collections::BTreeSet::new();
        watched.retain(|(_, fork)| versions.insert(fork.version));
        anyhow::ensure!(
            watched.len() <= MAX_VERSIONS,
            "the fork schedule names {} fork versions within the lead, more than {MAX_VERSIONS}",
            watched.len()
        );
        for (time, fork) in watched {
            if !self.chains.relay_accepts(view.relay, fork.version).await? {
                return Ok(Some(Unsupported { fork, time, relay: view.relay }));
            }
        }
        Ok(None)
    }

    /// Ends an episode of `seed_relay_fork_watch_unreadable`.
    fn recovered_fork_watch(&mut self) {
        self.fork_watch.unreadable_since = None;
        if self.fork_watch.unreadable.clear() {
            info!(alert_resolved = "seed_relay_fork_watch_unreadable", "the fork schedule and the relay read again");
        }
    }

    /// Logs the alert for `open`, Critical inside the critical lead of its time.
    fn raise_fork(&self, Unsupported { fork, time, relay }: Unsupported, now: u64) {
        let version = Bytes::from(fork.version);
        macro_rules! alert {
            ($log:ident) => {
                $log!(
                    alert = "seed_relay_fork_unsupported",
                    "Ethereum fork {version} activates at epoch {}, unix time {time}, and the seed relay {relay} does \
                     not accept its version: ship a relay and a node release for it, and repoint the receiver through \
                     the timelock before then, or the turns' seeds fall back to the backup seed",
                    fork.epoch
                )
            };
        }
        if time.saturating_sub(now) <= self.fork_critical_lead.as_secs() { alert!(error) } else { alert!(warn) }
    }
}

/// The scheduled forks to check against the relay, with their activation times, earliest first: the current one,
/// the latest at or before the receiver's time, and every one activating within `lead` of it after. A fork whose
/// epoch the clock cannot hold, as a far-future placeholder's, is never watched. `None` when no fork is current.
fn watched(schedule: &[ScheduledFork], view: &ReceiverView, lead: Duration) -> Option<Vec<(u64, ScheduledFork)>> {
    let epoch_secs = SLOTS_PER_EPOCH * SECONDS_PER_SLOT;
    let mut forks: Vec<(u64, ScheduledFork)> = schedule
        .iter()
        .filter_map(|fork| Some((fork.epoch.checked_mul(epoch_secs)?.checked_add(view.genesis)?, *fork)))
        .collect();
    forks.sort_by_key(|(time, _)| *time);
    let current = forks.iter().rposition(|(time, _)| *time <= view.time)?;
    Some(
        forks
            .into_iter()
            .enumerate()
            .filter(|&(at, (time, _))| at == current || (time > view.time && time - view.time <= lead.as_secs()))
            .map(|(_, fork)| fork)
            .collect(),
    )
}
