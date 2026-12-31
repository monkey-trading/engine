//! When the voter stops following a challenge. Once a challenge has resolved or closed, the voter settles its own
//! commitment, and in one that pays it, every other commitment whose slash pays its pool, then claims its share, again
//! whenever the share grows (`ending`). It stops following the challenge only once nothing is left for it to do there,
//! however long that takes: its own commitment settled and, in a challenge that pays it, every committed voter looked
//! at with no settlement sent and nothing left to claim. Even then it follows the challenge until the challenge and its
//! own commitment read at the final block as at the poll's, and, in a challenge that pays it, until the final block
//! shows no committed voter's slash still due, so a reorganisation that undoes the end, a settlement or a claim finds
//! the challenge still followed; a settlement the final block does not hold sends the sweep back to the first committed
//! voter.

use alloy::primitives::U256;
use alloy::sol_types::SolCall;
use tracing::{debug, info};

use crate::vote::chain::{
    Challenge, Vote, VoteChain, challengeOfCall, claimCall, claimable, pays, read, slashes_into_pool, voteOfCall,
};
use crate::vote::voter::episodes::Step;
use crate::vote::voter::{Poll, READS_PER_POLL, Voter};

impl<C: VoteChain> Voter<C> {
    /// Acts on challenge `id`, resolved or closed as `poll` reads it with the voter's `vote` in it: settles and claims,
    /// and stops following it once it needs nothing more of the voter and that reads the same at the final block.
    /// Error cases:
    /// - the final block, or the challenge or the voter's commitment there, does not read
    pub(super) async fn wind_up(
        &mut self,
        poll: &mut Poll,
        id: u64,
        (challenge, vote): (&Challenge, &Vote),
    ) -> anyhow::Result<()> {
        let committed = !vote.counted.is_zero();
        // Settling releases what the commitment reserved, whatever the outcome.
        let mut done = !committed || vote.settled;
        if !done {
            self.settle_own(poll, id).await;
        }
        if committed && pays(challenge, vote.answer) {
            let swept = self.settle(poll, id, challenge).await;
            let owed = claimable(challenge, vote) != (U256::ZERO, U256::ZERO);
            if swept && owed {
                self.claim(poll, id, (challenge, vote)).await;
            }
            done &= swept && !owed;
        }
        if !done || !self.final_as(poll, id, (challenge, vote)).await? {
            return Ok(());
        }
        if committed && pays(challenge, vote.answer) && !self.swept_at_final(poll, id, challenge).await? {
            return Ok(());
        }
        self.finish(id);
        Ok(())
    }

    /// Whether the final block, which `final_as` read this poll, shows no committed voter's slash in resolved challenge
    /// `id` still due, looking at up to `READS_PER_POLL` voters a poll from where the last stopped. One still due, as a
    /// settlement a reorganisation dropped, sends the sweep back to the first committed voter.
    /// Error cases:
    /// - a commitment at the final block does not read
    async fn swept_at_final(&mut self, poll: &Poll, id: u64, challenge: &Challenge) -> anyhow::Result<bool> {
        let (Some(Some(at)), Some(settling)) = (poll.finalized, self.settling.get_mut(&id)) else { return Ok(false) };
        for _ in 0..READS_PER_POLL {
            let Some(&voter) = settling.voters.get(settling.verified) else { return Ok(true) };
            let held = read(&self.chain, at, self.contract, voteOfCall { id: U256::from(id), voter }).await?;
            if slashes_into_pool(challenge, &held) {
                debug!(challenge = id, %voter, "the final block shows a slash still due: the pool is swept again");
                (settling.next, settling.verified) = (0, 0);
                return Ok(false);
            }
            settling.verified += 1;
        }
        Ok(settling.verified == settling.voters.len())
    }

    /// Claims the voter's share of resolved challenge `id`, which has grown.
    async fn claim(&mut self, poll: &mut Poll, id: u64, (challenge, vote): (&Challenge, &Vote)) {
        let (monkey, usdc) = claimable(challenge, vote);
        let input = claimCall { id: U256::from(id) }.abi_encode().into();
        match self.send(poll, input).await {
            Ok(()) => {
                self.succeeded(Some(id), Step::Claim);
                info!(challenge = id, %monkey, %usdc, "the voter claimed its share of the challenge");
            }
            Err(e) => self.failed(Some(id), Step::Claim, &e),
        }
    }

    /// Whether challenge `id` and the voter's commitment in it read at the final block as `challenge` and `vote`, so no
    /// reorganisation can undo its end, the voter's settlement or its claims; not while the chain has no final block.
    /// The final block is read once a poll.
    /// Error cases:
    /// - the final block, or the challenge or the commitment there, does not read
    async fn final_as(&self, poll: &mut Poll, id: u64, (challenge, vote): (&Challenge, &Vote)) -> anyhow::Result<bool> {
        let finalized = match poll.finalized {
            Some(finalized) => finalized,
            None => *poll.finalized.insert(self.chain.finalized().await?),
        };
        let Some(at) = finalized else { return Ok(false) };
        let us = self.sender.account.address;
        let held = read(&self.chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
        let own = read(&self.chain, at, self.contract, voteOfCall { id: U256::from(id), voter: us }).await?;
        let last = held == *challenge && own == *vote;
        if !last {
            debug!(challenge = id, "the challenge's end is not yet final as the voter last read it");
        }
        Ok(last)
    }
}
