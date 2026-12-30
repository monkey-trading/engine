//! The watcher's reads of the challenges: each id read in order, progress kept id by id, the watcher's own among them,
//! and each read again until its outcome is past a reorganisation; each published range read back and kept, tried again at each poll until it is, a standing one whose entry is
//! not its command paged; each kept range compared with the copy; and the kept ranges whose postings the vault no
//! longer holds dropped.

use alloy::primitives::{B256, U256};
use anyhow::Context;
use tracing::{error, info, warn};

use super::{Own, PUBLISHED, SETTLED_FOR, Watch, copy_commands, subject_of, view};
use crate::availability::chain::{Challenge, OPEN, challengeCountCall, challengeOfCall, deadlineCall};
use crate::availability::published::{Origin, Published, Ranges, Unparsable, read_back};
use crate::checkpoints::store::{checkpointAtCall, latestPastWindowCall};
use crate::custody::BlockRef;
use crate::watch::availability::CopyView;
use crate::watch::availability::chain::AvailabilityChain;

/// The polls a published range may fail to read back before `watch_published_unread` pages.
pub(super) const UNREAD_PAGE: u32 = 3;
/// The most a poll spends reading published ranges back.
const READ_BACK_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

impl Watch {
    /// Reads the open challenges and those from `next` on, moving `next` past each id once it is read, then reads back
    /// each published range not yet kept, whether or not every read succeeded, and compares the kept ranges not yet
    /// compared with the copy.
    /// Error cases:
    /// - a read of a challenge fails; a failed read-back is logged, counted and tried at the next poll
    pub(super) async fn read(
        &mut self,
        chain: &impl AvailabilityChain,
        (at, time): (BlockRef, u64),
        copy: Option<&CopyView>,
    ) -> anyhow::Result<()> {
        self.polls += 1;
        let listed = self.list(chain, (at, time)).await;
        self.read_backs(chain, at, copy).await;
        listed
    }

    /// Compares with the copy each kept range not yet compared whose posting the vault still holds, dropping those it
    /// no longer holds, which bind nothing.
    pub(super) async fn compare_kept(&mut self, copy: &CopyView) {
        for range in std::mem::take(&mut self.unchecked) {
            if !self.ranges.holds(range.first_seq, range.origin) {
                continue;
            }
            if let Err(e) = self.compare(&range, copy).await {
                warn!(challenge = range.challenge, "comparing a kept range with the copy failed: {e:#}");
                self.unchecked.push(range);
            }
        }
    }

    /// Reads the challenges held for reading again and those from `next` on, moving `next` past each id once it is
    /// read.
    /// Error cases:
    /// - a read fails
    async fn list(&mut self, chain: &impl AvailabilityChain, (at, time): (BlockRef, u64)) -> anyhow::Result<()> {
        if self.deadline.is_none() {
            self.deadline = Some(view(chain, at, self.contract, deadlineCall {}).await?);
        }
        let count = view(chain, at, self.contract, challengeCountCall {}).await?;
        let count = u64::try_from(count).context("a challenge count past u64")?;
        // A reorganisation that undid challenges may open others at the same ids: read them again.
        self.next = self.next.min(count + 1);
        for id in self.open.keys().copied().collect::<Vec<_>>() {
            let challenge = view(chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
            self.sort(id, &challenge, time);
        }
        let last = count.min(self.next.saturating_add(super::READS_PER_POLL - 1));
        for id in self.next..=last {
            let challenge = view(chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
            self.sort(id, &challenge, time);
            self.next = id + 1;
        }
        self.caught_up = self.next > count;
        Ok(())
    }

    /// Takes challenge `id` as read at time `time`: an open one followed, a published one queued for its read-back
    /// unless its range is kept, and the subject of either never challenged by the watcher; a command request names no
    /// range, so it is neither. One that is over is read
    /// again until `SETTLED_FOR` past its deadline, and taken again only once it reads otherwise: then an outcome of the
    /// watcher's own it showed goes with its follow-up, and if it was the latest, the stop it set goes too and is taken
    /// again from the chain, as after a start; and a read-back queued for it is dropped. One of the watcher's own that is open becomes its own again.
    fn sort(&mut self, id: u64, challenge: &Challenge, time: u64) {
        let subject = subject_of(
            challenge.seq,
            (challenge.epoch, challenge.postedAt),
            B256::from(challenge.points.0),
            challenge.index,
        );
        let ours = self.account.as_ref().is_some_and(|account| account.address == challenge.challenger);
        let previous = self.open.get(&id).cloned();
        let unchanged = challenge.status != OPEN && previous.as_ref() == Some(challenge);
        if challenge.status == OPEN || time < challenge.dueAt.saturating_add(SETTLED_FOR) {
            self.open.insert(id, challenge.clone());
        } else {
            self.open.remove(&id);
        }
        if unchanged {
            return;
        }
        let latest = self.outcomes.last_key_value().is_some_and(|(last, _)| *last == id);
        if previous.is_some()
            && let Some(undone) = self.outcomes.remove(&id)
        {
            self.lower_due.remove(&subject_of(
                undone.seq,
                (undone.epoch, undone.postedAt),
                B256::from(undone.points.0),
                undone.index,
            ));
            // Only the latest outcome set the stop, so only its change takes the stop again from the chain.
            if latest {
                self.answered_at = None;
                self.restored = false;
            }
        }
        self.let_go(id);
        // A replay dispute's request for one command challenges no range and publishes none: it is read again as any
        // challenge is, so a reorganisation that puts a range challenge at its id is seen, and taken no further.
        if challenge.command {
            self.challenged.remove(&id);
            return;
        }
        match challenge.status {
            OPEN => {
                self.challenged.insert(id, subject);
                if ours && self.own.is_none() {
                    let (seq, index) = (challenge.seq, challenge.index);
                    let after = id - 1;
                    self.own = Some(Own { seq, index, after, id: Some(id), polls: 0, unsure: None });
                }
            }
            PUBLISHED => {
                self.challenged.insert(id, subject);
                if !self.ranges.holds(challenge.firstSeq, Origin::of(challenge)) {
                    self.unread.insert(id, (challenge.clone(), 0, 0));
                }
            }
            _ => {
                self.challenged.remove(&id);
            }
        }
        if ours && challenge.status != OPEN && challenge.status != 0 {
            self.outcomes.insert(id, challenge.clone());
        }
    }

    /// Drops the read-back queued for challenge `id`, ending its `watch_published_unread` page, if it paged, under the
    /// fields it was raised with.
    fn let_go(&mut self, id: u64) {
        if let Some((challenge, failed, _)) = self.unread.remove(&id)
            && failed >= UNREAD_PAGE
        {
            info!(
                alert_resolved = "watch_published_unread",
                challenge = id,
                seq = challenge.seq,
                "the challenge no longer reads as it was published: its range is not read back"
            );
        }
    }

    /// Reads back each published range not yet kept, counting the polls each fails in and paging once they reach
    /// `UNREAD_PAGE`, after which it is tried at ever longer spaces, and not at all once its posting is settled. A standing
    /// publication whose entry is not its command pages at once and is not read again. A poll spends at most
    /// `READ_BACK_BUDGET` on them, so the checks and challenges go on.
    async fn read_backs(&mut self, chain: &impl AvailabilityChain, at: BlockRef, copy: Option<&CopyView>) {
        let started = tokio::time::Instant::now();
        for id in self.unread.keys().copied().collect::<Vec<_>>() {
            if started.elapsed() >= READ_BACK_BUDGET {
                break;
            }
            let (challenge, failed, next_try) = self.unread[&id].clone();
            if self.polls < next_try {
                continue;
            }
            let read = match failed >= UNREAD_PAGE {
                true => match settled(chain, at, Self::store(chain), challenge.seq).await {
                    Ok(true) => Ok(false),
                    Ok(false) => self.read_back(chain, at, id, &challenge, copy).await.map(|()| true),
                    Err(e) => Err(e),
                },
                false => self.read_back(chain, at, id, &challenge, copy).await.map(|()| true),
            };
            match read {
                Ok(kept) => {
                    self.unread.remove(&id);
                    if failed >= UNREAD_PAGE {
                        let why = if kept { "read back the range" } else { "its checkpoint is settled; not read back" };
                        info!(alert_resolved = "watch_published_unread", challenge = id, seq = challenge.seq, "{why}");
                    }
                }
                Err(e) if e.downcast_ref::<Unparsable>().is_some() => {
                    self.unread.remove(&id);
                    error!(
                        alert = "watch_published_unparsable",
                        challenge = id,
                        seq = challenge.seq,
                        "the range challenge {id} published stands on chain, but holds an entry that is not its command, \
                         so the checkpoint commits to a log that cannot replay: {e:#}"
                    );
                }
                Err(e) => {
                    let failed = failed + 1;
                    let wait = 1u64 << failed.saturating_sub(UNREAD_PAGE).min(6);
                    self.unread.insert(id, (challenge.clone(), failed, self.polls + wait));
                    if failed == UNREAD_PAGE {
                        warn!(
                            alert = "watch_published_unread",
                            challenge = id,
                            seq = challenge.seq,
                            "the range challenge {id} published has not been read back for {UNREAD_PAGE} polls, so the \
                             copy is not yet held to it: {e:#}"
                        );
                    } else {
                        warn!(challenge = id, "reading back the published range failed: {e:#}");
                    }
                }
            }
        }
    }

    /// Reads challenge `id`'s published range back from its publish calls as any provider gives them, keeps it, holds
    /// the copy to it, and pages for each command the copy holds otherwise, a comparison that cannot run now left for
    /// the next poll. A range whose posting the vault no longer holds is not kept: it binds nothing.
    /// Error cases:
    /// - a read fails, no provider's calls hold a standing publication, or the range cannot be kept
    /// - a standing publication holds an entry that is not its command (`Unparsable`)
    async fn read_back(
        &mut self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        id: u64,
        challenge: &Challenge,
        copy: Option<&CopyView>,
    ) -> anyhow::Result<()> {
        let origin = Origin::of(challenge);
        if !standing(chain, at, Self::store(chain), origin).await? {
            info!(
                challenge = id,
                seq = origin.seq,
                "the vault no longer holds the posting challenge {id} published for"
            );
            return Ok(());
        }
        let deadline = self.deadline.context("the deadline is read with the challenges")?;
        let opened = challenge.dueAt.saturating_sub(deadline);
        let answers = chain.published_calls(self.contract, id, (opened, challenge.dueAt, at.number)).await?;
        // Each answer is rebuilt off the poll's task, in time no more than linear in the bounded bytes it holds.
        let asked = challenge.clone();
        let (range, unparsable) = tokio::task::spawn_blocking(move || {
            let mut unparsable = None;
            for calls in &answers {
                match read_back(id, &asked, calls) {
                    Ok(read) => return (Some(read), None),
                    Err(e) if e.downcast_ref::<Unparsable>().is_some() => unparsable = Some(e),
                    Err(_) => {}
                }
            }
            (None, unparsable)
        })
        .await
        .context("rebuilding the publication did not finish")?;
        let range = match (range, unparsable) {
            (Some(range), _) => range,
            (None, Some(unparsable)) => return Err(unparsable),
            (None, None) => anyhow::bail!("no provider gave challenge {id}'s published range"),
        };
        let (kept, dir) = (range.clone(), self.dir.clone());
        tokio::task::spawn_blocking(move || kept.write(&dir)).await.context("keeping the range did not finish")??;
        info!(challenge = id, first = range.first_seq, last = range.last_seq(), "read back a range published on chain");
        self.ranges.add(range.clone());
        match copy {
            Some(copy) => {
                if let Err(e) = self.compare(&range, copy).await {
                    warn!(challenge = id, "comparing the range read back with the copy waits for the next poll: {e:#}");
                    self.unchecked.push(range);
                }
            }
            None => self.unchecked.push(range),
        }
        Ok(())
    }

    /// Pages `watch_published_mismatch` once for each command the copy holds otherwise than `range`.
    /// Error cases:
    /// - the copy cannot be read
    async fn compare(&mut self, range: &Published, copy: &CopyView) -> anyhow::Result<()> {
        let (dir, manifest, first, last) = (copy.dir.clone(), copy.manifest.clone(), range.first_seq, range.last_seq());
        let held = tokio::task::spawn_blocking(move || copy_commands(&dir, &manifest, first, last))
            .await
            .context("reading the copy did not finish")??;
        let id = range.challenge;
        let ranges = Ranges::default();
        ranges.add(range.clone());
        for command in held {
            let seq = command.sequenced.seq;
            if let Some(published) = ranges.at(seq)
                && !crate::log::same_command(&published, &command)
                && self.mismatched.insert(seq, id).is_none()
            {
                error!(
                    alert = "watch_published_mismatch",
                    seq,
                    challenge = id,
                    "the copy holds a command at seq {seq} other than the one challenge {id}'s range published on \
                     chain: the operator's log or the archive served another history"
                );
            }
        }
        Ok(())
    }

    /// Binds the copy to each range kept before the start whose posting the vault holds, to be compared with the copy,
    /// and drops the rest, so a range a strike left behind while the watcher was stopped never binds it.
    /// Error cases:
    /// - a read fails; the ranges not yet read wait for the next poll
    pub(super) async fn admit(&mut self, chain: &impl AvailabilityChain, at: BlockRef) -> anyhow::Result<()> {
        let store = Self::store(chain);
        while let Some(range) = self.unadmitted.pop() {
            match standing(chain, at, store, range.origin).await {
                Ok(true) => {
                    self.ranges.add(range.clone());
                    self.unchecked.push(range);
                }
                Ok(false) => {
                    info!(
                        seq = range.origin.seq,
                        "the vault no longer holds the posting a kept range was published for"
                    );
                    self.doomed.push(range);
                }
                Err(e) => {
                    self.unadmitted.push(range);
                    return Err(e);
                }
            }
        }
        self.remove_doomed().await;
        Ok(())
    }

    /// Removes the files of the dropped ranges but those a range bound again keeps, as when a reorganisation restored a
    /// posting and its range was read back into the same file, keeping each that could not be removed for the next poll.
    pub(super) async fn remove_doomed(&mut self) {
        let ranges = &self.ranges;
        self.doomed.retain(|range| !ranges.holds_file(&range.file_name()));
        if self.doomed.is_empty() {
            return;
        }
        let (doomed, dir) = (self.doomed.clone(), self.dir.clone());
        let removed = tokio::task::spawn_blocking(move || {
            doomed.into_iter().filter_map(|range| range.remove(&dir).err().map(|e| (range, e))).collect::<Vec<_>>()
        })
        .await;
        self.doomed = still_doomed(std::mem::take(&mut self.doomed), removed);
    }

    /// Drops each kept range whose posting the vault no longer holds, its file removed now or at a later poll, and marks
    /// settled those whose posting the vault has kept settled for `SETTLED_FOR`, which no strike can refuse and no later
    /// poll reads again.
    /// Error cases:
    /// - a read fails
    pub(super) async fn retire(
        &mut self,
        chain: &impl AvailabilityChain,
        (at, time): (BlockRef, u64),
    ) -> anyhow::Result<()> {
        let origins: Vec<Origin> =
            self.ranges.origins().into_iter().filter(|origin| !self.settled.contains(origin)).collect();
        if origins.is_empty() {
            self.remove_doomed().await;
            return Ok(());
        }
        let store = Self::store(chain);
        let latest = view(chain, at, store, latestPastWindowCall {}).await?;
        for origin in origins {
            if !standing(chain, at, store, origin).await? {
                self.settling.remove(&origin);
                self.doomed.extend(self.ranges.retire(origin));
                warn!(
                    seq = origin.seq,
                    "the vault no longer holds the checkpoint at seq {} a range was published for: the copy is no \
                     longer held to that range",
                    origin.seq
                );
            } else if latest.found && latest.seq >= origin.seq {
                let since = *self.settling.entry(origin).or_insert(time);
                if time >= since + SETTLED_FOR {
                    self.settling.remove(&origin);
                    self.settled.insert(origin);
                }
            } else {
                self.settling.remove(&origin);
            }
        }
        self.remove_doomed().await;
        Ok(())
    }
}

/// Whether the vault had settled its checkpoint at `seq` by `at`.
/// Error cases:
/// - no quorum
async fn settled(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    store: alloy::primitives::Address,
    seq: u64,
) -> anyhow::Result<bool> {
    let latest = view(chain, at, store, latestPastWindowCall {}).await?;
    Ok(latest.found && latest.seq >= seq)
}

/// Whether the vault's store `store` holds `origin`'s checkpoint as posted, at `at`.
/// Error cases:
/// - no quorum
pub(super) async fn standing(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    store: alloy::primitives::Address,
    origin: Origin,
) -> anyhow::Result<bool> {
    let record = view(chain, at, store, checkpointAtCall { seq: origin.seq }).await?;
    Ok(!record.signer.is_zero() && record.postedAt == origin.posted_at && record.points.0 == origin.points.0)
}

/// The dropped ranges whose files are still to remove after the removal of `queued`: each whose removal failed, or every
/// one when the removal did not finish. A file already gone is no failure when it is tried again.
pub(super) fn still_doomed(
    queued: Vec<Published>,
    removed: Result<Vec<(Published, anyhow::Error)>, tokio::task::JoinError>,
) -> Vec<Published> {
    match removed {
        Ok(failed) => failed
            .into_iter()
            .map(|(range, e)| {
                warn!(
                    seq = range.origin.seq,
                    "removing a dropped range's file failed; tried again at the next poll: {e:#}"
                );
                range
            })
            .collect(),
        Err(e) => {
            warn!("removing the dropped ranges' files did not finish; tried again at the next poll: {e}");
            queued
        }
    }
}
