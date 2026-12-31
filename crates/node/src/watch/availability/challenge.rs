//! The watcher's own challenges: one at a time, of the first range the copy lacks of a posting due one, opened at the
//! nonce the custody providers vote and counted as opened only once a voted read shows it open; a refusal by the chain
//! that no open or published range explains pages Warning `watch_challenge_refused`. Nothing is challenged until every
//! challenge opened so far has been read, so a restart knows the watcher's own and the stop an answer set.

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use tracing::{debug, info, warn};

use super::{
    ANSWERED, LAND_WAIT, Own, PUBLISHED, Posting, Watch, allowanceCall, approveCall, balanceOfCall, bondOfCall,
    closeCall, escrowCall, openChallengeCall, publishedCall, strikeCall, subject_of, usdcCall, view,
};
use crate::availability::chain::{Challenge, OPEN, challengeCall, challengeCountCall, challengeOfCall};
use crate::checkpoints::store::{challengeWindowCall, checkpointAtCall, parentOfCall};
use crate::custody::BlockRef;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::availability::{CopyView, Failed};

/// The polls a sent challenge may go unseen before the watcher counts it as not having taken effect.
const CONFIRM_POLLS: u32 = 3;

impl Watch {
    /// Challenges the first range the copy lacks of the first posting due a challenge, unless one of the watcher's own
    /// is not yet over, or one was answered and the copy has not moved since.
    /// Error cases:
    /// - a read, the copy's walk or a send fails
    pub(super) async fn challenge(
        &mut self,
        chain: &impl AvailabilityChain,
        (at, time): (BlockRef, u64),
        postings: &[Posting],
        copy: Option<&CopyView>,
    ) -> anyhow::Result<()> {
        let Some(copy) = copy else { return Ok(()) };
        let store = Self::store(chain);
        let window = match self.window {
            Some(window) => window,
            None => *self.window.insert(view(chain, at, store, challengeWindowCall {}).await?),
        };
        let head = copy.head;
        // Only a posting whose commands the copy has stopped receiving counts: one it is still catching up on does not.
        let short = postings.iter().any(|p| p.missing && head.is_none_or(|head| head < p.seq));
        if !short {
            self.short_since = None;
            return Ok(());
        }
        let since = *self.short_since.get_or_insert(time);
        if !self.caught_up || self.own.is_some() || self.pending() {
            return Ok(());
        }
        if !self.restored {
            self.restore(chain, at, copy).await?;
            self.restored = true;
        }
        match self.answered_at {
            Some(answered) if answered == head => return Ok(()),
            _ => self.answered_at = None,
        }
        for posting in postings {
            if !posting.missing || head.is_some_and(|head| head >= posting.seq) {
                continue;
            }
            if self.ranges.hold(head.map_or(0, |head| head + 1), posting.seq) {
                continue;
            }
            let record = view(chain, at, store, checkpointAtCall { seq: posting.seq }).await?;
            if record.signer.is_zero() || record.root.0 != posting.root.0 {
                // Struck, or posted again: no longer the posting the scan saw.
                continue;
            }
            let due = record.postedAt.max(since) + self.grace.as_secs();
            if time < due || time >= record.postedAt + window {
                continue;
            }
            let points = B256::from(record.points.0);
            let stamp = (record.epoch, record.postedAt);
            let (index, unsure) = self.count(chain, at, posting.seq, copy).await?;
            // An uncertain index names the range after the one the copy is in; once that challenge is answered, the range
            // before it is challenged too.
            let lower = unsure && index > 0 && self.lower_due.contains(&subject_of(posting.seq, stamp, points, index));
            let (index, unsure) = if lower { (index - 1, false) } else { (index, unsure) };
            if self.is_challenged(&subject_of(posting.seq, stamp, points, index)) {
                continue;
            }
            // An index counted one past where the copy ends lands on the last range when that is the one before it:
            // while that one is open or published, such a challenge would be lost at once.
            if unsure && index > 0 && self.is_challenged(&subject_of(posting.seq, stamp, points, index - 1)) {
                continue;
            }
            return self.open_challenge(chain, at, (posting.seq, stamp, points), (index, unsure)).await;
        }
        Ok(())
    }

    /// The range the copy lacks of the checkpoint at `seq`, counted from the parent the store records
    /// (`range::first_missing`), and whether the count was uncertain.
    /// Error cases:
    /// - a read or the copy's walk fails
    async fn count(
        &self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        seq: u64,
        copy: &CopyView,
    ) -> anyhow::Result<(u32, bool)> {
        let Some(head) = copy.head else { return Ok((0, false)) };
        let parent = view(chain, at, Self::store(chain), parentOfCall { seq }).await?;
        let parent = parent.hasParent.then_some(parent.parentSeq);
        let (dir, manifest) = (copy.dir.clone(), copy.manifest.clone());
        tokio::task::spawn_blocking(move || crate::availability::range::first_missing(&dir, &manifest, parent, head))
            .await
            .context("walking the copy did not finish")?
    }

    /// After a start: the watcher's latest challenge, if answered, is taken as `answered` takes an answer, as it was
    /// before the start.
    /// Error cases:
    /// - a read or the copy's walk fails
    async fn restore(&mut self, chain: &impl AvailabilityChain, at: BlockRef, copy: &CopyView) -> anyhow::Result<()> {
        let Some(last) = self.outcomes.last_key_value().map(|(_, last)| last.clone()) else { return Ok(()) };
        if !matches!(last.status, PUBLISHED | ANSWERED) {
            return Ok(());
        }
        self.answered(chain, at, &last, None, copy).await
    }

    /// Takes the answer to the watcher's challenge `last`, of the range `asked` names with whether its index was
    /// uncertain, or, not known as after a start, counted again from the copy: nothing while the copy holds the range
    /// it answered; the range before it next for an uncertain challenge that `follows_lower`; and otherwise a stop on
    /// new challenges until the copy moves.
    /// Error cases:
    /// - a read or the copy's walk fails
    async fn answered(
        &mut self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        last: &Challenge,
        asked: Option<(u32, bool)>,
        copy: &CopyView,
    ) -> anyhow::Result<()> {
        let head = copy.head;
        let reach = if last.bounded { last.endSeq } else { last.seq };
        if head.is_some_and(|head| head >= reach) {
            return Ok(());
        }
        let (index, unsure) = match asked {
            Some(asked) => asked,
            None => match view(chain, at, Self::store(chain), checkpointAtCall { seq: last.seq }).await? {
                record if record.signer.is_zero() => (last.index, false),
                _ => self.count(chain, at, last.seq, copy).await?,
            },
        };
        if unsure && follows_lower(last, index, head) {
            info!(
                seq = last.seq,
                index, "the watcher's uncertain challenge was answered: it challenges the range before it"
            );
            self.lower_due.insert(subject_of(last.seq, (last.epoch, last.postedAt), B256::from(last.points.0), index));
        } else {
            info!(
                seq = last.seq,
                index, "the watcher's challenge was answered: it challenges again once its copy moves"
            );
            self.answered_at = Some(head);
        }
        Ok(())
    }

    /// Approves the bond in force unless the allowance covers it, and opens a challenge of the range `index` of
    /// checkpoint `seq`, posted with points root `points`, its index uncertain when `unsure`, unless the chain would
    /// refuse it: a range open or published already is taken as challenged, and any other refusal pages.
    /// Error cases:
    /// - a read or a send fails, or a transaction does not land
    async fn open_challenge(
        &mut self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        (seq, stamp, points): (u64, (u64, u64), B256),
        (index, unsure): (u32, bool),
    ) -> anyhow::Result<()> {
        let account = self.sender.as_ref().expect("a challenge needs the challenger").account.address;
        let subject = subject_of(seq, stamp, points, index);
        let escrow = view(chain, at, self.contract, escrowCall {}).await?;
        let usdc = view(chain, at, self.contract, usdcCall {}).await?;
        let bond = view(chain, at, escrow, bondOfCall { kind: 0 }).await?;
        let allowance = view(chain, at, usdc, allowanceCall { owner: account, spender: self.contract }).await?;
        let after = u64::try_from(view(chain, at, self.contract, challengeCountCall {}).await?)
            .context("a challenge count past u64")?;
        let mut sent = 0;
        if allowance < bond {
            let approval = approveCall { spender: self.contract, amount: bond }.abi_encode();
            self.call(chain, (at, sent), usdc, approval.into()).await.context("approving the bond")?;
            sent += 1;
        }
        // The challenge sets `maxBond` to the bond read at the agreed block. The contract rejects the challenge when the
        // bond rises above that maximum before the transaction lands.
        let call: Bytes = challengeCall { seq, index, maxBond: bond }.abi_encode().into();
        if chain.estimate(account, self.contract, call.clone()).await?.is_none() {
            let open = view(chain, at, self.contract, openChallengeCall { subject }).await?;
            let published = view(chain, at, self.contract, publishedCall { subject }).await?;
            if open != U256::ZERO || published {
                info!(seq, index, "the range is open or published already");
            } else if !self.refused.contains(&(subject, bond)) {
                let balance = view(chain, at, usdc, balanceOfCall { account }).await?;
                self.refused.insert((subject, bond));
                warn!(
                    alert = "watch_challenge_refused",
                    seq,
                    index,
                    %bond,
                    %balance,
                    "the chain refuses the watcher's challenge of range {index} of the checkpoint at seq {seq}, which \
                     no open or published challenge explains: the challenger holds {balance} USDC base units for a \
                     bond of {bond}"
                );
            }
            return Ok(());
        }
        // Followed from the send on, whatever its receipt says: voted reads decide whether it took effect.
        self.own = Some(Own { seq, index, after, id: None, polls: 0, unsure: Some(unsure) });
        self.call(chain, (at, sent), self.contract, call).await.context("opening the challenge")?;
        Ok(())
    }

    /// Follows the watcher's own challenge through voted reads: found among the challenges opened since it was sent and
    /// paged once it shows; while open, closed once the vault no longer holds its checkpoint as challenged and struck
    /// once its deadline passes; and over once it is not open, its answer taken by `answered` once there is a copy to
    /// hold it to, which no start's `restore` takes again. One no read shows after `CONFIRM_POLLS` polls did not take
    /// effect, and a record at its id that a reorganisation made another's is not followed: the watcher's own, if still
    /// on chain, is found again as the reads come to it.
    /// Error cases:
    /// - a read fails
    pub(super) async fn follow_own(
        &mut self,
        chain: &impl AvailabilityChain,
        (at, time): (BlockRef, u64),
        copy: Option<&CopyView>,
    ) -> anyhow::Result<()> {
        let Some(own) = self.own.clone() else { return Ok(()) };
        let account = self.sender.as_ref().expect("an own challenge needs the challenger").account.address;
        let Some(id) = own.id else {
            let count = u64::try_from(view(chain, at, self.contract, challengeCountCall {}).await?)
                .context("a challenge count past u64")?;
            let mut found = None;
            for id in own.after + 1..=count {
                let challenge = view(chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
                if challenge.challenger == account && challenge.seq == own.seq {
                    found = Some(id);
                    break;
                }
            }
            let Some(id) = found else {
                // A challenge whose transaction may still be pending can still land, so the polls do not count.
                if self.pending() {
                    return Ok(());
                }
                if own.polls + 1 >= CONFIRM_POLLS {
                    warn!(seq = own.seq, index = own.index, "the watcher's challenge did not take effect");
                    self.own = None;
                } else if let Some(own) = &mut self.own {
                    own.polls += 1;
                }
                return Ok(());
            };
            let (seq, index) = (own.seq, own.index);
            warn!(
                alert = "watch_range_challenged",
                seq,
                index,
                challenge = id,
                "the watcher challenged range {index} of the checkpoint at seq {seq}, whose commands neither the operator \
                 nor the archive served"
            );
            if let Some(own) = &mut self.own {
                own.id = Some(id);
            }
            return Ok(());
        };
        let challenge = view(chain, at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
        if challenge.challenger != account || challenge.seq != own.seq {
            info!(challenge = id, "the challenge at the watcher's id is no longer its own");
            self.own = None;
            return Ok(());
        }
        if challenge.status == OPEN {
            if time >= challenge.dueAt {
                let call = strikeCall { id: U256::from(id) }.abi_encode().into();
                self.end_own(chain, at, id, call, "struck the watcher's challenge, unanswered at its deadline").await?;
            } else {
                let record = view(chain, at, Self::store(chain), checkpointAtCall { seq: challenge.seq }).await?;
                let standing = !record.signer.is_zero()
                    && record.epoch == challenge.epoch
                    && record.postedAt == challenge.postedAt
                    && record.points == challenge.points;
                if !standing {
                    let call = closeCall { id: U256::from(id) }.abi_encode().into();
                    let done = "closed the watcher's challenge, whose checkpoint another dispute struck";
                    self.end_own(chain, at, id, call, done).await?;
                }
            }
            return Ok(());
        }
        if matches!(challenge.status, PUBLISHED | ANSWERED) {
            let Some(copy) = copy else { return Ok(()) };
            let asked = own.unsure.map(|unsure| (own.index, unsure));
            self.answered(chain, at, &challenge, asked, copy).await?;
            self.restored = true;
        }
        self.own = None;
        Ok(())
    }

    /// Sends `call`, a strike or a close of the watcher's own challenge `id`, unless most providers find the chain
    /// would refuse it, as once another has struck or closed it, logging `done` once it lands; its status, read at the
    /// next poll, shows the outcome.
    /// Error cases:
    /// - an estimate or the send fails, or it does not land
    async fn end_own(
        &mut self,
        chain: &impl AvailabilityChain,
        at: BlockRef,
        id: u64,
        call: Bytes,
        done: &str,
    ) -> anyhow::Result<()> {
        let account = self.sender.as_ref().expect("an own challenge needs the challenger").account.address;
        if self.pending() {
            debug!(challenge = id, "ending the watcher's challenge waits for a transaction that may still be pending");
            return Ok(());
        }
        if chain.estimate(account, self.contract, call.clone()).await?.is_none() {
            info!(challenge = id, "the chain refuses to end the watcher's challenge, as for one ended already");
            return Ok(());
        }
        self.call(chain, (at, 0), self.contract, call).await.context("ending the challenge")?;
        info!(challenge = id, "{done}");
        Ok(())
    }

    /// Returns whether a transaction that the challenger signed may still be pending (`Sender::pending`). While such a
    /// transaction is stored, the challenger signs nothing new.
    fn pending(&self) -> bool {
        self.sender.as_ref().is_some_and(|sender| sender.pending().is_some())
    }

    /// Calls `to` with `input` from the challenger's account through its stored transactions (`Sender::call`), at the
    /// nonce voted at the agreed block `at` plus `earlier`, and waits up to `LAND_WAIT` for it to land.
    /// Error cases:
    /// - as `Sender::call`'s
    async fn call(
        &mut self,
        chain: &impl AvailabilityChain,
        at: (BlockRef, u64),
        to: Address,
        input: Bytes,
    ) -> anyhow::Result<()> {
        let sender = self.sender.as_mut().context("a call needs the challenger")?;
        sender.call(chain, at, to, input, LAND_WAIT).await.map(|_| ()).map_err(Failed::into_error)
    }
}

/// Whether `answered`, the watcher's uncertain challenge of range `index` as last read, is followed by the range before
/// it: only a range the contract published at the index asked, not one it moved there or answered at once, and one
/// that starts past the copy's head `head`, so the range before it holds commands the copy lacks.
fn follows_lower(answered: &Challenge, index: u32, head: Option<u64>) -> bool {
    answered.status == PUBLISHED
        && answered.bounded
        && answered.index == index
        && head.is_some_and(|head| answered.firstSeq > head + 1)
}
