//! A defender's publication of the command it opened a game with, once the challenger asks for it
//! (`ReplayDisputeExtension.request`): the entry its own log holds at the command's seq, published to the availability
//! contract in 64 KiB chunks from wherever this side's publication stands
//! (`crate::availability::command::publish_calls`, which ends a publication a repeated chunk overran so the contract
//! discards it), so a defence whose command nobody else publishes does not lose its game for want of it. The trading
//! server leaves this to its `[availability]` responder, which answers every request of its checkpoints; a watcher
//! publishes for the games it defends.

use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use tracing::{info, warn};

use crate::availability::chain as availability;
use crate::dispute::chain::{Reads, Sends};
use crate::dispute::contract::GameState;
use crate::dispute::play::{Played, Side, names_input};

impl Side<'_> {
    /// Publishes the command `state`, this side's suspended defence of `game`, asked for, from this side's log, one
    /// chunk a call from where its publication stands, while the request is open before its deadline: the last call
    /// sent, or none when nothing is left to publish.
    /// Error cases:
    /// - a read or send fails, or the log does not hold the I the defence opened with at the command's seq
    pub(crate) async fn publish(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
    ) -> anyhow::Result<Option<Played>> {
        let contract = self.deployment.availability;
        let id = state.tail.request;
        let request = reads.view(contract, availability::challengeOfCall { id }).await?;
        if request.status != availability::OPEN || reads.time() >= request.dueAt {
            return Ok(None);
        }
        let track = reads.view(contract, availability::trackOfCall { id, publisher: sends.sender() }).await?;
        let seq = state.commandSeq;
        let (bytes, chunked, input) = self.claims.blocking(move |log| log.entry(seq)).await?;
        ensure!(chunked && names_input(input, state), "this side's log does not hold the I it opened seq {seq} with");
        let from = if track.started { track.chunks as usize } else { 0 };
        let id = u64::try_from(id).context("a request id past u64")?;
        let calls = crate::availability::command::publish_calls(id, &bytes, from)?;
        let overrun = crate::availability::command::overruns(&bytes, from);
        let mut landed = None;
        for call in calls {
            let sent = sends.send(contract, call.abi_encode(), request.dueAt).await;
            landed = Some(sent.context("publishing the requested command")?);
        }
        if overrun {
            warn!(
                game,
                request = id,
                seq,
                chunks = from,
                "the publication counts the command's chunks or more: ended it, which the contract discards, to publish again"
            );
        } else if landed.is_some() {
            info!(game, request = id, seq, "published the requested command");
        }
        Ok(landed.map(|block| Played::Moved("publish", block)))
    }
}
