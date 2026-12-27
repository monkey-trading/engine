//! The node's answers to availability challenges of its own checkpoints (`contracts/src/Availability.sol`). A challenge
//! names a checkpoint the vault holds and one range of its commands, between two of its prefix points, and holds the
//! checkpoint and every later one until the range is published on chain; left unpublished by its deadline, the
//! checkpoint is struck.
//!
//! Every `[availability] poll_interval`, the responder reads the contract at the latest block the custody quorum agrees
//! on: each challenge opened since its last read, and, from its start, those whose deadline has not passed, read back
//! from the newest a page a poll until one past its deadline. It raises Warning `availability_challenged` for every open
//! challenge. For each one naming a checkpoint its log holds as posted, the checkpoint entry's points root the
//! challenge's, it publishes the range at once from the availability relayer through the checkpoint endpoint: the
//! range's endpoint points with their paths first, then its entries in calls that each fit a transaction, from wherever
//! the relayer's publication on chain stands, so a restart or a dropped call goes on from there, and never while a call
//! this process sent may still land. A call sent before a restart can land late and leave the publication where the log
//! cannot go on; the responder then fills it out to its end, which the contract discards, and publishes again.
//!
//! Past half the deadline with the challenge still open, it raises Critical `availability_unanswered`, unless the log
//! holds no entry at the checkpoint's seq or holds it with another points root: such a challenge cannot be answered
//! from here and is logged once, and a checkpoint the log does not hold yet is judged again at each poll. Both alerts
//! end once the challenge is no longer open. A challenge is read again at each poll until its deadline passes, so a
//! reorganisation that opens it again is answered, and a read below the relayer's last call sends nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::eip712::B256;
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, error, info, warn};

use crate::availability::chain::{Challenge, OPEN, Reads, Sending};
use crate::availability::pieces::{CALL_PIECES, Place, calls_from};
use crate::availability::range::{Interval, RangeEntry};
use crate::config::NodeConfig;
use crate::custody::StandbyReader;
use crate::log::Manifest;
use crate::standby_key::chain::StandbyChain;

pub(crate) mod bounds;
pub(crate) mod chain;
pub(crate) mod gaps;
pub(crate) mod pieces;
pub(crate) mod published;
pub(crate) mod range;

/// The most challenges one poll reads back from the newest at a start, until one past its deadline.
const START_SCAN: u64 = 256;
/// The most new challenges one poll reads.
const NEW_PER_POLL: u64 = 64;

/// Pins the latest block a chain agrees on, whose reads are `Reads`.
pub(crate) trait Pin: Sync {
    type Block<'a>: Reads
    where
        Self: 'a;

    /// The latest agreed block.
    /// Error cases:
    /// - no quorum on the block
    fn latest(&self) -> impl Future<Output = anyhow::Result<Self::Block<'_>>> + Send;
}

impl<C: StandbyChain> Pin for C {
    type Block<'a>
        = C::Block<'a>
    where
        Self: 'a;

    async fn latest(&self) -> anyhow::Result<C::Block<'_>> {
        StandbyChain::latest(self).await
    }
}

/// The log the node answers from: its directory and the manifest its writer publishes.
#[derive(Clone, Debug)]
pub(crate) struct LogSource {
    pub dir: PathBuf,
    pub manifest: watch::Receiver<Manifest>,
}

/// Whether a checkpoint the vault holds is one the log holds, as posted.
#[derive(Clone, Debug)]
enum Ownership {
    Ours(Box<Interval>),
    /// The log holds a checkpoint entry at its seq with another points root.
    Foreign,
    /// The log holds no checkpoint entry at its seq, yet.
    Unheld,
}

/// What the responder has read of the contract: the next challenge id not yet read, `None` before the start's read,
/// the next older id the start's read goes on back from, `None` once it reached one past its deadline, the deadline,
/// and, by id, the challenges open at the last read and those not yet past their deadline, read again at each poll.
#[derive(Default)]
struct Book {
    next: Option<u64>,
    back: Option<u64>,
    deadline: Option<u64>,
    open: BTreeMap<u64, Challenge>,
}

/// A challenge's range as read from the log: the checkpoint and the first and last seqs it was read for, and its
/// entries.
type ReadRange = ((u64, u64, u64), Vec<RangeEntry>);

/// The node's availability responder.
pub(crate) struct Responder<C, S> {
    pub chain: C,
    pub sending: S,
    pub contract: Address,
    pub relayer: Address,
    pub log: LogSource,
    pub poll: Duration,
    book: Book,
    /// Each challenged checkpoint the node has judged, by seq and points root.
    owned: BTreeMap<(u64, B256), Ownership>,
    /// Each open challenge's range, once read from the log, with the checkpoint and first and last seqs it was read
    /// for: a reorganisation can put another challenge at the same id.
    ranges: BTreeMap<u64, ReadRange>,
    /// The open challenges `availability_challenged` and `availability_unanswered` have been raised for, and the
    /// foreign ones logged.
    challenged: BTreeSet<u64>,
    unanswered: BTreeSet<u64>,
    foreign: BTreeSet<u64>,
    /// The block the last call the relayer sent landed in: a read below it might not see the call.
    landed: u64,
    /// The most bytes of pieces one call carries.
    call_bytes: usize,
}

impl Book {
    /// Reads the new challenges, a page of the start's read back and the held ones at `block`, returning those no longer
    /// open. Nothing it read counts until every read has succeeded, so a failed read is made again at the next poll.
    /// Error cases:
    /// - a read fails
    async fn read(&mut self, block: &impl Reads, contract: Address) -> anyhow::Result<Vec<(u64, Challenge)>> {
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
fn same_challenge(a: &Challenge, b: &Challenge) -> bool {
    (a.challenger, a.seq, a.points, a.postedAt, a.epoch, a.dueAt)
        == (b.challenger, b.seq, b.points, b.postedAt, b.epoch, b.dueAt)
}

impl<C: Pin, S: Sending> Responder<C, S> {
    /// A responder that has read nothing yet.
    pub(crate) fn new(
        chain: C,
        sending: S,
        (contract, relayer): (Address, Address),
        log: LogSource,
        poll: Duration,
    ) -> Self {
        Self {
            chain,
            sending,
            contract,
            relayer,
            log,
            poll,
            book: Book::default(),
            owned: BTreeMap::new(),
            ranges: BTreeMap::new(),
            challenged: BTreeSet::new(),
            unanswered: BTreeSet::new(),
            foreign: BTreeSet::new(),
            landed: 0,
            call_bytes: CALL_PIECES,
        }
    }

    /// This responder, its calls carrying at most `bytes` bytes of pieces each, so a scenario's small range takes
    /// several transactions.
    #[cfg(test)]
    pub(crate) fn with_call_bytes(mut self, bytes: usize) -> Self {
        self.call_bytes = bytes;
        self
    }

    /// Answers challenges until the task is dropped.
    /// Error cases:
    /// - none: a failed read or send is logged and tried again at the next poll
    pub(crate) async fn run(mut self) -> anyhow::Result<()> {
        let mut poll = interval(self.poll);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            poll.tick().await;
            if let Err(e) = self.step().await {
                warn!("the availability responder's poll failed: {e:#}");
            }
        }
    }

    /// One poll: reads the open challenges, raises and resolves their alerts, and answers each of the node's own.
    /// Error cases:
    /// - the chain cannot be read
    pub(crate) async fn step(&mut self) -> anyhow::Result<()> {
        let contract = self.contract;
        let (time, closed, fenced) = {
            let Self { chain, book, landed, .. } = &mut *self;
            let block = chain.latest().await?;
            // A read below the relayer's last call might not see it: read and alert, but send nothing.
            let fenced = block.number() < *landed;
            if fenced {
                debug!(landed = *landed, "the agreed block trails the relayer's last call");
            }
            let closed = book.read(&block, contract).await?;
            (block.time(), closed, fenced)
        };
        for (id, challenge) in closed {
            self.closed(id, &challenge);
        }
        let deadline = self.book.deadline.context("the deadline is read with the challenges")?;
        let ids: Vec<u64> =
            self.book.open.iter().filter(|(_, c)| c.status == OPEN && c.dueAt > time).map(|(id, _)| *id).collect();
        for id in ids {
            let Some(challenge) = self.book.open.get(&id).cloned() else { continue };
            let judged = self.ownership(id, &challenge).await;
            let answerable = !matches!(judged, Ok(Ownership::Foreign | Ownership::Unheld));
            self.alert(id, &challenge, time, deadline, answerable);
            let interval = match judged {
                Ok(Ownership::Ours(interval)) => interval,
                Ok(Ownership::Foreign | Ownership::Unheld) => continue,
                Err(e) => {
                    warn!(
                        challenge = id,
                        seq = challenge.seq,
                        "the challenged checkpoint cannot be read from the log: {e:#}"
                    );
                    continue;
                }
            };
            if fenced {
                continue;
            }
            if let Err(e) = self.answer(id, &challenge, &interval).await {
                warn!(challenge = id, seq = challenge.seq, "answering the availability challenge failed: {e:#}");
            }
        }
        Ok(())
    }

    /// Whether challenge `id` names a checkpoint the log holds as posted, logging once one it cannot answer. A
    /// checkpoint the log holds no entry for is judged again at each call, as a copy that trails catches up.
    /// Error cases:
    /// - the log's walk to the checkpoint fails
    async fn ownership(&mut self, id: u64, challenge: &Challenge) -> anyhow::Result<Ownership> {
        let key = (challenge.seq, B256::from(challenge.points.0));
        let judged = match self.owned.get(&key) {
            Some(judged) => judged.clone(),
            None => {
                let log = self.log.clone();
                let seq = challenge.seq;
                let interval = tokio::task::spawn_blocking(move || range::interval(&log.dir, &log.manifest, seq))
                    .await
                    .context("the walk to the checkpoint's points did not finish")?
                    .with_context(|| format!("walking the log to the checkpoint at seq {seq}"))?;
                let judged = match interval {
                    Some(interval) if interval.v3.points == key.1 => Ownership::Ours(Box::new(interval)),
                    Some(_) => Ownership::Foreign,
                    None => Ownership::Unheld,
                };
                if !matches!(judged, Ownership::Unheld) {
                    self.owned.insert(key, judged.clone());
                }
                judged
            }
        };
        if matches!(judged, Ownership::Foreign | Ownership::Unheld) && self.foreign.insert(id) {
            warn!(
                challenge = id,
                seq = challenge.seq,
                "an availability challenge names a checkpoint this log does not hold as posted: it cannot be answered \
                 from here"
            );
        }
        Ok(judged)
    }

    /// Raises `availability_challenged` for challenge `id` once, and, when the log can answer it or cannot be read,
    /// `availability_unanswered` once past half the deadline.
    fn alert(&mut self, id: u64, challenge: &Challenge, time: u64, deadline: u64, answerable: bool) {
        let (seq, index, due) = (challenge.seq, challenge.index, challenge.dueAt);
        if self.challenged.insert(id) {
            warn!(
                alert = "availability_challenged",
                challenge = id,
                seq,
                "a challenge holds the checkpoint at seq {seq} and every later one until range {index} is published, \
                 due by {due}"
            );
        }
        if answerable && time >= due.saturating_sub(deadline / 2) && self.unanswered.insert(id) {
            error!(
                alert = "availability_unanswered",
                challenge = id,
                seq,
                "range {index} of the checkpoint at seq {seq} is still unpublished past half its deadline: it is \
                 struck at {due} unless it is published by then"
            );
        }
    }

    /// Ends the alerts of challenge `id`, which is no longer open, under the fields they were raised with.
    fn closed(&mut self, id: u64, challenge: &Challenge) {
        let (seq, status) = (challenge.seq, challenge.status);
        self.ranges.remove(&id);
        self.foreign.remove(&id);
        if self.challenged.remove(&id) {
            info!(
                alert_resolved = "availability_challenged",
                challenge = id,
                seq,
                "the challenge ended, status {status}"
            );
        }
        if self.unanswered.remove(&id) {
            info!(
                alert_resolved = "availability_unanswered",
                challenge = id,
                seq,
                "the challenge ended, status {status}"
            );
        }
    }

    /// Publishes challenge `id`'s range: its bounds first, then its entries from where the relayer's publication on
    /// chain stands, each call waited for; nothing while a call this process sent may still land. A publication standing
    /// where the log cannot go on, at a place no entry's pieces end at or on another prefix, as a call sent before a
    /// restart can leave it, is filled out to its end so the contract discards it, and published again from the start.
    /// Error cases:
    /// - a call sent earlier is still pending, a read or send fails, or the log lacks the range
    async fn answer(&mut self, id: u64, challenge: &Challenge, interval: &Interval) -> anyhow::Result<()> {
        // A call sent earlier that may still land would move the track this answer goes on from.
        if let Some(landed) = self.sending.settle().await? {
            self.landed = self.landed.max(landed);
            return Ok(());
        }
        if !challenge.bounded {
            let bounds = bounds::bounds(&interval.points, challenge.index as usize)?;
            self.landed = self.sending.send(self.contract, chain::bound_call(id, bounds)).await?;
            info!(challenge = id, seq = challenge.seq, "bounded the challenged range");
            return Ok(());
        }
        let track = {
            let block = self.chain.latest().await?;
            if block.number() < self.landed {
                return Ok(());
            }
            block.track(self.contract, id, self.relayer).await?
        };
        let place = match track.started {
            true => Place { seq: track.nextSeq, chunks: track.chunks },
            false => Place { seq: challenge.firstSeq, chunks: 0 },
        };
        let identity = (challenge.seq, challenge.firstSeq, challenge.endSeq);
        if self.ranges.get(&id).is_none_or(|(read_for, _)| *read_for != identity) {
            let (log, interval_, index) = (self.log.clone(), interval.clone(), challenge.index as usize);
            let entries =
                tokio::task::spawn_blocking(move || range::entries_of(&log.dir, &log.manifest, &interval_, index))
                    .await
                    .context("reading the range did not finish")??;
            self.ranges.insert(id, (identity, entries));
        }
        let range = &self.ranges[&id].1;
        let calls = calls_from(range, place, self.call_bytes);
        let on_log = !track.started
            || pieces::prefix_before(range, B256::from(challenge.startPrefix.0), place.seq)
                == Some(B256::from(track.prefix.0));
        let Ok(calls) = calls.and_then(|calls| if on_log { Ok(calls) } else { anyhow::bail!("another prefix") }) else {
            // A call that landed at another place than it was built for left the track where the log cannot go on.
            warn!(
                challenge = id,
                seq = challenge.seq,
                "the relayer's publication stands at seq {} off the log: abandoning it to publish again",
                place.seq
            );
            let filler = pieces::abandon(place, challenge.endSeq);
            self.landed = self.sending.send(self.contract, chain::publish_call(id, filler)).await?;
            return Ok(());
        };
        let total = calls.len();
        for (sent, call) in calls.into_iter().enumerate() {
            self.landed = self.sending.send(self.contract, chain::publish_call(id, call)).await?;
            debug!(challenge = id, call = sent + 1, of = total, "published part of the challenged range");
        }
        info!(challenge = id, seq = challenge.seq, index = challenge.index, "published the challenged range");
        Ok(())
    }
}

/// Spawns the responder `[availability]` names, if any, over the log in `node.log_dir` whose writer publishes
/// `manifest`, reading the custody quorum at the block the LogHeads contract's read agrees and sending through the
/// checkpoint endpoint.
/// Error cases:
/// - the section is set without `[checkpoints]` or `[log_heads]`, or the reader or endpoint cannot be built
pub(crate) fn spawn(
    cfg: &NodeConfig,
    manifest: watch::Receiver<Manifest>,
    tasks: &mut tokio::task::JoinSet<(&'static str, anyhow::Result<()>)>,
) -> anyhow::Result<()> {
    let Some(section) = &cfg.availability else { return Ok(()) };
    let checkpoints = cfg.checkpoints.as_ref().context("[availability] requires [checkpoints]")?;
    let log_heads = cfg.log_heads.as_ref().context("[availability] requires [log_heads]")?;
    let reader = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "availability")?;
    let endpoint = chain::Endpoint::new(checkpoints, section, cfg.custody.chain_id)?;
    let log = LogSource { dir: cfg.node.log_dir.clone(), manifest };
    let responder = Responder::new(reader, endpoint, (section.contract, section.relayer), log, section.poll_interval);
    tasks.spawn(async move { ("availability", responder.run().await) });
    Ok(())
}

#[cfg(test)]
mod tests;
