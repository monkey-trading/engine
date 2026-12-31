//! This module signs the watcher's status (`engine_wire::watcher`) with the watcher's status key (`key`). The watcher's
//! loop puts its state in a snapshot after each of its stages (`Snapshot`). A task of its own signs the snapshot every
//! `STATUS_INTERVAL_MS` (`sign_from`), so a stage that waits for a transaction does not delay the status. The task puts
//! each signed status on the board that `GET /v1/status` serves (`watch::submit`). The watcher signs a status whether
//! or not it serves one, and it serves one only with `[listen]`. The snapshot and the board are each a `watch` channel
//! with one writer. The loop writes the snapshot, and the signing task writes the board.
//!
//! The loop waits `poll_interval` between polls, so on a watcher that works, its snapshot is at most that interval and
//! one poll's stages old. A snapshot that the loop has not updated for `LOOP_GRACE` past the interval is signed with a
//! failing `loop` check, so a reader finds the watcher behind while one of its stages runs long. A snapshot that the
//! loop has not updated for `SIGN_GRACE` past the interval is not signed at all. A watcher whose loop has stopped
//! therefore signs no new status, and a reader finds it silent once its newest status is two intervals old.
//!
//! The watcher starts signing before its start is over, since a start can take hours. Until the start is over, the
//! watcher signs a starting status (`Snapshot::put_starting`), which no age limit applies to. Its `follow` check fails
//! and says what the start waits for, so a reader finds the watcher behind rather than silent.

pub(in crate::watch) mod key;
mod report;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use engine_wire::watcher::{
    CheckStatus, Providers, STATUS_INTERVAL_MS, STATUS_VERSION, StatusSigner, WatcherStatus, status_digest,
};
use tokio::sync::watch;
use tracing::{info, warn};

pub(in crate::watch) use key::StatusKey;
pub(in crate::watch) use report::note_judged;

/// How long past the poll interval the watcher's loop may leave its snapshot without an update before the signing task
/// reports a failing `loop` check. It is 60 seconds, the age at which a reader counts a status as old.
const LOOP_GRACE: Duration = Duration::from_millis(engine_wire::watcher::FRESH_WITHIN_MS);

/// How long past the poll interval the watcher's loop may leave its snapshot without an update before the signing task
/// stops signing it. It is 10 minutes, since a replay dispute's stage may wait for a move in each of its slots, and so
/// for several transactions.
const SIGN_GRACE: Duration = Duration::from_secs(600);

/// The ages at which the signing task treats a snapshot as late and as too old to sign, for a watcher that polls every
/// `poll_interval`.
#[derive(Clone, Copy, Debug)]
pub(in crate::watch) struct Limits {
    late: Duration,
    unsigned: Duration,
}

impl Limits {
    /// Returns the limits for a watcher that polls every `poll_interval`.
    pub(in crate::watch) fn for_poll(poll_interval: Duration) -> Self {
        Self { late: poll_interval + LOOP_GRACE, unsigned: poll_interval + SIGN_GRACE }
    }
}

/// A status as the route serves it, which holds the body's exact bytes and its two signatures.
#[derive(Clone, Debug)]
pub(in crate::watch) struct Published {
    pub body: Arc<[u8]>,
    pub ecdsa: String,
    pub pq: String,
}

/// The newest status that the watcher has signed, which the route reads. Each connection reads it from its own
/// receiver of the signing task's channel.
#[derive(Clone)]
pub(in crate::watch) struct Board(watch::Receiver<Option<Published>>);

impl Board {
    /// Returns the newest status, if the watcher has signed one.
    pub(in crate::watch) fn latest(&self) -> Option<Published> {
        self.0.borrow().clone()
    }
}

#[cfg(test)]
impl Default for Board {
    /// A board on which no status will be signed.
    fn default() -> Self {
        Self(watch::channel(None).1)
    }
}

/// A status in the snapshot, with when the watcher put it. A starting status, which the watcher puts before its loop
/// has run, has no age limit.
struct Held {
    status: WatcherStatus,
    at: Instant,
    starting: bool,
}

/// The watcher's loop's end of the snapshot's channel. The loop puts its newest state there, with when it put it.
pub(in crate::watch) struct Snapshot(watch::Sender<Option<Held>>);

/// The signing task's end of the snapshot's channel.
pub(in crate::watch) struct Snapshots(watch::Receiver<Option<Held>>);

/// Returns the two ends of an empty snapshot's channel.
pub(in crate::watch) fn snapshot() -> (Snapshot, Snapshots) {
    let (sender, receiver) = watch::channel(None);
    (Snapshot(sender), Snapshots(receiver))
}

impl Snapshot {
    /// Puts `status` in the snapshot, as of now.
    pub(in crate::watch) fn put(&self, status: WatcherStatus) {
        self.put_at(status, Instant::now());
    }

    /// Puts `status` in the snapshot, as of `at`. It replaces the status before it whether or not the signing task
    /// still reads the channel.
    fn put_at(&self, status: WatcherStatus, at: Instant) {
        self.0.send_replace(Some(Held { status, at, starting: false }));
    }

    /// Puts a starting status in the snapshot, which the watcher signs while it starts. The status is `frame` with a
    /// failing `follow` check. The check's reason says that the watcher is starting, and `waiting` gives what the start
    /// waits for. `providers` is what the start knows of the chain providers.
    pub(in crate::watch) fn put_starting(&self, frame: &WatcherStatus, providers: Providers, waiting: &str) {
        let mut status = frame.clone();
        status.checks = vec![CheckStatus {
            name: "follow".to_owned(),
            working: false,
            detail: Some(format!("the watcher is starting, and {waiting}")),
        }];
        status.providers = providers;
        self.0.send_replace(Some(Held { status, at: Instant::now(), starting: true }));
    }
}

#[cfg(test)]
impl Snapshot {
    /// Returns whether the snapshot holds a starting status.
    pub(in crate::watch) fn is_starting(&self) -> bool {
        self.0.borrow().as_ref().is_some_and(|held| held.starting)
    }
}

impl Snapshots {
    /// Returns the status in the snapshot, its age at `now` and whether it is a starting status, if the watcher has put
    /// one.
    fn latest(&self, now: Instant) -> Option<(WatcherStatus, Duration, bool)> {
        let held = self.0.borrow();
        let held = held.as_ref()?;
        Some((held.status.clone(), now.saturating_duration_since(held.at), held.starting))
    }
}

/// Signs the snapshot with `signer` whenever a status is due, for as long as the watcher runs, within `limits`. It
/// checks every second, so a status is signed within a second of being due.
pub(in crate::watch) async fn sign_from(mut signer: Signer, snapshots: Snapshots, limits: Limits) {
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    loop {
        ticks.tick().await;
        signer.sign_due(&snapshots, limits, (SystemTime::now(), Instant::now()));
    }
}

/// What signs the watcher's statuses and when.
pub(in crate::watch) struct Signer {
    key: StatusKey,
    /// The board's channel, which only the signer writes.
    board: watch::Sender<Option<Published>>,
    /// When the last status was signed, none before the first.
    signed: Option<Instant>,
    /// Whether the last signing failed, so that a failure is logged once until one succeeds.
    failing: bool,
    /// Whether the signer has stopped signing a snapshot that is too old, so that the stop is logged once until a
    /// status is signed again.
    stale: bool,
}

impl Signer {
    /// Loads or makes the status key in `dir`, and logs the pair that a deployment lists the watcher under.
    /// Error cases:
    /// - as `StatusKey::load_or_create`
    pub(in crate::watch) fn open(dir: &std::path::Path) -> anyhow::Result<Self> {
        let key = StatusKey::load_or_create(dir)?;
        info!(
            address = %format!("0x{}", hex::encode(key.address())),
            pq_key_id = %format!("0x{}", hex::encode(key.pq_public_key().key_id())),
            "the watcher signs its status with this pair, which a deployment lists it under"
        );
        Ok(Self { key, board: watch::channel(None).0, signed: None, failing: false, stale: false })
    }

    /// Returns a board that shows each status this signer signs.
    pub(in crate::watch) fn board(&self) -> Board {
        Board(self.board.subscribe())
    }

    /// Returns the signer of each status, as the status names it.
    pub(in crate::watch) fn signer(&self) -> StatusSigner {
        StatusSigner {
            address: format!("0x{}", hex::encode(self.key.address())),
            pq_public_key: self.key.pq_public_key().to_base64(),
        }
    }

    /// Returns whether a status is due at `now`. One is due before the first, and `STATUS_INTERVAL_MS` after the last.
    fn due(&self, now: Instant) -> bool {
        let interval = Duration::from_millis(STATUS_INTERVAL_MS);
        self.signed.is_none_or(|signed| now.saturating_duration_since(signed) >= interval)
    }

    /// Signs the snapshot's status when a status is due at `now`, which is a wall-clock time and a monotonic one. A
    /// snapshot older than `limits.late` gets a failing `loop` check, and one older than `limits.unsigned` is not
    /// signed. A starting status is signed whatever its age. Returns whether it signed.
    fn sign_due(&mut self, snapshots: &Snapshots, limits: Limits, (wall, now): (SystemTime, Instant)) -> bool {
        if !self.due(now) {
            return false;
        }
        let Some((mut status, age, starting)) = snapshots.latest(now) else { return false };
        let age = if starting { Duration::ZERO } else { age };
        if age > limits.unsigned {
            if !std::mem::replace(&mut self.stale, true) {
                warn!(
                    "the watcher stopped signing its status, as its loop has not finished a stage for {} s",
                    age.as_secs()
                );
            }
            return false;
        }
        if std::mem::take(&mut self.stale) {
            info!("the watcher signs its status again, as its loop has finished a stage");
        }
        if age > limits.late {
            status.checks.push(CheckStatus {
                name: "loop".to_owned(),
                working: false,
                detail: Some(format!("the watcher has not finished a stage for {} s", age.as_secs())),
            });
        }
        status.signed_at_ms = unix_ms(wall);
        self.publish(&status, now);
        true
    }

    /// Signs `status` at `now` and puts it on the board. A failure to sign is logged once until a status is signed
    /// again.
    pub(in crate::watch) fn publish(&mut self, status: &WatcherStatus, now: Instant) {
        let body: Arc<[u8]> = serde_json::to_vec(status).expect("a status's JSON").into();
        match self.key.sign(status_digest(&body)) {
            Ok((ecdsa, pq)) => {
                self.board.send_replace(Some(Published { body, ecdsa, pq }));
                self.signed = Some(now);
                self.failing = false;
            }
            Err(e) if !self.failing => {
                warn!("the watcher's status could not be signed: {e:#}");
                self.failing = true;
            }
            Err(_) => {}
        }
    }
}

/// Returns the milliseconds since the Unix epoch at `now`, or zero before the epoch.
pub(in crate::watch) fn unix_ms(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// Returns the parts of a status that do not change while the watcher runs.
pub(in crate::watch) fn status_frame(signer: StatusSigner, chain_id: u64, vault: &str) -> WatcherStatus {
    WatcherStatus {
        version: STATUS_VERSION,
        signer,
        release: env!("CARGO_PKG_VERSION").to_owned(),
        chain_id,
        vault: vault.to_ascii_lowercase(),
        signed_at_ms: 0,
        copy: None,
        operator_head_seq: None,
        checkpoint: None,
        checks: Vec::new(),
        providers: Providers { total: 0, majority: false },
        proving: None,
    }
}
