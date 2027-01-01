//! This module answers availability challenges from a copy of the log.
//!
//! Anyone who holds a challenge's range can publish it, since the contract checks every entry against the checkpoint's
//! points. So every node that follows a copy of the log answers too. These are a rotation-set member between its
//! turns, a standby, and `engine watch` with `[availability.responder]`.
//!
//! A copy leaves the first third of a challenge's deadline to the node in office. In the usual case, only that node
//! then pays for the range. After the first third, a copy publishes the range from its own relayer, on its own track.
//! Before each call it reads the challenge again, so it stops once another publisher's range stands. The contract pays
//! only the publication that stands. A copy that publishes part of a range therefore pays for that part's gas itself.
//!
//! The poster answers at once. A node that serves and then follows runs one responder. It answers as the poster while
//! it serves, and as a copy while it follows. Its relayer therefore never sends for both roles at once.

use tokio::sync::watch;
use tracing::{info, warn};

use super::{LogSource, Pin, Responder, Sending};
use crate::availability::chain::{Challenge, OPEN, Reads};

/// Whether a responder answers from the log of the node in office or from a copy of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// The node in office, which posted the checkpoints its log holds. It answers at once.
    Poster,
    /// A node that follows a copy of the log. It answers once a third of the deadline has passed.
    Copy,
}

impl Role {
    /// The role's name, as the alerts give it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Role::Poster => "poster",
            Role::Copy => "copy",
        }
    }
}

/// The channel through which each log writer the process runs hands the responder its log. The serving sequencer hands
/// its log, which the responder answers from as the poster. A following member, a standby or `engine watch` hands its
/// copy, which the responder answers from as a copy. The channel holds no log while no writer runs, for example while a
/// member opens its copy.
pub(crate) type Feed = watch::Sender<Option<LogSource>>;

/// A log handed to the responder through a feed, for as long as its writer holds it open. The log is a serving run's
/// log or a copy. Dropping the guard takes the log back, unless the feed has been handed another log since.
pub(crate) struct HandedLog {
    feed: Feed,
    manifest: watch::Receiver<crate::log::Manifest>,
}

impl HandedLog {
    /// Hands `log` to the responder through `feed`.
    pub(crate) fn new(feed: &Feed, log: LogSource) -> Self {
        let manifest = log.manifest.clone();
        feed.send_replace(Some(log));
        Self { feed: feed.clone(), manifest }
    }
}

impl Drop for HandedLog {
    fn drop(&mut self) {
        self.feed.send_if_modified(|held| {
            let ours = held.as_ref().is_some_and(|log| log.manifest.same_channel(&self.manifest));
            if ours {
                *held = None;
            }
            ours
        });
    }
}

/// Returns the time from which a copy answers a challenge due at `due`, a third of `deadline` after it opened.
pub(crate) fn answers_from(due: u64, deadline: u64) -> u64 {
    due.saturating_sub(deadline).saturating_add(deadline / 3)
}

impl<C: Pin, S: Sending> Responder<C, S> {
    /// Takes the log that the feed holds for this poll, and returns its role, or none while no writer runs. What the
    /// responder read from an earlier log is dropped once the feed changes, since another log may hold other entries.
    pub(super) fn refresh_log(&mut self) -> Option<Role> {
        // One read of the channel both marks the log seen and says whether it changed, so no change falls between.
        let log = self.feed.borrow_and_update();
        if log.has_changed() {
            self.owned.clear();
            self.scanned.clear();
            self.ranges.clear();
        }
        self.log = log.clone();
        drop(log);
        self.log.as_ref().map(|log| log.role)
    }

    /// Returns whether the feed still holds the log this poll took. It compares the feed's value with that log. A feed
    /// still holds its last log after its sender is dropped. Only a `HandedLog`'s drop or a send of no log takes the
    /// log back.
    fn still_handed(&self) -> bool {
        match (&*self.feed.borrow(), &self.log) {
            (Some(held), Some(taken)) => held.role == taken.role && held.manifest.same_channel(&taken.manifest),
            (None, None) => true,
            _ => false,
        }
    }

    /// Returns the log this poll answers from.
    /// Error cases:
    /// - no writer has handed the responder a log
    pub(super) fn in_use(&self) -> anyhow::Result<LogSource> {
        self.log.clone().ok_or_else(|| anyhow::anyhow!("no log to answer from"))
    }

    /// Returns whether the responder may send its next call for challenge `id`, which the poll read as `challenge`.
    ///
    /// The poster may send while the feed still holds the log this poll took. A copy reads the challenge again first,
    /// and sends only when all of these hold:
    ///
    /// - The challenge it reads is still `challenge`. A reorganisation can put another challenge at `id`.
    /// - The challenge is still open, so a copy stops once another publisher's range stands.
    /// - A third of the deadline has passed.
    ///
    /// The feed is checked last, after those reads. A copy's first call raises Warning
    /// `availability_published_from_copy`, which ends with the challenge.
    /// Error cases:
    /// - the chain cannot be read
    pub(super) async fn may_send(&mut self, id: u64, challenge: &Challenge) -> anyhow::Result<bool> {
        if self.log.as_ref().is_some_and(|log| log.role == Role::Copy) {
            let deadline = self.book.deadline.unwrap_or_default();
            let block = self.chain.latest().await?;
            let now = block.challenge(self.contract, id).await?;
            let due = now.status == OPEN && super::book::same_challenge(&now, challenge);
            if !due || block.time() < answers_from(now.dueAt, deadline) {
                info!(
                    challenge = id,
                    seq = challenge.seq,
                    status = now.status,
                    "the challenge no longer waits on a copy"
                );
                return Ok(false);
            }
        }
        if !self.still_handed() {
            info!(challenge = id, seq = challenge.seq, "the log changed: the next poll answers from the new one");
            return Ok(false);
        }
        if self.log.as_ref().is_some_and(|log| log.role == Role::Copy) && self.copied.insert(id) {
            warn!(
                alert = "availability_published_from_copy",
                challenge = id,
                seq = challenge.seq,
                relayer = %self.relayer,
                "challenge {id} of the checkpoint at seq {} is still unpublished a third of the way to its deadline: \
                 this node publishes it from its copy of the log, at its relayer's cost, since the node in office \
                 has not",
                challenge.seq
            );
        }
        Ok(true)
    }

    /// Ends `availability_published_from_copy` for challenge `id`, which is no longer open.
    pub(super) fn copy_closed(&mut self, id: u64, challenge: &Challenge) {
        if self.copied.remove(&id) {
            info!(
                alert_resolved = "availability_published_from_copy",
                challenge = id,
                seq = challenge.seq,
                relayer = %self.relayer,
                "the challenge ended, status {}",
                challenge.status
            );
        }
    }
}
