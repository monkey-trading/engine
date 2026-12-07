//! What a member's liveness caller checks of the heads on chain (#1601). `LogHeads` takes an ordinary head on its ECDSA
//! half, so before the caller records the chain's head as one its copy has seen, which its status reports to the
//! operator's liveness rule, it checks the head's ML-DSA half: a head the stream brought already had its pair checked
//! by the follower; any other's half is read from its post and verified under the key the member holds for the vault's
//! signer (`log_heads::pq::verdict`). A head whose half fails is never recorded, and raises Critical
//! `log_head_pq_invalid`. Before a promotion, which fixes the epoch's verified head, the caller makes the chain's
//! newest head the verified one when it is not (`LogHeads.verifyHead`), with the half its post carried.

use alloy::primitives::Bytes;
use alloy::sol_types::SolCall;
use anyhow::Context as _;
use tracing::{debug, error, info};

use crate::custody::PostedHalf;
use crate::liveness::chain::{LivenessDomain, View};
use crate::log_heads::pq::{Verdict, headsCall, pqCommitmentsCall, verdict, verifiedHeadsCall, verifyHeadCall};
use crate::log_heads::{Head, SignedHead};
use crate::standby::HeldKeys;
use crate::standby_key::chain::{AgreedBlock, StandbyChain};

/// What the caller checked of the chain's heads: the last head and its result, so a head is checked once while it
/// stands, and the keys the member holds for the vault's signer.
pub(crate) struct ChainHeads {
    pub keys: HeldKeys,
    checked: Option<(u64, Head, bool)>,
}

/// What a check of a chain head found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checked {
    /// Its ML-DSA half is the signer's, or its epoch checks ECDSA alone (#1602): the caller records it as seen.
    Signed,
    /// Its ML-DSA half fails: the caller records nothing of it.
    Forged,
    /// The check could not be read: the caller records nothing until a later read checks it.
    Unread,
}

impl ChainHeads {
    pub(crate) fn new(keys: HeldKeys) -> Self {
        Self { keys, checked: None }
    }

    /// Whether `head`, `view`'s epoch's head on chain, is the vault's signer's: the stream's `signed` head, whose pair
    /// the follower checked, or one whose ML-DSA half verifies under the key the member holds for the signer.
    pub(crate) async fn check<C: StandbyChain>(
        &mut self,
        chain: &C,
        domain: &LivenessDomain,
        view: &View,
        (head, signed): (Head, Option<&SignedHead>),
    ) -> Checked {
        if signed.is_some_and(|signed| signed.epoch == view.epoch && signed.head.head == head) {
            return Checked::Signed;
        }
        if let Some((epoch, checked, signed)) = self.checked
            && (epoch, checked) == (view.epoch, head)
        {
            return if signed { Checked::Signed } else { Checked::Forged };
        }
        let key = crate::standby::operator_key::held_key(&self.keys, view.signer);
        let read = async {
            let block = chain.latest().await?;
            verdict(&block, (domain.log_heads, domain.standby.vault), (view.epoch, head), key.as_ref()).await
        };
        let read: futures_util::future::BoxFuture<'_, anyhow::Result<Verdict>> = Box::pin(read);
        match read.await {
            Ok(Verdict::Signed) => {
                self.checked = Some((view.epoch, head, true));
                Checked::Signed
            }
            Ok(Verdict::Forged(why)) => {
                if let Some((epoch, was, false)) = self.checked.replace((view.epoch, head, false)) {
                    info!(alert_resolved = "log_head_pq_invalid", epoch, seq = was.seq, link = %was.link,
                        "the forged log head is no longer the epoch's posted head");
                }
                error!(
                    alert = "log_head_pq_invalid",
                    epoch = view.epoch,
                    seq = head.seq,
                    link = %head.link,
                    "the on-chain log head at seq {} carries an ML-DSA half that is not the vault's signer's ({why}): its \
                     ECDSA half was forged; this member records nothing of it",
                    head.seq
                );
                Checked::Forged
            }
            Err(e) => {
                debug!(seq = head.seq, "checking the chain head's ML-DSA half failed: {e:#}");
                Checked::Unread
            }
        }
    }

    /// Ends the `log_head_pq_invalid` episode once `view`'s epoch's head on chain is no longer the forged one.
    pub(crate) fn read(&mut self, view: &View) {
        let on_chain = Head { seq: view.head.seq, link: view.head.link };
        if let Some((epoch, forged, false)) = self.checked
            && (epoch, forged) != (view.epoch, on_chain)
        {
            self.checked = None;
            info!(alert_resolved = "log_head_pq_invalid", epoch, seq = forged.seq, link = %forged.link,
                "the forged log head is no longer the epoch's posted head");
        }
    }
}

/// The `verifyHead` call that makes signer epoch `epoch`'s newest head at `block` its verified head, before a promotion
/// fixes the verified head; `None` when it is the verified head already. Its ML-DSA half is the stream's `signed` head's
/// when that is the head, else the half its post carried.
/// Error cases:
/// - a read fails or does not decode, or no provider shows the post's half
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
    let pq = match signed
        .filter(|signed| signed.epoch == epoch && signed.head.head == Head { seq: newest.seq, link: newest.link })
    {
        Some(signed) => crate::log_heads::pq_bytes(&signed.pq_signature)?,
        None => {
            let commitment =
                block.call("liveness_head_pq", contract, pqCommitmentsCall { epoch }.abi_encode().into()).await?;
            let commitment = pqCommitmentsCall::abi_decode_returns(&commitment).context("decoding the head's hash")?;
            match block.posted_half(contract, (epoch, newest.seq), newest.postedAt, commitment.pqHash).await? {
                PostedHalf::Found(half) => half,
                PostedHalf::Malformed => anyhow::bail!("the epoch's newest head carries no ML-DSA-65 signature"),
            }
        }
    };
    Ok(Some(verifyHeadCall { epoch, pqSignature: Bytes::from(pq) }.abi_encode()))
}
