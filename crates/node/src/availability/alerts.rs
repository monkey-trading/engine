//! This module raises and resolves the responder's alerts.
//!
//! - `availability_challenged` fires once a challenge opens.
//! - `availability_unanswered` fires once a challenge that the log can answer passes half its deadline unpublished.
//! - `availability_published_from_copy` fires once a copy starts to publish (`copy`).
//!
//! The first two name the role the responder answers in. Each alert ends when the challenge is no longer open, under
//! the fields it was raised with.

use std::collections::btree_map::Entry;

use tracing::{error, info, warn};

use super::{Pin, Responder, Role, Sending};
use crate::availability::chain::Challenge;

impl<C: Pin, S: Sending> Responder<C, S> {
    /// Raises `availability_challenged` for challenge `id` once, and, when the log can answer it or cannot be read,
    /// `availability_unanswered` once past half the deadline. Each names the role the node answers in.
    pub(super) fn alert(
        &mut self,
        id: u64,
        challenge: &Challenge,
        (time, deadline): (u64, u64),
        (answerable, role): (bool, Role),
    ) {
        let (seq, index, due, answers_as) = (challenge.seq, challenge.index, challenge.dueAt, role.name());
        if let Entry::Vacant(raised) = self.challenged.entry(id) {
            raised.insert(role);
            let command = challenge.firstSeq;
            if challenge.command {
                warn!(
                    alert = "availability_challenged",
                    challenge = id,
                    seq,
                    answers_as,
                    "a replay dispute game asks for the command at seq {command} to be published, due by {due}"
                );
            } else {
                warn!(
                    alert = "availability_challenged",
                    challenge = id,
                    seq,
                    answers_as,
                    "a challenge holds the checkpoint at seq {seq} and every later one until range {index} is \
                     published, due by {due}"
                );
            }
        }
        let unanswered = self.unanswered.entry(id);
        if answerable
            && time >= due.saturating_sub(deadline / 2)
            && let Entry::Vacant(raised) = unanswered
        {
            raised.insert(role);
            if challenge.command {
                let command = challenge.firstSeq;
                error!(
                    alert = "availability_unanswered",
                    challenge = id,
                    seq,
                    answers_as,
                    "the command at seq {command} that a replay dispute game asks for is still unpublished past half \
                     its deadline: the defence that opened with it loses its game at {due} unless it is published by \
                     then; nothing is struck"
                );
            } else {
                error!(
                    alert = "availability_unanswered",
                    challenge = id,
                    seq,
                    answers_as,
                    "range {index} of the checkpoint at seq {seq} is still unpublished past half its deadline: it is \
                     struck at {due} unless it is published by then"
                );
            }
        }
    }

    /// Ends the alerts of challenge `id`, which is no longer open, under the fields they were raised with.
    pub(super) fn closed(&mut self, id: u64, challenge: &Challenge) {
        let (seq, status) = (challenge.seq, challenge.status);
        self.copy_closed(id, challenge);
        self.ranges.remove(&id);
        self.foreign.remove(&id);
        self.unjoined.remove(&id);
        if let Some(role) = self.challenged.remove(&id) {
            info!(
                alert_resolved = "availability_challenged",
                challenge = id,
                seq,
                answers_as = role.name(),
                "the challenge ended, status {status}"
            );
        }
        if let Some(role) = self.unanswered.remove(&id) {
            info!(
                alert_resolved = "availability_unanswered",
                challenge = id,
                seq,
                answers_as = role.name(),
                "the challenge ended, status {status}"
            );
        }
    }
}
