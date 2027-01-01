//! The watcher's reads of the game's challenges, and the challenges and defences it opens from them.

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use tracing::{error, info, warn};

use super::{Disputes, Known, Pinned, Posting, READS_PER_POLL, Signed};
use crate::checkpoints::store::{checkpointAtCall, payableFromCall};
use crate::custody::{BlockRef, WatchReader};
use crate::dispute::alerts::in_lost_reach;
use crate::dispute::chain::{Reads, Sends, WHENEVER, bond_of};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    ChallengeState, GameClaim, OPEN, SLOTS, allowanceCall, approveCall, challengeCall, challengeCountCall,
    challengeOfCall, checkpointRootsCall, defendCall, gameAtCall, genesisRootCall, kind, parentOfCall,
};
use crate::dispute::cursor::settled;
use crate::watch::availability::chain::AvailabilityChain;

/// The game at `contract`'s challenge count at `block`.
/// Error cases:
/// - no quorum, or the return does not decode
pub(super) async fn count_at(reader: &WatchReader, block: BlockRef, contract: Address) -> anyhow::Result<u64> {
    let data = Bytes::from(challengeCountCall {}.abi_encode());
    let out = AvailabilityChain::view(reader, block, "replay_dispute", contract, data).await?;
    let count = challengeCountCall::abi_decode_returns(&out).context("decoding a challenge count")?;
    u64::try_from(count).context("a challenge count past u64")
}

/// Whether challenge `id` of the game at `contract` has ended at the final block `finalized`, so no reorganisation can
/// undo its end: none while there is no final block, or the final block holds it open or not at all.
pub(super) async fn ended_at(
    reader: &WatchReader,
    finalized: Option<BlockRef>,
    (contract, id): (Address, u64),
) -> bool {
    let Some(block) = finalized else { return false };
    let data = Bytes::from(challengeOfCall { id: U256::from(id) }.abi_encode());
    let Ok(out) = AvailabilityChain::view(reader, block, "replay_dispute", contract, data).await else { return false };
    challengeOfCall::abi_decode_returns(&out).is_ok_and(|challenge| ended(challenge.status))
}

/// Whether a challenge of status `status` has ended: struck, lost, inconclusive or closed; not open, nor none at all.
pub(super) fn ended(status: u8) -> bool {
    status > OPEN
}

impl Disputes {
    /// Reads each challenge due (`crate::dispute::cursor`), the final block holding `final_count`, each counted read
    /// only once handled, so a failure reads it again at the next poll: one of this account's is played and its posting
    /// kept as challenged, one it defends a game of is played, as after a restart, one of either that ended within
    /// `LOST_REACH` of its opening is played once, so a game lost while the watcher was down is reported, and with
    /// `defend` one of a checkpoint the copy reaches is defended. A read contradicting what the watcher sent is taken
    /// once it is at or past the block the send landed in. Whether it has read every challenge there is.
    pub(super) async fn read_new(
        &mut self,
        reads: &Pinned<'_>,
        sends: &Signed<'_>,
        claims: &LogClaims,
        final_count: u64,
    ) -> anyhow::Result<bool> {
        let count: U256 = reads.view(self.contract, challengeCountCall {}).await?;
        let count = u64::try_from(count).context("a challenge count past u64")?;
        for id in self.cursor.gone(count) {
            self.challenged.retain(|_, known| *known != Known::Read(id));
            self.games.forget(id);
        }
        let move_time = self.deployment.map_or(0, |deployment| deployment.move_time);
        for id in self.cursor.due(count, READS_PER_POLL) {
            let challenge = reads.view(self.contract, challengeOfCall { id: U256::from(id) }).await?;
            let own = challenge.challenger == self.account.address;
            let posting = (challenge.seq, challenge.epoch, challenge.postedAt);
            // A reorganisation may have put another challenge at this id.
            self.challenged.retain(|held, known| *known != Known::Read(id) || (own && *held == posting));
            if own {
                self.found_own(posting, id, challenge.root);
            }
            let mut retry = false;
            if challenge.status == OPEN {
                let shown = own || self.defends(reads, id).await?;
                match self.games.mine.get(&id).copied() {
                    _ if shown => {
                        self.games.mine.insert(id, None);
                    }
                    Some(Some(landed)) if reads.number() < landed => {}
                    Some(_) => {
                        warn!(challenge = id, "a reorganisation took the watcher's defence");
                        self.games.forget(id);
                    }
                    None => {}
                }
                let in_time = defends_in_time(reads.time(), (challenge.openedAt, move_time));
                // One challenge's failed defence is its own: the poll reads, plays and challenges on.
                if self.defend
                    && !self.games.mine.contains_key(&id)
                    && in_time
                    && let Err(e) = self.defend_in(reads, sends, claims, (id, &challenge)).await
                {
                    warn!(challenge = id, "the defence was not opened, and is tried again at the next poll: {e:#}");
                    retry = true;
                }
            } else if !self.games.mine.contains_key(&id)
                && in_lost_reach(challenge.openedAt, reads.time())
                && (own || self.defends(reads, id).await?)
            {
                // A game of the watcher's that ended while it was down is reported by the play before it is let go.
                self.games.mine.insert(id, None);
            }
            let first_move = (challenge.openedAt, move_time);
            self.cursor.read(id, read_settles(settled(id, final_count, first_move, reads.time()), retry));
        }
        Ok(self.cursor.caught_up(count))
    }

    /// Whether this account defends a game of challenge `id`.
    /// Error cases:
    /// - a read fails
    async fn defends(&self, reads: &Pinned<'_>, id: u64) -> anyhow::Result<bool> {
        for slot in 0..SLOTS {
            let state = reads.view(self.contract, gameAtCall { game: U256::from(id * SLOTS + slot) }).await?;
            if state.head.defender == self.account.address {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Considers the posting the vault holds at `seq`, which the judge found posted with `root` the copy does not reach:
    /// challenges it once it is known to need it.
    /// Error cases:
    /// - a read fails, or as `challenge`
    pub(super) async fn consider(
        &mut self,
        reads: &Pinned<'_>,
        sends: &Signed<'_>,
        claims: &LogClaims,
        (seq, root): (u64, B256),
    ) -> anyhow::Result<()> {
        let store =
            crate::checkpoints::store::address(engine_core::types::AccountId(reads.reader.vault().into_array()));
        let record = reads.view(store, checkpointAtCall { seq }).await?;
        let posting = (seq, record.epoch, record.postedAt);
        // A failed challenge of a posting the store no longer holds at `seq` needs nothing more.
        let gone: Vec<Posting> = self
            .challenge_failed
            .iter()
            .copied()
            .filter(|failed| failed.0 == seq && (record.signer.is_zero() || *failed != posting))
            .collect();
        for failed in gone {
            self.end_challenge_failed(failed, "the posting is no longer the store's");
        }
        if record.signer.is_zero() || record.root != root {
            // The judge's view of the posting is behind the vault's; the next poll judges the one it holds.
            return Ok(());
        }
        match due(self.challenged.get(&posting).copied(), reads.number()) {
            Due::No => return Ok(()),
            Due::Again => {
                warn!(seq, "a reorganisation took the watcher's challenge: it challenges the checkpoint again");
                self.challenged.remove(&posting);
            }
            Due::Yes => {}
        }
        if U256::from(reads.time()) >= reads.view(store, payableFromCall { seq }).await? {
            error!(seq, "the challenge window of a checkpoint the replay does not reach passed unchallenged");
            self.end_challenge_failed(posting, "the checkpoint's challenge window passed");
            self.challenged.insert(posting, Known::Done);
            return Ok(());
        }
        // A challenge that fails pages Warning `watch_replay_challenge_failed` once, until the posting is challenged,
        // needs no challenge or its window passes.
        match self.challenge(reads, sends, claims, (seq, root), posting).await {
            Ok(Some(known)) => {
                self.end_challenge_failed(posting, "the challenge landed, or the copy reaches the root after all");
                self.challenged.insert(posting, known);
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(e) => {
                if self.challenge_failed.insert(posting) {
                    warn!(
                        alert = "watch_replay_challenge_failed",
                        seq,
                        "the watcher could not challenge a checkpoint its replay does not reach, and tries again at \
                         each poll inside its window: {e:#}"
                    );
                }
                Err(e)
            }
        }
    }

    /// Records `posting` challenged by this account's challenge `id`, of the posted root `root`. A challenge whose send
    /// this process took as failed, as one that landed past its wait, stands: it pages Critical `watch_replay_challenged`
    /// as a landed one does, and ends the posting's Warning `watch_replay_challenge_failed`.
    pub(super) fn found_own(&mut self, posting: Posting, id: u64, root: B256) {
        if self.challenge_failed.contains(&posting) {
            error!(alert = "watch_replay_challenged", seq = posting.0, posted_root = %root, "challenged a checkpoint the replay does not reach");
            self.end_challenge_failed(posting, "the challenge landed after all");
        }
        self.challenged.insert(posting, Known::Read(id));
    }

    /// Ends Warning `watch_replay_challenge_failed` for each posting whose seq the judge no longer finds differing from
    /// the copy, `differs` being every seq it does: the posting was struck, posted again, or taken by a reorganisation.
    pub(super) fn end_failures_not_in(&mut self, differs: &[(u64, B256)]) {
        let gone: Vec<Posting> = self
            .challenge_failed
            .iter()
            .copied()
            .filter(|failed| differs.iter().all(|(seq, _)| *seq != failed.0))
            .collect();
        for failed in gone {
            self.end_challenge_failed(failed, "the posting no longer differs from the copy");
        }
    }

    /// Ends `posting`'s Warning `watch_replay_challenge_failed`, if raised, as `why` says.
    fn end_challenge_failed(&mut self, posting: Posting, why: &str) {
        if self.challenge_failed.remove(&posting) {
            info!(alert_resolved = "watch_replay_challenge_failed", seq = posting.0, "{why}");
        }
    }

    /// Challenges `posting`, at `seq` with `root`, with the claim the copy reaches after its commands, approving the
    /// game for the bond first, once the copy stands at the game's origin there, the parent's root and prefix: from any
    /// other start the watcher could not play the game it opened. What is then known of the posting: challenged, landing
    /// in a block, or reached by the copy after all; none while it waits for the parent's challenge.
    /// Error cases:
    /// - a read fails, the copy cannot replay to the checkpoint, or the challenge is not opened: each is tried again at
    ///   the next poll
    async fn challenge(
        &mut self,
        reads: &Pinned<'_>,
        sends: &Signed<'_>,
        claims: &LogClaims,
        (seq, root): (u64, B256),
        posting: Posting,
    ) -> anyhow::Result<Option<Known>> {
        let (start, origin) = self.origin(reads, seq).await?;
        let at = claims.blocking(move |log| log.command_claims(&[start, seq + 1])).await?;
        let claim = match challenge_from((GameClaim::from(at[0]), at[1]), (origin, root)) {
            Challenge::Reached => return Ok(Some(Known::Done)),
            Challenge::Wait => {
                if self.waiting.insert(posting) {
                    info!(
                        seq,
                        "the copy does not stand at the checkpoint's parent: its challenge waits for the parent's"
                    );
                }
                return Ok(None);
            }
            Challenge::Open(claim) => claim,
        };
        self.waiting.remove(&posting);
        self.approve(reads, sends).await?;
        match send_challenge((reads, sends), self.contract, posting, claim).await {
            Ok(landed) => {
                // The next poll's read of the challenges finds it as this account's.
                error!(alert = "watch_replay_challenged", seq, posted_root = %root, "challenged a checkpoint the replay does not reach");
                Ok(Some(Known::Landed(landed)))
            }
            Err(e) => Err(e.context("the challenge was not opened")),
        }
    }

    /// Where a challenge of checkpoint `seq` starts and the claim the game takes as agreed there: after its parent, at
    /// the parent's root and prefix, or with none at the game's genesis root and the zero prefix.
    /// Error cases:
    /// - a read fails
    async fn origin(&self, reads: &Pinned<'_>, seq: u64) -> anyhow::Result<(u64, GameClaim)> {
        let store =
            crate::checkpoints::store::address(engine_core::types::AccountId(reads.reader.vault().into_array()));
        let parent = reads.view(store, parentOfCall { seq }).await?;
        if !parent.hasParent {
            let root = reads.view(self.contract, genesisRootCall {}).await?;
            return Ok((0, GameClaim { root, second: B256::ZERO }));
        }
        let root = reads.view(store, checkpointRootsCall { seq: parent.parentSeq }).await?;
        Ok((parent.parentSeq + 1, GameClaim { root, second: parent.parentPrefix }))
    }

    /// Defends challenge `id` in an open slot when the copy stands at the challenge's origin and reaches the
    /// checkpoint's root and prefix, every claim a defence posts and stands by. Nothing is tried once every open slot
    /// is taken.
    /// Error cases:
    /// - the copy cannot replay to the checkpoint, a read fails, or the defence fails or is refused, as for an account
    ///   short of the bond: each is tried again while the defence can open
    pub(super) async fn defend_in(
        &mut self,
        reads: &Pinned<'_>,
        sends: &Signed<'_>,
        claims: &LogClaims,
        (id, challenge): (u64, &ChallengeState),
    ) -> anyhow::Result<()> {
        if open_slots_taken(challenge.defences) {
            return Ok(());
        }
        let (seq, start) = (challenge.seq, challenge.start);
        let at = claims.blocking(move |log| log.command_claims(&[start, seq + 1])).await?;
        if !stands_by(at.iter().copied().map(GameClaim::from), challenge) {
            return Ok(());
        }
        self.approve(reads, sends).await?;
        match send_defence((reads, sends), self.contract, id, challenge).await {
            Ok(landed) => {
                self.games.mine.insert(id, Some(landed));
                info!(challenge = id, seq, "defending a checkpoint the replay reaches");
            }
            Err(e) => return Err(e.context("opening a defence")),
        }
        Ok(())
    }

    /// Approves the game for every bond, once.
    async fn approve(&self, reads: &Pinned<'_>, sends: &Signed<'_>) -> anyhow::Result<()> {
        let usdc = reads.view(reads.reader.vault(), crate::watch::availability::usdcCall {}).await?;
        let allowance = reads.view(usdc, allowanceCall { owner: self.account.address, spender: self.contract }).await?;
        if allowance < U256::from(u128::MAX) {
            let approve = approveCall { spender: self.contract, amount: U256::MAX };
            sends.send(usdc, approve.abi_encode(), WHENEVER).await.context("approving the game for bonds")?;
        }
        Ok(())
    }
}

/// Sends the challenge of `posting` with `claim` to the game `contract`, returning the block it landed in. The call
/// carries the posting's seq, signer epoch and posting time. The game rejects it unless the checkpoint store still
/// holds that posting at that seq. Its `maxBond` is the replay bond read through `reads`, so the game also rejects it
/// when the bond rises before the call lands.
/// Error cases:
/// - a read or the send fails
async fn send_challenge(
    (reads, sends): (&impl Reads, &impl Sends),
    contract: Address,
    (seq, epoch, posted_at): Posting,
    claim: GameClaim,
) -> anyhow::Result<u64> {
    let bond = bond_of(reads, contract, kind::REPLAY).await?;
    let call = challengeCall { seq, epoch, postedAt: posted_at, claim, maxBond: bond };
    sends.send(contract, call.abi_encode(), WHENEVER).await
}

/// Sends the opening of a defence of challenge `id` to the game `contract`, returning the block it landed in.
/// `challenge` is the challenge's state, as the watcher read it. The call carries the seq, signer epoch and posting
/// time of the posting that the challenge disputes. The game rejects the call when a reorganisation puts a challenge of
/// another posting at `id`. Its `maxBond` is the replay bond read through `reads`, so the game also rejects the call
/// when the bond rises before it lands.
/// Error cases:
/// - a read or the send fails
async fn send_defence(
    (reads, sends): (&impl Reads, &impl Sends),
    contract: Address,
    id: u64,
    challenge: &ChallengeState,
) -> anyhow::Result<u64> {
    let bond = bond_of(reads, contract, kind::REPLAY).await?;
    let (seq, epoch, posted_at) = (challenge.seq, challenge.epoch, challenge.postedAt);
    let call = defendCall { id: U256::from(id), seq, epoch, postedAt: posted_at, maxBond: bond };
    sends.send(contract, call.abi_encode(), WHENEVER).await
}

/// Whether a posting the watcher knows as `known` needs a challenge at a read of block `number`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Due {
    /// Challenge it.
    Yes,
    /// Its challenge landed in a block this read reaches, yet no read found it: a reorganisation took it. Challenge it
    /// again.
    Again,
    /// Nothing: challenged, done with, or its challenge landed past this read.
    No,
}

/// Whether a posting the watcher knows as `known` needs a challenge at a read of block `number`.
pub(super) fn due(known: Option<Known>, number: u64) -> Due {
    match known {
        None => Due::Yes,
        Some(Known::Landed(landed)) if number >= landed => Due::Again,
        Some(_) => Due::No,
    }
}

/// What the watcher does with a posting of root `root` its copy does not reach, from the claims its copy reaches at the
/// game's start and after the checkpoint's commands, `(from, claim)`, and the game's origin there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Challenge {
    /// The copy reaches the root after all: nothing to challenge.
    Reached,
    /// The copy does not stand at the origin, which the game takes as agreed: it could not play the game it opened.
    Wait,
    /// Challenge it with this claim.
    Open(GameClaim),
}

/// What the watcher does with a posting of root `root`, from the claims its copy reaches, as `Challenge` says.
pub(super) fn challenge_from(
    (from, claim): (GameClaim, crate::dispute::claims::CommandClaim),
    (origin, root): (GameClaim, B256),
) -> Challenge {
    if claim.root == root {
        Challenge::Reached
    } else if from != origin {
        Challenge::Wait
    } else {
        Challenge::Open(GameClaim::from(claim))
    }
}

/// Whether a challenge whose defence a reorganisation took is kept to open again, given this poll's `attempt`: only
/// after one that failed. One that opened, one the watcher no longer makes (its copy does not stand by the checkpoint,
/// every open slot is taken) and none made (the challenge ended, or its time to open passed) let it go.
pub(super) fn keeps_reopening(attempt: Option<&anyhow::Result<()>>) -> bool {
    matches!(attempt, Some(Err(_)))
}

/// Whether every open defence slot of a challenge whose slots are `defences`, a bit a slot with the reserved one first,
/// is taken: `ReplayDisputeState.SLOTS` slots.
pub(super) fn open_slots_taken(defences: u8) -> bool {
    let open = ((1u8 << SLOTS) - 1) & !1;
    defences & open == open
}

/// Whether a challenge read is settled, `settled` by finality or its first move, when the watcher's defence of it
/// `failed` at this read: one whose defence failed is read again while it can still be defended, final or not, so the
/// next poll tries again.
pub(super) fn read_settles(settled: bool, failed: bool) -> bool {
    settled && !failed
}

/// Whether a defence opened at a block of time `now` leaves at least half the first move of a challenge opened at
/// `opened_at` under moves of `move_time`, the time the watcher leaves itself to compute its first move.
pub(super) fn defends_in_time(now: u64, (opened_at, move_time): (u64, u64)) -> bool {
    now < opened_at.saturating_add(move_time / 2)
}

/// Whether the claims a copy reaches at challenge `challenge`'s start and after its checkpoint's commands are the
/// claims a defence of it stands by: the origin the game takes as agreed, and the checkpoint's root and prefix.
pub(super) fn stands_by(mut claims: impl Iterator<Item = GameClaim>, challenge: &ChallengeState) -> bool {
    let checkpoint = GameClaim { root: challenge.root, second: challenge.prefix };
    claims.next().as_ref() == Some(&challenge.origin) && claims.next().as_ref() == Some(&checkpoint)
}

#[cfg(test)]
pub(in crate::watch::dispute) mod tests;
