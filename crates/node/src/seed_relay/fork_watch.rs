//! The fork watch: it warns ahead of an Ethereum fork the relay does not accept. The relay reads a state only of the
//! fork versions it was deployed with, and a fork that changed the `BeaconState`'s layout needs a relay that proves
//! along the new one (`contracts/src/SeedRelay.sol`), which takes the timelock's delay to repoint the receiver at.
//!
//! Each poll reads the beacon node's fork schedule and the relay the receiver names. The forks watched are the
//! current one and every scheduled fork within `fork_warn_lead` of the receiver's time. The earliest of them whose
//! version that relay does not accept raises `seed_relay_fork_unsupported`, a Warning, or a Critical inside
//! `fork_critical_lead` of it, up to and past its activation. The alert resolves once none is left.

use std::time::Duration;

use alloy::primitives::{Address, Bytes};
use tracing::{error, info, warn};

use super::schedule::{SECONDS_PER_SLOT, SLOTS_PER_EPOCH};
use super::{ReceiverView, SeedChains, SeedRelayer};

/// A fork the beacon node schedules: its `current_version` and the epoch it activates at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledFork {
    pub version: [u8; 4],
    pub epoch: u64,
}

/// The fork the alert is open for, with the time it activates at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unsupported {
    fork: ScheduledFork,
    time: u64,
    relay: Address,
}

impl<C: SeedChains> SeedRelayer<C> {
    /// Raises `seed_relay_fork_unsupported` for the earliest watched fork whose version the receiver's relay does not
    /// accept, and resolves it once there is none. A read that fails leaves the alert as it was, and warns.
    pub(super) async fn watch_forks(&mut self, view: &ReceiverView) {
        let schedule = match self.chains.fork_schedule().await {
            Ok(schedule) => schedule,
            Err(error) => return warn!("reading the beacon node's fork schedule failed: {error:#}"),
        };
        let mut unsupported = None;
        for (time, fork) in watched(&schedule, view, self.fork_warn_lead) {
            match self.chains.relay_accepts(view.relay, fork.version).await {
                Ok(true) => {}
                Ok(false) => {
                    unsupported = Some(Unsupported { fork, time, relay: view.relay });
                    break;
                }
                Err(error) => {
                    return warn!(
                        "reading whether relay {} accepts fork {} failed: {error:#}",
                        view.relay,
                        Bytes::from(fork.version)
                    );
                }
            }
        }
        match unsupported {
            Some(open) => {
                self.raise_fork(open, open.time.saturating_sub(view.time) <= self.fork_critical_lead.as_secs());
                self.fork_unsupported = Some(open);
            }
            None => {
                if let Some(Unsupported { fork, time, relay }) = self.fork_unsupported.take() {
                    info!(
                        alert_resolved = "seed_relay_fork_unsupported",
                        fork_version = %Bytes::from(fork.version),
                        fork_epoch = fork.epoch,
                        fork_time = time,
                        relay = %relay,
                        "no fork within the lead is one the relay refuses"
                    );
                }
            }
        }
    }

    /// Logs the alert for `open`, Critical when `critical`.
    fn raise_fork(&self, Unsupported { fork, time, relay }: Unsupported, critical: bool) {
        let (version, epoch) = (Bytes::from(fork.version), fork.epoch);
        macro_rules! alert {
            ($log:ident) => {
                $log!(
                    alert = "seed_relay_fork_unsupported",
                    fork_version = %version,
                    fork_epoch = epoch,
                    fork_time = time,
                    relay = %relay,
                    "Ethereum fork {version} activates at epoch {epoch}, unix time {time}, and the seed relay {relay} \
                     does not accept its version: ship a relay and a node release for it, and repoint the receiver \
                     through the timelock before then, or the turns' seeds fall back to the backup seed"
                )
            };
        }
        if critical { alert!(error) } else { alert!(warn) }
    }
}

/// The scheduled forks to check against the relay, with their activation times, earliest first: the current one,
/// the latest at or before the receiver's time, and every one activating within `lead` of it after. A fork whose
/// epoch the clock cannot hold, as a far-future placeholder's, is never watched.
fn watched(schedule: &[ScheduledFork], view: &ReceiverView, lead: Duration) -> Vec<(u64, ScheduledFork)> {
    let epoch_secs = SLOTS_PER_EPOCH * SECONDS_PER_SLOT;
    let mut forks: Vec<(u64, ScheduledFork)> = schedule
        .iter()
        .filter_map(|fork| Some((fork.epoch.checked_mul(epoch_secs)?.checked_add(view.genesis)?, *fork)))
        .collect();
    forks.sort_by_key(|(time, _)| *time);
    let current = forks.iter().rposition(|(time, _)| *time <= view.time);
    forks
        .into_iter()
        .enumerate()
        .filter(|&(at, (time, _))| Some(at) == current || (time > view.time && time - view.time <= lead.as_secs()))
        .map(|(_, fork)| fork)
        .collect()
}
