//! How the voter ends a challenge, whether or not it voted in it: it closes a challenge whose checkpoint the vault no
//! longer holds as it was challenged, at any time, and resolves one still open once its reveal window has ended, so no
//! hold on the vault's withdrawals waits for another caller. Anyone may send either, so a call that reverts because
//! another caller's landed first is done once a fresh voted read shows the challenge no longer open, and a refusal, or a
//! revert with the challenge still open, warns `vote_failed` only once it has lasted `REFUSALS` polls. Once a challenge
//! it committed to
//! has resolved or closed, it settles its own commitment, whatever the outcome, which releases the stake the commitment
//! reserved. Once a challenge that pays the voter has resolved, it settles every other commitment whose slash pays into
//! the pool it shares, a losing or an unrevealed one, found from the challenge's `Committed` events and each checked by
//! a voted read, before it claims, so its claim takes the whole pool. A settlement the chain refuses, or that reverts
//! as when another caller's landed first, is done only once a fresh voted read shows the commitment settled, or no
//! longer due (`refusals`); otherwise it warns and is tried again.
//! A checkpoint stands only as it was challenged: posted again at its seq, at another time, over other points or under
//! another signer epoch, it is another. Each poll sends at most `SENDS_PER_POLL` of these
//! and reads at most `READS_PER_POLL` commitments a challenge.

use alloy::primitives::{Address, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::{Context, anyhow};
use tracing::{debug, info};

use crate::checkpoints::store::checkpointAtCall;
use crate::custody::BlockRef;
use crate::vote::chain::{Challenge, VoteChain, read, settleCall, slashes_into_pool, voteOfCall};
use crate::vote::voter::episodes::Step;
use crate::vote::voter::{Poll, READS_PER_POLL, Voter};

/// The polls in a row the chain may refuse a resolution or close before the refusal warns.
pub(super) const REFUSALS: u32 = 3;

/// A resolved challenge's committed voters other than this one, from a complete scan or not, how many of them have been
/// looked at for settlement, and how many of those the final block shows settled or not due (`retire`).
pub(super) struct Settling {
    pub(super) voters: Vec<Address>,
    pub(super) complete: bool,
    pub(super) next: usize,
    pub(super) verified: usize,
}

impl<C: VoteChain> Voter<C> {
    /// Whether the vault still holds the checkpoint `challenge` holds as it was challenged, as `PriceVote._standing`
    /// reads it: one posted again at its seq, even in the same second over the same points under the next signer epoch,
    /// is another.
    /// Error cases:
    /// - the checkpoint store does not read
    pub(super) async fn standing(&self, at: BlockRef, challenge: &Challenge) -> anyhow::Result<bool> {
        let store = self.checkpoints.context("the vote's checkpoint store is read before any challenge")?;
        let seq = challenge.opening.checkpointSeq;
        let record = read(&self.chain, at, store, checkpointAtCall { seq }).await?;
        let opening = &challenge.opening;
        Ok(!record.signer.is_zero()
            && record.postedAt == opening.postedAt
            && record.points == opening.points
            && record.epoch == opening.epoch)
    }

    /// Resolves or closes challenge `id`, as `step` says, by `input`, within the poll's budget.
    pub(super) async fn end(&mut self, poll: &mut Poll, id: u64, step: Step, input: Bytes) {
        if !self.may_send(poll) {
            return;
        }
        let us = self.sender.account.address;
        let refusal = match self.chain.estimate(us, self.contract, input.clone()).await {
            Ok(Some(_)) => {
                poll.budget -= 1;
                let reverted = self.send(poll, input).await.err();
                // A call that reverts, as when another caller's landed first, is done once the challenge is not open.
                let open = match &reverted {
                    None => false,
                    Some(_) => match self.still_open(id).await {
                        Ok(open) => open,
                        Err(e) => return self.failed(Some(id), step, &e),
                    },
                };
                match reverted {
                    Some(e) if open => e,
                    reverted => {
                        self.refusals.remove(&id);
                        self.succeeded(Some(id), step);
                        match reverted {
                            None => info!(challenge = id, "the voter sent the challenge's {}", step.name()),
                            Some(_) => debug!(challenge = id, "another caller's {} landed first", step.name()),
                        }
                        return;
                    }
                }
            }
            Ok(None) => anyhow!("the chain refuses it"),
            Err(e) => return self.failed(Some(id), step, &e),
        };
        let refused = self.refusals.entry(id).or_default();
        *refused += 1;
        let polls = *refused;
        if polls >= REFUSALS {
            self.failed(
                Some(id),
                step,
                &refusal.context(format!("the chain has refused it for {polls} polls in a row")),
            );
        } else {
            debug!(
                challenge = id,
                "the chain refuses the {}, as when another caller sent it first: {refusal:#}",
                step.name()
            );
        }
    }

    /// Settles the voter's own commitment in challenge `id`, resolved or closed, within the poll's budget, so the stake
    /// it reserved is released, less any slash its outcome carries; and says whether it is settled. A settlement the
    /// chain refuses or reverts is settled only once a fresh voted read shows it settled, as by another caller first.
    pub(super) async fn settle_own(&mut self, poll: &mut Poll, id: u64) -> bool {
        if !self.may_send(poll) {
            return false;
        }
        let us = self.sender.account.address;
        let input: Bytes = settleCall { id: U256::from(id), voter: us }.abi_encode().into();
        let tried = match self.chain.estimate(us, self.contract, input.clone()).await {
            Ok(Some(_)) => {
                poll.budget -= 1;
                self.send(poll, input).await
            }
            Ok(None) => Err(anyhow!("the chain refuses the voter's own settlement")),
            Err(e) => Err(e.context("the voter's own settlement")),
        };
        let settled = match tried {
            Ok(()) => Ok(()),
            Err(e) => self.settled_first(id, us, e, |vote| !vote.settled).await,
        };
        match settled {
            Ok(()) => {
                info!(challenge = id, "the voter's own commitment is settled");
                true
            }
            Err(e) => {
                self.failed(Some(id), Step::Settle, &e);
                false
            }
        }
    }

    /// Settles, within the poll's budget, each other commitment in resolved challenge `id` whose slash pays into the
    /// voter's pool, and says whether every commitment has been looked at with none sent this poll, so a claim now
    /// takes the whole pool. That holds only of a complete scan of the challenge's commitments, which a strict majority
    /// of the providers read whole: the commitments an incomplete one found are settled all the same, and the scan is
    /// read again at a later poll, warning `vote_failed` for the `settle` step until one is complete.
    pub(super) async fn settle(&mut self, poll: &mut Poll, id: u64, challenge: &Challenge) -> bool {
        let us = self.sender.account.address;
        let mut settling = match self.settling.remove(&id) {
            Some(settling) => settling,
            None => {
                let opening = &challenge.opening;
                let blocks = (opening.snapshotBlock.saturating_add(1), opening.commitEnds, poll.at.number);
                match self.chain.committers(self.contract, id, blocks).await {
                    Ok(found) => Settling {
                        voters: found.voters.into_iter().filter(|voter| *voter != us).collect(),
                        complete: found.complete,
                        next: 0,
                        verified: 0,
                    },
                    Err(e) => {
                        self.failed(Some(id), Step::Settle, &e);
                        return false;
                    }
                }
            }
        };
        let settled = self.settle_next(poll, id, challenge, &mut settling).await;
        let (done, complete) = (settling.next == settling.voters.len(), settling.complete);
        if !(done && !complete) {
            // An incomplete scan looked at in full is not kept: the next poll reads the commitments again.
            self.settling.insert(id, settling);
        }
        match settled {
            Ok(_) if done && !complete => {
                let partial = anyhow!(
                    "no strict majority of the providers read the challenge's commitments whole, so the voters \
                     another commitment's slash may pay are not all known: they are read again at the next poll"
                );
                self.failed(Some(id), Step::Settle, &partial);
                false
            }
            Ok(sent) if done => {
                self.succeeded(Some(id), Step::Settle);
                !sent
            }
            Ok(_) => false,
            Err(e) => {
                self.failed(Some(id), Step::Settle, &e);
                false
            }
        }
    }

    /// Looks at up to `READS_PER_POLL` of `settling`'s commitments from where the last poll stopped, settling each whose
    /// slash pays into the pool while the budget lasts, and says whether it sent any. A settlement the chain refuses or
    /// reverts is done once a fresh voted read shows it no longer due, as one another caller sent first.
    /// Error cases:
    /// - a commitment does not read, a settlement's estimate or send fails, or the chain refuses a settlement it shows
    ///   still due, which the next poll tries again
    async fn settle_next(
        &mut self,
        poll: &mut Poll,
        id: u64,
        challenge: &Challenge,
        settling: &mut Settling,
    ) -> anyhow::Result<bool> {
        let mut sent = false;
        for _ in 0..READS_PER_POLL {
            let Some(&voter) = settling.voters.get(settling.next) else { break };
            let vote = read(&self.chain, poll.at, self.contract, voteOfCall { id: U256::from(id), voter }).await?;
            if slashes_into_pool(challenge, &vote) {
                if !self.may_send(poll) {
                    break;
                }
                let input: Bytes = settleCall { id: U256::from(id), voter }.abi_encode().into();
                let tried = match self.chain.estimate(self.sender.account.address, self.contract, input.clone()).await?
                {
                    Some(_) => {
                        poll.budget -= 1;
                        self.send(poll, input).await
                    }
                    None => Err(anyhow!("the chain refuses to settle {voter}'s commitment")),
                };
                match tried {
                    Ok(()) => {
                        sent = true;
                        info!(challenge = id, %voter, "the voter settled a commitment whose slash pays into its pool");
                    }
                    Err(e) => self.settled_first(id, voter, e, |now| slashes_into_pool(challenge, now)).await?,
                }
            }
            settling.next += 1;
        }
        Ok(sent)
    }
}
