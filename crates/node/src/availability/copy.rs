//! Answers from a copy of the log. A challenge's range can be published by anyone who holds it, since the contract
//! checks every entry against the checkpoint's points. So every node that follows a copy of the log answers too: a
//! rotation-set member between its turns, a standby, and `engine watch` with `[availability.responder]`.
//!
//! A copy leaves the first third of a challenge's deadline to the node in office, so in the usual case only that node
//! pays for the range. After that, a copy publishes the range from its own relayer, on its own track. Before each call
//! it reads the challenge again, so it stops once another publisher's range stands. The contract pays only the
//! publication that stands, so a copy that publishes part of a range pays for that part's gas itself.
//!
//! The poster answers at once. A node that serves and then follows answers as the poster while it serves and as a copy
//! while it follows, through one responder, so its relayer never sends for both at once.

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

/// Where each log writer the node runs hands the responder its log: the serving sequencer's as the poster, and a
/// following member's or a standby's copy as a copy. It holds none while no writer runs, as while a member opens its
/// copy.
pub(crate) type Feed = watch::Sender<Option<LogSource>>;

/// The time from which a copy answers a challenge due at `due`: a third of `deadline` after the challenge opened.
pub(crate) fn answers_from(due: u64, deadline: u64) -> u64 {
    due.saturating_sub(deadline).saturating_add(deadline / 3)
}

impl<C: Pin, S: Sending> Responder<C, S> {
    /// Takes the log the feed holds for this poll, and returns its role, or none while no writer runs. What the
    /// responder read from an earlier log is dropped once the feed changes, since another log may hold other entries.
    pub(super) fn refresh_log(&mut self) -> Option<Role> {
        if self.feed.has_changed().unwrap_or(false) {
            self.owned.clear();
            self.ranges.clear();
        }
        self.log = self.feed.borrow_and_update().clone();
        self.log.as_ref().map(|log| log.role)
    }

    /// The log this poll answers from.
    /// Error cases:
    /// - no writer has handed the responder a log
    pub(super) fn in_use(&self) -> anyhow::Result<LogSource> {
        self.log.clone().ok_or_else(|| anyhow::anyhow!("no log to answer from"))
    }

    /// Whether the responder may send its next call for challenge `id`. The poster always may. A copy may only while
    /// the challenge is still open at the latest agreed block, so it stops once another publisher's range stands. Its
    /// first call raises Warning `availability_published_from_copy`, which ends with the challenge.
    /// Error cases:
    /// - the chain cannot be read
    pub(super) async fn copy_may_send(&mut self, id: u64, challenge: &Challenge) -> anyhow::Result<bool> {
        if self.log.as_ref().is_none_or(|log| log.role == Role::Poster) {
            return Ok(true);
        }
        let status = self.chain.latest().await?.challenge(self.contract, id).await?.status;
        if status != OPEN {
            info!(challenge = id, seq = challenge.seq, status, "another publication answered the challenge");
            return Ok(false);
        }
        if self.copied.insert(id) {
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
                "the challenge ended, status {}",
                challenge.status
            );
        }
    }
}
