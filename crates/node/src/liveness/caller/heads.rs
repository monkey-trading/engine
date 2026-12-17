//! What a member's liveness caller checks of the heads on chain (#1601). `LogHeads` takes an ordinary head on its ECDSA
//! half, so before the caller records the chain's head as one its copy has seen, which its status reports to the
//! operator's liveness rule, it checks the head's ML-DSA half, once a post: a post of the head the stream brought,
//! whose digest and half's hash are the ones `LogHeads` stored, already had its pair checked by the follower; any
//! other's half is read from the head's log and verified under the key the member holds for the vault's signer
//! (`log_heads::pq::verdict`). A held head can repeat another's seq and link with another digest and half, so a post
//! is told by the whole head `LogHeads` stores: a live head's signing time and a held head's block are each newer than
//! the head before's, so no two posts of an epoch store the same. A head whose half fails is never recorded, and
//! raises Critical `log_head_pq_invalid`; a check that stays unreadable raises Warning `liveness_head_unchecked`.
//! Before a promotion, which fixes the epoch's verified head, the caller makes the chain's newest head the verified one
//! when it is not (`LogHeads.verifyHead`), with its posted half.

use alloy::primitives::{Bytes, keccak256};
use alloy::sol_types::SolCall;
use anyhow::Context as _;
use tracing::{debug, error, info, warn};

use crate::liveness::chain::{LivenessDomain, StoredHead, View};
use crate::log_heads::pq::{Verdict, headsCall, pqCommitmentsCall, verdict, verifiedHeadsCall, verifyHeadCall};
use crate::log_heads::{Head, SignedHead};
use crate::standby::HeldKeys;
use crate::standby_key::chain::{AgreedBlock, StandbyChain};

/// The polls in a row a chain head's check may stay unreadable before `liveness_head_unchecked` pages.
const UNCHECKED_POLLS: u32 = 2;

/// What the caller checked of the chain's heads: the last post and its result, so a post is checked once while it
/// stands, the keys the member holds for the vault's signer, the unreadable checks in a row, whether a check has read
/// since it started, before which the `liveness_head_unchecked` alert's state is unknown, and whether it has found a
/// head to stand on since it started, before which the `log_head_pq_invalid` alert's state is unknown.
pub(crate) struct ChainHeads {
    pub keys: HeldKeys,
    checked: Option<(Post, bool)>,
    unread: u32,
    read: bool,
    reconciled: bool,
}

/// One post of a head: its signer epoch and the head as `LogHeads` stores it, which no other post of the epoch stores,
/// though a held head can repeat the seq and link of the head before it.
type Post = (u64, StoredHead);

/// What a check of a chain head found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checked {
    /// Its ML-DSA half is the signer's, or the vault records no ML-DSA key for its epoch: the caller records it as seen.
    Signed,
    /// Its ML-DSA half fails: the caller records nothing of it.
    Forged,
    /// The check could not be read: the caller records nothing until a later read checks it.
    Unread,
}

impl ChainHeads {
    pub(crate) fn new(keys: HeldKeys) -> Self {
        Self { keys, checked: None, unread: 0, read: false, reconciled: false }
    }

    /// Whether `head`, `view`'s epoch's head on chain, is the vault's signer's: the stream's `signed` head, whose pair
    /// the follower checked, posted with its half, or one whose ML-DSA half verifies under the key the member holds for
    /// the signer. Each post is checked once.
    pub(crate) async fn check<C: StandbyChain>(
        &mut self,
        chain: &C,
        domain: &LivenessDomain,
        view: &View,
        (head, signed): (Head, Option<&SignedHead>),
    ) -> Checked {
        let post = (view.epoch, view.head);
        if let Some((checked, signed)) = self.checked
            && checked == post
        {
            self.read_again();
            return if signed { Checked::Signed } else { Checked::Forged };
        }
        let streamed = signed.filter(|signed| signed.epoch == view.epoch && signed.head.head == head);
        if let Some(signed) = streamed
            && streamed_is_posted(chain, domain, view.epoch, signed).await
        {
            self.read_again();
            self.record(post, true);
            self.stands(view.epoch);
            return Checked::Signed;
        }
        let key = crate::standby::operator_key::held_key(&self.keys, view.signer);
        let read = async {
            let block = chain.latest().await?;
            verdict(&block, (domain.log_heads, domain.standby.vault), (view.epoch, head), key.as_ref()).await
        };
        let read: futures_util::future::BoxFuture<'_, anyhow::Result<Verdict>> = Box::pin(read);
        match read.await {
            Ok(Verdict::Signed) => {
                self.read_again();
                self.record(post, true);
                self.stands(view.epoch);
                Checked::Signed
            }
            Ok(Verdict::Forged(why)) => {
                self.read_again();
                self.record(post, false);
                error!(
                    alert = "log_head_pq_invalid",
                    "the on-chain log head of signer epoch {} at seq {} (link {}) carries an ML-DSA half that is not \
                     the vault's signer's ({why}): its ECDSA half was forged; this member records nothing of it",
                    view.epoch,
                    head.seq,
                    head.link
                );
                Checked::Forged
            }
            Err(e) => {
                self.unread += 1;
                if self.unread == UNCHECKED_POLLS {
                    warn!(
                        alert = "liveness_head_unchecked",
                        "checking the chain head's ML-DSA half failed {UNCHECKED_POLLS} polls in a row, at seq {}: the \
                         copy's conflict check against the chain waits: {e:#}",
                        head.seq
                    );
                } else {
                    debug!(seq = head.seq, "checking the chain head's ML-DSA half failed: {e:#}");
                }
                Checked::Unread
            }
        }
    }

    /// Records `post`'s check. A forged head's `log_head_pq_invalid` episode ends once its epoch's post is another
    /// head's, or a post of the same head whose half verifies.
    fn record(&mut self, post: Post, signed: bool) {
        if let Some(((epoch, was), false)) = self.checked.replace((post, signed))
            && (signed || (epoch, was.seq, was.link) != (post.0, post.1.seq, post.1.link))
        {
            info!(
                alert_resolved = "log_head_pq_invalid",
                "the forged log head of signer epoch {epoch} at seq {} is no longer the epoch's posted head", was.seq
            );
        }
    }

    /// Ends the `log_head_pq_invalid` episode once `view`'s epoch's head on chain is no longer the forged one, and a
    /// `liveness_head_unchecked` one while the epoch holds no head, so none is left to check. A post that repeats the
    /// forged head is checked afresh (`check`), which ends it if its half verifies.
    pub(crate) fn read(&mut self, view: &View) {
        if view.head.link == alloy::primitives::B256::ZERO {
            self.read_again();
        }
        if let Some(((epoch, forged), false)) = self.checked
            && (epoch, forged.seq, forged.link) != (view.epoch, view.head.seq, view.head.link)
        {
            self.checked = None;
            self.reconciled = true;
            info!(
                alert_resolved = "log_head_pq_invalid",
                "the forged log head of signer epoch {epoch} at seq {} is no longer the epoch's posted head",
                forged.seq
            );
        }
    }

    /// A check read, or found its head checked: ends a `liveness_head_unchecked` episode, and the first time since a
    /// start one an earlier process opened; one with none open is dropped.
    fn read_again(&mut self) {
        let first = !std::mem::replace(&mut self.read, true);
        if std::mem::take(&mut self.unread) >= UNCHECKED_POLLS || first {
            info!(alert_resolved = "liveness_head_unchecked", "the chain head's ML-DSA half is checked again");
        }
    }

    /// Signer epoch `epoch`'s chain head is the signer's. The first time since a start, this ends a
    /// `log_head_pq_invalid` episode an earlier process opened, under any epoch; one with none open is dropped.
    fn stands(&mut self, epoch: u64) {
        if !std::mem::replace(&mut self.reconciled, true) {
            info!(alert_resolved = "log_head_pq_invalid", "signer epoch {epoch}'s chain head is not forged");
        }
    }
}

/// Whether `signed`, the stream's head, whose pair the follower checked, is signer epoch `epoch`'s newest post: its
/// digest and its half's keccak-256 are the ones `LogHeads` stored, read at the chain's latest block, as a held head can
/// repeat its seq and link with another digest and its half. A read that fails is no.
async fn streamed_is_posted<C: StandbyChain>(
    chain: &C,
    domain: &LivenessDomain,
    epoch: u64,
    signed: &SignedHead,
) -> bool {
    let read = async {
        let block = chain.latest().await?;
        let data = pqCommitmentsCall { epoch }.abi_encode().into();
        let commitment = block.call("liveness_head_pq", domain.log_heads, data).await?;
        let commitment = pqCommitmentsCall::abi_decode_returns(&commitment).context("decoding the head's hash")?;
        let half = crate::log_heads::pq_bytes(&signed.pq_signature)?;
        let digest = signed.head.digest(domain.standby.chain_id, domain.standby.vault, epoch);
        anyhow::Ok((digest, keccak256(half)) == (commitment.digest.0, commitment.pqHash))
    };
    let read: futures_util::future::BoxFuture<'_, anyhow::Result<bool>> = Box::pin(read);
    read.await.unwrap_or_else(|e| {
        debug!(seq = signed.head.head.seq, "reading the stored hash of the stream's head failed: {e:#}");
        false
    })
}

/// The `verifyHead` call that makes signer epoch `epoch`'s newest head at `block` its verified head, before a promotion
/// fixes the verified head; `None` when it is the verified head already. Its ML-DSA half is the stream's `signed` head's
/// when that is the half the head's post carried, by the stored hash, as a held head can repeat another's seq and link
/// with another half; else the half the head's log carries.
/// Error cases:
/// - a read fails or does not decode, or no provider shows the head's log with its half
pub(crate) async fn verify_newest(
    block: &impl AgreedBlock,
    domain: &LivenessDomain,
    epoch: u64,
    signed: Option<&SignedHead>,
) -> anyhow::Result<Option<Vec<u8>>> {
    let contract = domain.log_heads;
    let newest = block.call("liveness_newest_head", contract, headsCall { epoch }.abi_encode().into()).await?;
    let newest = headsCall::abi_decode_returns(&newest).context("decoding the epoch's newest head")?;
    let verified =
        block.call("liveness_verified_head", contract, verifiedHeadsCall { epoch }.abi_encode().into()).await?;
    let verified = verifiedHeadsCall::abi_decode_returns(&verified).context("decoding the epoch's verified head")?;
    if newest.seq == 0 || (newest.seq, newest.link, newest.postedAt) == (verified.seq, verified.link, verified.postedAt)
    {
        return Ok(None);
    }
    let commitment = block.call("liveness_head_pq", contract, pqCommitmentsCall { epoch }.abi_encode().into()).await?;
    let commitment = pqCommitmentsCall::abi_decode_returns(&commitment).context("decoding the head's hash")?;
    let streamed = signed
        .filter(|signed| signed.epoch == epoch && signed.head.head == Head { seq: newest.seq, link: newest.link })
        .map(|signed| crate::log_heads::pq_bytes(&signed.pq_signature))
        .transpose()?
        .filter(|pq| keccak256(pq) == commitment.pqHash);
    let pq = match streamed {
        Some(pq) => pq,
        None => block.posted_half(contract, (epoch, newest.seq), newest.postedAt, commitment.pqHash).await?,
    };
    Ok(Some(verifyHeadCall { epoch, pqSignature: Bytes::from(pq) }.abi_encode()))
}
