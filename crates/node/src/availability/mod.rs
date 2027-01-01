//! The node's answers to availability challenges (`contracts/src/Availability.sol`). A challenge names a checkpoint
//! the vault holds and one range of its commands, between two of its prefix points. It holds the checkpoint and every
//! later one until the range is published on chain. A range left unpublished by its deadline strikes the checkpoint.
//!
//! The responder answers from the log that a writer hands it (`LogSource`). As the poster, it answers from the log of
//! the node in office. As a copy, it answers from a copy of the log, which a following member, a standby and
//! `engine watch` each hold (`copy`). A copy answers only once a third of the deadline has passed, and only while the
//! challenge is still open.
//!
//! Every `[availability] poll_interval`, the responder reads the contract at the latest block the custody quorum agrees
//! on. It reads each challenge opened since its last read. From its start, it also reads back the challenges whose
//! deadline has not passed, from the newest down. It reads one page of them each poll, until it reaches one past its
//! deadline. It raises Warning `availability_challenged` for every open challenge.
//!
//! The responder answers a challenge that names a checkpoint its log holds as posted, with the challenge's points root.
//! It publishes the range from its relayer. The range's endpoint points go first, with their paths. Its entries follow,
//! in calls that each fit a transaction. The responder goes on from wherever the relayer's publication on chain stands,
//! so a restart or a dropped call goes on from there. It sends nothing while a call it sent may still land.
//!
//! A call sent before a restart can land late, and leave the publication where the log cannot go on. The responder
//! then fills the publication out to its end, which the contract discards, and publishes again.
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
use tracing::{debug, info, warn};

use crate::availability::chain::{Challenge, OPEN, Reads, Sending};
pub(crate) use crate::availability::copy::{Feed, HandedLog, Role};
use crate::availability::pieces::{CALL_PIECES, Place, calls_from};
use crate::availability::range::{Interval, RangeEntry};
use crate::config::NodeConfig;
use crate::custody::StandbyReader;
use crate::log::Manifest;
use crate::standby_key::chain::StandbyChain;

mod alerts;
mod book;
use book::Book;
pub(crate) mod bounds;
pub(crate) mod chain;
pub(crate) mod command;
mod copy;
pub(crate) mod gaps;
pub(crate) mod pieces;
pub(crate) mod published;
pub(crate) mod range;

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

/// The log the node answers from: its directory, the manifest its writer publishes, and whether the node posted the
/// checkpoints it holds or follows a copy of them.
#[derive(Clone, Debug)]
pub(crate) struct LogSource {
    pub dir: PathBuf,
    pub manifest: watch::Receiver<Manifest>,
    pub role: Role,
}

impl LogSource {
    /// The log of the node in office, which posts its checkpoints.
    pub(crate) fn poster(dir: PathBuf, manifest: watch::Receiver<Manifest>) -> Self {
        Self { dir, manifest, role: Role::Poster }
    }

    /// A copy of the log, which a following member, a standby or `engine watch` holds.
    pub(crate) fn copy(dir: PathBuf, manifest: watch::Receiver<Manifest>) -> Self {
        Self { dir, manifest, role: Role::Copy }
    }
}

/// Whether a checkpoint the vault holds is one the log holds, as posted.
#[derive(Clone, Debug)]
enum Ownership {
    Ours(Box<Interval>),
    /// The log holds a checkpoint at its seq only with another points root, so far.
    Foreign,
    /// The log holds no checkpoint entry at its seq, yet.
    Unheld,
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
    /// The log each writer hands the responder, none while no writer runs.
    feed: watch::Receiver<Option<LogSource>>,
    /// The log the current poll answers from.
    log: Option<LogSource>,
    pub poll: Duration,
    book: Book,
    /// Each challenged checkpoint the node has judged, by seq and points root.
    owned: BTreeMap<(u64, B256), Ownership>,
    /// How far the log has been read for each checkpoint it holds none of with the challenge's points root, so the
    /// next poll reads only what was appended since. Dropped with `owned` when another log is handed over.
    scanned: BTreeMap<(u64, B256), range::Scanned>,
    /// Each open challenge's range, once read from the log, with the checkpoint and first and last seqs it was read
    /// for: a reorganisation can put another challenge at the same id.
    ranges: BTreeMap<u64, ReadRange>,
    /// The open challenges `availability_challenged` and `availability_unanswered` have been raised for, each with the
    /// role it was raised in, which its resolution names again, and the
    /// foreign ones logged.
    challenged: BTreeMap<u64, Role>,
    unanswered: BTreeMap<u64, Role>,
    foreign: BTreeSet<u64>,
    /// The open command requests whose prefixes the log's entry does not join, logged once: a defence that posted
    /// other prefixes asked for them, its game is its own, and nothing pages for them.
    unjoined: BTreeSet<u64>,
    /// The open challenges a copy has published for, which `availability_published_from_copy` was raised for.
    copied: BTreeSet<u64>,
    /// The block the last call the relayer sent landed in: a read below it might not see the call.
    landed: u64,
    /// The most bytes of pieces one call carries.
    call_bytes: usize,
}

impl<C: Pin, S: Sending> Responder<C, S> {
    /// A responder that has read nothing yet, answering from `log`, as the tests and scenarios build one.
    #[cfg(test)]
    pub(crate) fn new(
        chain: C,
        sending: S,
        (contract, relayer): (Address, Address),
        log: LogSource,
        poll: Duration,
    ) -> Self {
        // The sender goes, and the receiver keeps its last value.
        Self::following(chain, sending, (contract, relayer), watch::channel(Some(log)).1, poll)
    }

    /// A responder that has read nothing yet, answering from the log `feed` holds at each poll.
    pub(crate) fn following(
        chain: C,
        sending: S,
        (contract, relayer): (Address, Address),
        feed: watch::Receiver<Option<LogSource>>,
        poll: Duration,
    ) -> Self {
        Self {
            chain,
            sending,
            contract,
            relayer,
            feed,
            log: None,
            poll,
            book: Book::default(),
            owned: BTreeMap::new(),
            scanned: BTreeMap::new(),
            ranges: BTreeMap::new(),
            challenged: BTreeMap::new(),
            unanswered: BTreeMap::new(),
            foreign: BTreeSet::new(),
            unjoined: BTreeSet::new(),
            copied: BTreeSet::new(),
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

    /// Runs one poll. It reads the open challenges, raises and resolves their alerts, and answers each one its log can
    /// answer. A copy answers once a third of the deadline has passed.
    ///
    /// While no writer hands it a log, it sends nothing and raises nothing. It still reads the challenges while one of
    /// its alerts is open, so it resolves the alert once the challenge ends. With no alert open, it reads nothing.
    /// Error cases:
    /// - the chain cannot be read
    pub(crate) async fn step(&mut self) -> anyhow::Result<()> {
        let role = self.refresh_log();
        let alerting = !(self.challenged.is_empty() && self.unanswered.is_empty() && self.copied.is_empty());
        if role.is_none() && !alerting {
            return Ok(());
        }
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
        let Some(role) = role else { return Ok(()) };
        let deadline = self.book.deadline.context("the deadline is read with the challenges")?;
        let ids: Vec<u64> =
            self.book.open.iter().filter(|(_, c)| c.status == OPEN && c.dueAt > time).map(|(id, _)| *id).collect();
        for id in ids {
            let Some(challenge) = self.book.open.get(&id).cloned() else { continue };
            let judged = self.ownership(id, &challenge).await;
            // A command request is judged against the log before it can page: one it does not join pages nothing.
            let pages = time >= challenge.dueAt.saturating_sub(deadline / 2)
                && !self.unanswered.contains_key(&id)
                && !self.unjoined.contains(&id);
            if challenge.command
                && pages
                && matches!(judged, Ok(Ownership::Ours(_)))
                && let Err(e) = self.judge_command(id, &challenge).await
            {
                warn!(challenge = id, seq = challenge.seq, "the requested command cannot be read from the log: {e:#}");
            }
            let answerable =
                !matches!(judged, Ok(Ownership::Foreign | Ownership::Unheld)) && !self.unjoined.contains(&id);
            self.alert(id, &challenge, (time, deadline), (answerable, role));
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
            // A copy leaves the first third of the deadline to the node in office.
            let from = copy::answers_from(challenge.dueAt, deadline);
            if role == Role::Copy && time < from {
                debug!(
                    challenge = id,
                    seq = challenge.seq,
                    from,
                    "a copy answers once a third of the deadline has passed"
                );
                continue;
            }
            if fenced {
                continue;
            }
            let answered = match challenge.command {
                true => self.answer_command(id, &challenge).await,
                false => self.answer(id, &challenge, &interval).await,
            };
            if let Err(e) = answered {
                warn!(challenge = id, seq = challenge.seq, "answering the availability challenge failed: {e:#}");
            }
        }
        Ok(())
    }

    /// Whether challenge `id` names a checkpoint the log holds as posted, logging once one it cannot answer. Only a
    /// checkpoint the log holds with the challenge's points root is kept. One the log holds no entry for, or holds only
    /// with another points root, is judged again at each call, as a copy that trails catches up. The read goes on from
    /// where the last one for the checkpoint ended (`range::Scanned`), so a call takes only the entries appended since.
    /// Such a copy may log the rebuilt link with the challenge's points root after the commands since its seq.
    /// Error cases:
    /// - the log's walk to the checkpoint fails
    async fn ownership(&mut self, id: u64, challenge: &Challenge) -> anyhow::Result<Ownership> {
        let key = (challenge.seq, B256::from(challenge.points.0));
        let judged = match self.owned.get(&key) {
            Some(judged) => judged.clone(),
            None => {
                let log = self.in_use()?;
                let (seq, points) = key;
                let mut scanned = self.scanned.get(&key).copied().unwrap_or_default();
                // The walk to the points runs only for a checkpoint that has the challenge's points root.
                let (judged, scanned) = tokio::task::spawn_blocking(move || {
                    let judged = (|| -> anyhow::Result<Ownership> {
                        Ok(match range::holds(&log.dir, &log.manifest, seq, points, &mut scanned)? {
                            None => Ownership::Unheld,
                            Some(false) => Ownership::Foreign,
                            Some(true) => match range::interval(&log.dir, &log.manifest, seq, Some(points))? {
                                Some(interval) if interval.v3.points == points => Ownership::Ours(Box::new(interval)),
                                Some(_) => Ownership::Foreign,
                                None => Ownership::Unheld,
                            },
                        })
                    })();
                    (judged, scanned)
                })
                .await
                .context("the walk to the checkpoint's points did not finish")?;
                self.scanned.insert(key, scanned);
                let judged = judged.with_context(|| format!("walking the log to the checkpoint at seq {seq}"))?;
                if matches!(judged, Ownership::Ours(_)) {
                    self.owned.insert(key, judged.clone());
                    self.scanned.remove(&key);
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
            if !self.may_send(id, challenge).await? {
                return Ok(());
            }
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
            let (log, interval_, index) = (self.in_use()?, interval.clone(), challenge.index as usize);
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
            if !self.may_send(id, challenge).await? {
                return Ok(());
            }
            self.landed = self.sending.send(self.contract, chain::publish_call(id, filler)).await?;
            return Ok(());
        };
        let total = calls.len();
        for (sent, call) in calls.into_iter().enumerate() {
            // A copy stops once another publisher's range stands, and either role once the log changes.
            if !self.may_send(id, challenge).await? {
                return Ok(());
            }
            self.landed = self.sending.send(self.contract, chain::publish_call(id, call)).await?;
            debug!(challenge = id, call = sent + 1, of = total, "published part of the challenged range");
        }
        info!(challenge = id, seq = challenge.seq, index = challenge.index, "published the challenged range");
        Ok(())
    }
}

/// Returns the responder that `[availability]` names, if any. It answers from the log that each writer the node runs
/// hands `feed` (`Feed`). The serving sequencer hands its log, which the responder answers from as the poster. A
/// following member or a standby hands its copy, which the responder answers from as a copy.
///
/// The responder reads the custody quorum at the block that the LogHeads contract's read agrees on. It sends from the
/// availability relayer through the checkpoint endpoint. One responder serves the process in both roles, so the relayer
/// never has two senders at once.
/// Error cases:
/// - the section is set without `[checkpoints]` or `[log_heads]`, or the reader or endpoint cannot be built
pub(crate) fn for_config(
    cfg: &NodeConfig,
    feed: watch::Receiver<Option<LogSource>>,
) -> anyhow::Result<Option<Responder<StandbyReader, chain::Endpoint>>> {
    let Some(section) = &cfg.availability else { return Ok(None) };
    let checkpoints = cfg.checkpoints.as_ref().context("[availability] requires [checkpoints]")?;
    let log_heads = cfg.log_heads.as_ref().context("[availability] requires [log_heads]")?;
    let reader = StandbyReader::connect_named(&cfg.custody, log_heads.contract, "availability")?;
    let endpoint = chain::Endpoint::new(checkpoints, section, cfg.custody.chain_id)?;
    let addresses = (section.contract, section.relayer);
    Ok(Some(Responder::following(reader, endpoint, addresses, feed, section.poll_interval)))
}

/// Spawns `for_config`'s responder, if any, into `tasks` for the process's life.
/// Error cases:
/// - as `for_config`
pub(crate) fn spawn(
    cfg: &NodeConfig,
    feed: watch::Receiver<Option<LogSource>>,
    tasks: &mut tokio::task::JoinSet<(&'static str, anyhow::Result<()>)>,
) -> anyhow::Result<()> {
    if let Some(responder) = for_config(cfg, feed)? {
        tasks.spawn(async move { ("availability", responder.run().await) });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
