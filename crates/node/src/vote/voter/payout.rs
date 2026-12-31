//! How the voter takes its USDC. A claim in the vote credits its share of a forfeited bond in the bond escrow, which
//! pays it only on a call naming the recipient. Each poll reads the voter's credit there at the agreed block and, while
//! it is not zero, sends that call for the voter's own account, so the USDC leaves the escrow without another caller.

use alloy::sol_types::SolCall;
use anyhow::Context;
use tracing::info;

use crate::vote::chain::escrow::{claimCall, claimableCall};
use crate::vote::chain::{VoteChain, read};
use crate::vote::voter::episodes::Step;
use crate::vote::voter::{Poll, Voter};

impl<C: VoteChain> Voter<C> {
    /// Pays the voter's credit in the bond escrow out to its account, warning `vote_failed` for the `payout` step while
    /// it fails; it is tried again at the next poll.
    pub(super) async fn pay_out(&mut self, poll: &mut Poll) {
        match self.payout(poll).await {
            Ok(()) => self.succeeded(None, Step::Payout),
            Err(e) => self.failed(None, Step::Payout, &e),
        }
    }

    /// Reads the voter's credit in the bond escrow at the poll's block and, while it is not zero, sends the escrow's
    /// `claim` for the voter's account.
    /// Error cases:
    /// - the escrow is unknown, the credit does not read, or the call fails as `Sender::call`'s does
    async fn payout(&mut self, poll: &mut Poll) -> anyhow::Result<()> {
        let escrow = self.escrow.context("the vote's bond escrow is read before any payout")?;
        let us = self.sender.account.address;
        let credit = read(&self.chain, poll.at, escrow, claimableCall { recipient: us }).await?;
        if credit.is_zero() {
            return Ok(());
        }
        self.send_to(poll, escrow, claimCall { recipient: us }.abi_encode().into()).await?;
        info!(%credit, "the voter paid its USDC credit out of the bond escrow to its account");
        Ok(())
    }
}
