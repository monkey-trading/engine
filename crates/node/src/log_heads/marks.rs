//! The v2 head the poster signs (`Heartbeat::head`, for live and held heads alike), and its post past a member's
//! mark. `LogHeads` takes a held head only on a block no older than the block that marked the schedule's latest slot,
//! as the chain stands when the head lands. The poster binds the block its turn read showed, so a member's `Witness`
//! that lands between that read and the post marks a slot past it, and `postV2` reverts `BlockBeforeMark`. The
//! members witness each slot as the operator's heads fall due, so the two meet often. Waiting a pace for the next
//! head would leave that slot with no heartbeat on chain, and a run of such misses lets a promotion pass. So the
//! poster reads the turn again a second later and posts the same head signed over the newer block.
//!
//! Two cases still leave the slot to the next head. A witness that lands between the send's estimate and its
//! inclusion reverts the head on chain after the send was accepted, a window of one block. A confirmation that moves
//! the head during the pause ends the retries, since only the poster's loop records a new head as an anchor first.

use std::time::Duration;

use alloy::primitives::B256;
use alloy::sol;
use alloy::sol_types::SolError;
use anyhow::Context as _;
use tracing::debug;

use crate::log::CheckpointDomain;
use crate::log_heads::hybrid::sign_v2;
use crate::log_heads::v2::{self, Assignment};
use crate::log_heads::{Head, HeadV2, HeadsChain, Heartbeat, Hold, PostOutcome, SignedHead, TurnHeads};
use crate::tee::{EnclaveKey, HybridSignature};

// `LogHeads`' refusal of a held head bound to a block before the latest mark, as `contracts/src/LogHeads.sol`
// declares it.
sol! {
    error BlockBeforeMark(uint64 blockNumber, uint64 marked);
}

/// How many times a held head refused for a later mark is signed again over a newer block before the poster leaves
/// it to the next head.
pub(super) const MARK_RETRIES: usize = 3;
/// How long the poster waits after such a refusal before it reads the turn again: the agreed block it reads at
/// may trail the block the refusal was estimated at.
pub(super) const MARK_RETRY_PAUSE: Duration = Duration::from_secs(1);

impl Heartbeat {
    /// The v2 head to sign for `turn` now (`v2::next`), with the heartbeat's inputs read afresh: binding `bound`, the
    /// assignment whose keys the enclave holds, beside `keys`, extending `parent`, past this process's newest signing
    /// time `last_signed`, under signer `epoch`. `None` while the gate signs nothing, and through a hold too while the
    /// start check has not passed, since such a node stays stopped. `None` as well, as checkpoints wait, at a
    /// confirmation or a tip past its own boundary from which another set may apply, whatever set the poster's own
    /// read names or a later read renewed.
    pub(super) fn head(
        &self,
        turn: &TurnHeads,
        (bound, keys): (Option<Assignment>, Option<(B256, u64)>),
        (parent, last_signed, epoch): (Option<Head>, u64, u64),
    ) -> Option<HeadV2> {
        let inputs = v2::Inputs {
            signing: *self.signing.borrow(),
            tip: *self.released.borrow(),
            hold: *self.hold.borrow(),
            parent,
            reached: self.trusted.reached_ms(),
            last_signed,
            epoch,
        };
        let lapsed = !self.gate.before(inputs.signing.until());
        if !self.gate.signs() || !self.gate.start_checked() || lapsed {
            return None;
        }
        v2::next(turn, bound, keys, inputs)
    }

    /// Puts `head`, signed as `signature` under signer `epoch`, on the signed stream for the members to relay, and
    /// posts it through `chain`. While the chain refuses a held head because a slot was marked after the block it
    /// binds (`BlockBeforeMark`), it reads the turn again and, at most `MARK_RETRIES` times, signs and posts the same
    /// head over the newer block that read shows, as `head` gives it with the assignment `bound` and the keys `keys`,
    /// the gate checked again at each, signed by `key` for `domain`. Raises `last_signed` to each head's signing time.
    /// Returns the last post's outcome.
    /// Error cases:
    /// - as `HeadsChain::post_v2`, for the last post
    /// - after a refusal for a later mark, reading the turn or signing the head again fails (the refusal, naming why)
    pub(super) async fn post(
        &self,
        chain: &impl HeadsChain,
        (key, domain): (&EnclaveKey, CheckpointDomain),
        (epoch, bound, keys): (u64, Option<Assignment>, Option<(B256, u64)>),
        (mut head, mut signature): (HeadV2, HybridSignature),
        last_signed: &mut u64,
    ) -> anyhow::Result<PostOutcome> {
        let mut retries = 0;
        loop {
            let (ecdsa, pq_signature) = (signature.ecdsa.clone(), signature.pq.clone());
            self.signed.send_replace(Some(SignedHead { epoch, head, signature: ecdsa, pq_signature }));
            let outcome = chain.post_v2(epoch, &head, &signature).await;
            let marked =
                |cause: &anyhow::Error| head.hold != Hold::Live && names_block_before_mark(&format!("{cause:#}"));
            if !outcome.as_ref().is_err_and(marked) {
                return outcome;
            }
            let next = loop {
                if retries == MARK_RETRIES {
                    debug!(
                        block = head.block_number,
                        "a slot was marked before each try: the next head goes at its pace"
                    );
                    return outcome;
                }
                retries += 1;
                tokio::time::sleep(MARK_RETRY_PAUSE).await;
                let turn = match chain.turn().await {
                    Ok(Some(turn)) => turn,
                    Ok(None) => return outcome.context("no turn names the operator to post the held head again under"),
                    Err(cause) => return outcome.with_context(|| format!("reading the turn again failed: {cause:#}")),
                };
                let bound = Assignment::held(&turn, keys).or(bound);
                // `head` copies the parent it is given, so the head alone tells this head from the next.
                match self.head(&turn, (bound, keys), (head.parent, *last_signed, epoch)) {
                    Some(next) if next.head != head.head => {
                        debug!(seq = next.head.seq, "the head moved after a refusal for a mark: it goes at its pace");
                        return outcome;
                    }
                    Some(next) if next.block_number > head.block_number => break next,
                    // No read past the mark yet, or the gate holds the head back for now.
                    _ => continue,
                }
            };
            let signed = match sign_v2(key, &next, domain, epoch) {
                Ok(signed) => signed,
                Err(cause) => return outcome.with_context(|| format!("signing the head again failed: {cause:#}")),
            };
            debug!(
                refused = head.block_number,
                block = next.block_number,
                "a slot was marked after the held head's block: posting it again over a newer block"
            );
            *last_signed = (*last_signed).max(next.signed_at);
            (head, signature) = (next, signed);
        }
    }
}

/// Whether the revert in `error`, as the endpoint reports it, carries `BlockBeforeMark`'s selector.
pub(super) fn names_block_before_mark(error: &str) -> bool {
    error.to_ascii_lowercase().contains(&alloy::hex::encode(BlockBeforeMark::SELECTOR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_mark_revert_is_taken_for_a_later_mark() {
        let selector = alloy::hex::encode(BlockBeforeMark::SELECTOR);
        assert_eq!(selector, "8603c52f", "the selector the endpoint reports");
        let refused = "log-head RPC failed: server returned an error response: error code 3: execution reverted: \
                       custom error 0x8603c52f: ..., data: \"0x8603c52f000000000000000000000000000000000000\"";
        assert!(names_block_before_mark(refused));
        assert!(names_block_before_mark(&format!("execution reverted, data: \"0x{}\"", selector.to_uppercase())));
        assert!(!names_block_before_mark("execution reverted: custom error 0xe20becd3: 01"), "NotParent");
        assert!(!names_block_before_mark("Insufficient funds for gas * price + value"));
    }
}
