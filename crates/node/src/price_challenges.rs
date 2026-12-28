//! The node's watch on price challenges of its checkpoints (`contracts/src/PriceVote.sol`). A challenge names a venue
//! quote the log carries under a checkpoint the vault holds, and holds that checkpoint and every later one until MONKEY
//! stakers resolve it by a vote, or another dispute strikes the checkpoint. The node answers nothing: the vote is the
//! stakers', and a challenge upheld strikes the checkpoint, which `checkpoint_struck` pages.
//!
//! Every `[price_vote] poll_interval`, the watch reads the contract at the latest block the custody quorum agrees on:
//! each challenge opened since its last read, the open ones it holds, and, from its start, every challenge before it,
//! newest first, a page a poll, since a challenge no one resolves holds its checkpoint for good. It raises Warning
//! `price_challenged` for each open challenge and resolves it once the challenge is no longer open, or a reorganisation
//! undid it or put another at its id; a challenge it reads ended without holding it, as one that ended while the node
//! was down, is resolved too, which pages nothing where no episode is open. An end it saw is read again at each poll
//! until the final block shows it, so a reorganisation that undoes it raises the alert again.

use std::collections::BTreeMap;
use std::time::Duration;

use alloy::primitives::{Address, U256};
use anyhow::Context;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{info, warn};

use crate::config::NodeConfig;
use crate::custody::StandbyReader;
use crate::handover::assigned::call;
use crate::standby_key::chain::{AgreedBlock, StandbyChain};
use crate::vote::chain::{CLOSED, Challenge, OPEN, REJECTED, RESOLVED, UPHELD, challengeCountCall, challengeOfCall};

/// The most challenges one poll reads, new ones and the start's read alike.
const PER_POLL: u64 = 64;

/// Pins the latest block a chain agrees on, whose reads are `Reads`.
pub(crate) trait Pin: Sync {
    type Block<'a>: Reads
    where
        Self: 'a;

    /// The latest agreed block.
    /// Error cases:
    /// - no quorum on the block
    fn latest(&self) -> impl Future<Output = anyhow::Result<Self::Block<'_>>> + Send;

    /// The highest block a strict majority holds final.
    /// Error cases:
    /// - as `latest`, or no final block yet
    fn finalized(&self) -> impl Future<Output = anyhow::Result<Self::Block<'_>>> + Send;
}

impl<C: StandbyChain> Pin for C {
    type Block<'a>
        = C::Block<'a>
    where
        Self: 'a;

    async fn latest(&self) -> anyhow::Result<C::Block<'_>> {
        StandbyChain::latest(self).await
    }

    async fn finalized(&self) -> anyhow::Result<C::Block<'_>> {
        StandbyChain::finalized(self).await
    }
}

/// What the node reads of the contract at one agreed block.
pub(crate) trait Reads: Send + Sync {
    /// The challenges opened so far, the highest id.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    fn count(&self, contract: Address) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// Challenge `id`, empty at an id the contract holds none at.
    /// Error cases:
    /// - as `count`
    fn challenge(&self, contract: Address, id: u64) -> impl Future<Output = anyhow::Result<Challenge>> + Send;
}

impl<B: AgreedBlock> Reads for B {
    async fn count(&self, contract: Address) -> anyhow::Result<u64> {
        let count = call(self, "price_vote_count", contract, challengeCountCall {}).await?;
        u64::try_from(count).context("a challenge count past u64")
    }

    async fn challenge(&self, contract: Address, id: u64) -> anyhow::Result<Challenge> {
        call(self, "price_vote_challenge", contract, challengeOfCall { id: U256::from(id) }).await
    }
}

/// The node's watch on the price vote.
pub(crate) struct Watch<C> {
    chain: C,
    contract: Address,
    poll: Duration,
    /// The next challenge id not yet read, `None` before the start's read.
    next: Option<u64>,
    /// The ids the start's read has yet to reach, lowest and highest, read from the highest down.
    back: Option<(u64, u64)>,
    /// The open challenges `price_challenged` is raised for, by id, as they read when raised.
    open: BTreeMap<u64, Challenge>,
    /// The challenges this run saw end whose end is not yet final, read again at each poll: a reorganisation can undo
    /// an end and hold the checkpoint again.
    ending: BTreeMap<u64, Challenge>,
}

/// Whether `a` and `b`, read at one id, are the same challenge: a reorganisation can put another there.
fn same_challenge(a: &Challenge, b: &Challenge) -> bool {
    let (a, b) = (&a.opening, &b.opening);
    (a.challenger, a.checkpointSeq, a.subject, a.commitEnds) == (b.challenger, b.checkpointSeq, b.subject, b.commitEnds)
}

impl<C: Pin> Watch<C> {
    /// A watch that has read nothing yet.
    pub(crate) fn new(chain: C, contract: Address, poll: Duration) -> Self {
        Self { chain, contract, poll, next: None, back: None, open: BTreeMap::new(), ending: BTreeMap::new() }
    }

    /// Watches until the task is dropped.
    /// Error cases:
    /// - none: a failed read is logged and made again at the next poll
    pub(crate) async fn run(mut self) -> anyhow::Result<()> {
        let mut poll = interval(self.poll);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            poll.tick().await;
            if let Err(e) = self.step().await {
                warn!("the price vote watch's poll failed: {e:#}");
            }
        }
    }

    /// One poll: reads the new challenges, a page of the start's read back and the open ones held, then raises and
    /// resolves their alerts. Nothing it read counts until every read has succeeded, so a failed read is made again at
    /// the next poll.
    /// Error cases:
    /// - the chain cannot be read
    pub(crate) async fn step(&mut self) -> anyhow::Result<()> {
        let (read, next, back) = self.read().await?;
        (self.next, self.back) = (Some(next), back);
        for (id, challenge) in read {
            self.judge(id, challenge);
        }
        self.settle_ends().await
    }

    /// Forgets each end this run saw once the final block shows the same challenge ended; one the final block still
    /// shows open is read again at the next poll.
    /// Error cases:
    /// - the final block cannot be read
    async fn settle_ends(&mut self) -> anyhow::Result<()> {
        if self.ending.is_empty() {
            return Ok(());
        }
        let mut done = Vec::new();
        {
            let block = self.chain.finalized().await?;
            for (id, ended) in &self.ending {
                let at_final = block.challenge(self.contract, *id).await?;
                if same_challenge(ended, &at_final) && at_final.opening.status != OPEN {
                    done.push(*id);
                }
            }
        }
        for id in done {
            self.ending.remove(&id);
        }
        Ok(())
    }

    /// The challenges one poll reads, by id, with the next id not yet read and what the start's read has yet to reach.
    /// Error cases:
    /// - the chain cannot be read
    async fn read(&self) -> anyhow::Result<(Vec<(u64, Challenge)>, u64, Option<(u64, u64)>)> {
        let block = self.chain.latest().await?;
        let count = block.count(self.contract).await?;
        let (mut ids, next, back) = match self.next {
            // A reorganisation that undid challenges may open others at the same ids: read them again.
            Some(next) => {
                let next = next.min(count + 1);
                let last = count.min(next.saturating_add(PER_POLL - 1));
                ((next..=last).collect::<Vec<_>>(), last.max(next - 1) + 1, self.back)
            }
            None => (Vec::new(), count + 1, (count > 0).then_some((1, count))),
        };
        let back = match back {
            Some((low, high)) => {
                let page = high.saturating_sub(PER_POLL - 1).max(low);
                ids.extend((page..=high).rev());
                (page > low).then(|| (low, page - 1))
            }
            None => None,
        };
        let held: Vec<u64> = self.open.keys().chain(self.ending.keys()).copied().collect();
        ids.extend(held.into_iter().filter(|id| !ids.contains(id)).collect::<Vec<_>>());
        let mut read = Vec::with_capacity(ids.len());
        for id in ids {
            read.push((id, block.challenge(self.contract, id).await?));
        }
        Ok((read, next, back))
    }

    /// Raises `price_challenged` for challenge `id` while it is open, and resolves it once the challenge it was raised
    /// for is no longer open or no longer there.
    fn judge(&mut self, id: u64, challenge: Challenge) {
        // An end this run saw, read again before it is final: still ended, it waits; open again, it is raised again.
        if let Some(ended) = self.ending.remove(&id)
            && same_challenge(&ended, &challenge)
            && challenge.opening.status != OPEN
        {
            self.ending.insert(id, challenge);
            return;
        }
        let held = self.open.contains_key(&id);
        if let Some(held) = self.open.get(&id) {
            let same = same_challenge(held, &challenge);
            let ended = match same {
                false => Some("a reorganisation undid it"),
                true if challenge.opening.status == OPEN => None,
                true => Some(ending(&challenge)),
            };
            let Some(how) = ended else { return };
            let seq = held.opening.checkpointSeq;
            info!(alert_resolved = "price_challenged", challenge = id, seq, "the price challenge ended: {how}");
            self.open.remove(&id);
            if same {
                self.ending.insert(id, challenge.clone());
            }
        }
        if challenge.opening.status != OPEN {
            // One that ended unheld, as while the node was down, may still have an episode an earlier run raised: a
            // resolve with no open episode pages nothing.
            if !held && challenge.opening.status != 0 {
                let (seq, how) = (challenge.opening.checkpointSeq, ending(&challenge));
                info!(alert_resolved = "price_challenged", challenge = id, seq, "the price challenge ended: {how}");
            }
            return;
        }
        let (opening, quote) = (&challenge.opening, &challenge.quote);
        let seq = opening.checkpointSeq;
        warn!(
            alert = "price_challenged",
            challenge = id,
            seq,
            "a challenge of the {:?} quote of market {} at seq {} holds the checkpoint at seq {seq} and every later one \
             until MONKEY stakers resolve it: commits end at {}, reveals at {}",
            quote.source,
            quote.market,
            quote.seq,
            opening.commitEnds,
            opening.revealEnds,
        );
        self.open.insert(id, challenge);
    }
}

/// How a challenge that is no longer open ended.
fn ending(challenge: &Challenge) -> &'static str {
    match (challenge.opening.status, challenge.opening.outcome) {
        (RESOLVED, UPHELD) => "upheld, so the checkpoint is struck",
        (RESOLVED, REJECTED) => "rejected",
        (RESOLVED, _) if challenge.opening.quorum => "inconclusive",
        (RESOLVED, _) => "without a quorum",
        (CLOSED, _) => "closed, as another dispute struck the checkpoint",
        _ => "a reorganisation undid it",
    }
}

/// Spawns the watch `[price_vote]` names, if any, reading the custody quorum at the block the LogHeads contract's read
/// agrees.
/// Error cases:
/// - the section is set without `[log_heads]`, or the reader cannot be built
pub(crate) fn spawn(
    cfg: &NodeConfig,
    tasks: &mut tokio::task::JoinSet<(&'static str, anyhow::Result<()>)>,
) -> anyhow::Result<()> {
    let Some(section) = &cfg.price_vote else { return Ok(()) };
    let log_heads = cfg.log_heads.as_ref().context("[price_vote] requires [log_heads]")?;
    let reader = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "price_vote")?;
    let watch = Watch::new(reader, section.contract, section.poll_interval);
    tasks.spawn(async move { ("price vote", watch.run().await) });
    Ok(())
}

#[cfg(test)]
mod tests;
