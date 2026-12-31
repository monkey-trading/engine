//! What a refusal means. An estimate is a refusal only once most providers find the call reverts at their latest block
//! (`AvailabilityChain::estimate`), which may lead the block the poll read at; and a call that passed its estimate
//! still reverts when another caller's lands first. So before the voter treats either as final, it reads at a fresh
//! agreed block what explains it. It gives up a commitment only once the challenge is no longer open, its commit window
//! has closed, or the voter had no weight at its snapshot. It counts a resolution or close done once the challenge is
//! no longer open, and a settlement done only once the commitment shows settled, or no longer due. Anything else is
//! tried again at the next poll.

use alloy::primitives::{Address, U256};
use tracing::debug;

use crate::vote::chain::staking::weightAtCall;
use crate::vote::chain::{OPEN, Vote, VoteChain, challengeOfCall, read, voteOfCall};
use crate::vote::voter::Voter;

impl<C: VoteChain> Voter<C> {
    /// Whether the chain's refusal of the voter's commitment in challenge `id` is final, by voted reads at a fresh agreed
    /// block: the challenge is no longer open, its commit window has closed, or the voter had no weight at its snapshot.
    /// Error cases:
    /// - the block, the challenge or the weight has no quorum
    pub(super) async fn commit_closed(&self, id: u64) -> anyhow::Result<bool> {
        let (at, time) = self.chain.agreed().await?;
        let challenge = read(&self.chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
        let opening = &challenge.opening;
        if opening.status != OPEN || time >= opening.commitEnds {
            return Ok(true);
        }
        let weight =
            weightAtCall { account: self.sender.account.address, blockNumber: U256::from(opening.snapshotBlock) };
        Ok(read(&self.chain, at, opening.staking, weight).await?.is_zero())
    }

    /// Whether challenge `id` is still open, by a voted read at a fresh agreed block.
    /// Error cases:
    /// - the block or the challenge has no quorum
    pub(super) async fn still_open(&self, id: u64) -> anyhow::Result<bool> {
        let (at, _) = self.chain.agreed().await?;
        let challenge = read(&self.chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
        Ok(challenge.opening.status == OPEN)
    }

    /// Whether the settlement of `voter`'s commitment in challenge `id`, which the chain refused or reverted for `why`,
    /// is done after all, as by another caller first: by a voted read at a fresh agreed block, it is done unless `due`
    /// holds of the commitment, and otherwise `why` stands.
    /// Error cases:
    /// - the block or the commitment has no quorum, or the commitment is still due
    pub(super) async fn settled_first(
        &self,
        id: u64,
        voter: Address,
        why: anyhow::Error,
        due: impl Fn(&Vote) -> bool,
    ) -> anyhow::Result<()> {
        if due(&self.fresh_vote(id, voter).await?) {
            return Err(why.context(format!("the chain shows {voter}'s commitment still due")));
        }
        debug!(challenge = id, %voter, "the settlement is done, as by another caller first");
        Ok(())
    }

    /// `voter`'s commitment in challenge `id`, by a voted read at a fresh agreed block.
    /// Error cases:
    /// - the block or the commitment has no quorum
    pub(super) async fn fresh_vote(&self, id: u64, voter: Address) -> anyhow::Result<Vote> {
        let (at, _) = self.chain.agreed().await?;
        read(&self.chain, at, self.contract, voteOfCall { id: U256::from(id), voter }).await
    }
}
