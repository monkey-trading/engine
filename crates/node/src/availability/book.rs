//! This module keeps what the responder has read of the contract's challenges, poll by poll.

use std::collections::BTreeMap;

use alloy::primitives::Address;

use crate::availability::chain::{Challenge, OPEN, Reads};

/// The most challenges one poll reads back from the newest at a start, until one past its deadline.
pub(super) const START_SCAN: u64 = 256;
/// The most new challenges one poll reads.
const NEW_PER_POLL: u64 = 64;

/// What the responder has read of the contract: the next challenge id not yet read, `None` before the start's read,
/// the next older id the start's read goes on back from, `None` once it reached one past its deadline, the deadline,
/// and, by id, the challenges open at the last read and those not yet past their deadline, read again at each poll.
#[derive(Default)]
pub(super) struct Book {
    next: Option<u64>,
    back: Option<u64>,
    pub(super) deadline: Option<u64>,
    pub(super) open: BTreeMap<u64, Challenge>,
}

impl Book {
    /// Reads the new challenges, a page of the start's read back and the held ones at `block`, returning those no longer
    /// open. Nothing it read counts until every read has succeeded, so a failed read is made again at the next poll.
    /// Error cases:
    /// - a read fails
    pub(super) async fn read(
        &mut self,
        block: &impl Reads,
        contract: Address,
    ) -> anyhow::Result<Vec<(u64, Challenge)>> {
        if self.deadline.is_none() {
            self.deadline = Some(block.deadline(contract).await?);
        }
        let count = block.count(contract).await?;
        let time = block.time();
        let mut seen = Vec::new();
        let (next, mut back) = match self.next {
            Some(next) => {
                // A reorganisation that undid challenges may open others at the same ids: read them again.
                let next = next.min(count + 1);
                let last = count.min(next.saturating_add(NEW_PER_POLL - 1));
                for id in next..=last {
                    seen.push((id, block.challenge(contract, id).await?));
                }
                (last.max(next - 1) + 1, self.back)
            }
            None => (count + 1, (count > 0).then_some(count)),
        };
        if let Some(from) = back {
            // Challenges open in id order with one deadline each, so the first one past its deadline ends the read.
            let low = from.saturating_sub(START_SCAN - 1).max(1);
            back = (low > 1).then(|| low - 1);
            for id in (low..=from).rev() {
                let challenge = block.challenge(contract, id).await?;
                if challenge.dueAt <= time {
                    back = None;
                    break;
                }
                seen.push((id, challenge));
            }
        }
        for id in self.open.keys().copied().collect::<Vec<_>>() {
            if seen.iter().all(|(seen, _)| *seen != id) {
                seen.push((id, block.challenge(contract, id).await?));
            }
        }
        (self.next, self.back) = (Some(next), back);
        let mut closed = Vec::new();
        for (id, challenge) in seen {
            let held = self.open.get(&id).filter(|held| held.status == OPEN).cloned();
            if held.is_none() && challenge.status != OPEN && challenge.dueAt <= time {
                self.open.remove(&id);
                continue;
            }
            if let Some(held) = held {
                // Resolved under the fields it was raised with, though a reorganisation emptied its record or put
                // another challenge at its id.
                if !same_challenge(&held, &challenge) {
                    closed.push((id, Challenge { status: 0, ..held }));
                } else if challenge.status != OPEN {
                    closed.push((id, Challenge { status: challenge.status, ..held }));
                }
            }
            // Held until its deadline passes, so a reorganisation that opens it again is seen.
            if challenge.status == OPEN || challenge.dueAt > time {
                self.open.insert(id, challenge);
            } else {
                self.open.remove(&id);
            }
        }
        Ok(closed)
    }
}

/// Whether `a` and `b`, read at one id, are the same challenge: a reorganisation can put another there. A bound moves
/// only the range, and an outcome only the status.
pub(super) fn same_challenge(a: &Challenge, b: &Challenge) -> bool {
    (a.challenger, a.seq, a.points, a.postedAt, a.epoch, a.dueAt)
        == (b.challenger, b.seq, b.points, b.postedAt, b.epoch, b.dueAt)
}
