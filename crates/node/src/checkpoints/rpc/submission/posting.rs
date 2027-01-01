//! Reservation transitions require actual vault progress, never transaction hashes or nonces alone.

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::{B256, U64};
use alloy::rpc::types::TransactionRequest;
use alloy::sol_types::SolCall;
use anyhow::{Context, anyhow, ensure};
use tokio::time::timeout;

use crate::checkpoints::rpc::submission::Reservation;
use crate::checkpoints::rpc::{CheckpointRpc, hasCheckpointAtCall};
use crate::checkpoints::{CheckpointChain, VaultState, View};
use crate::config::redact;
use crate::log::{Checkpoint, CheckpointParent};

/// Whether an endpoint's error answer to a send may mean the call is already in its pool, which then may be mined.
fn may_be_known(message: &str) -> bool {
    let message = message.to_lowercase();
    ["already known", "alreadyknown", "known transaction", "replacement", "already imported", "timed out", "timeout"]
        .iter()
        .any(|s| message.contains(s))
}

/// What a post's gas limit adds to its estimate. An estimate is exact for the state it ran on, and
/// the vault's write of the block's time costs less when it writes the time already there, so a
/// post estimated in the second of the last checkpoint runs out of gas once mined later.
const POST_GAS_MARGIN_DIVISOR: u64 = 4;

impl CheckpointRpc {
    /// Relays exact work, retaining ownership across failed sends and public supersession. A checkpoint the vault
    /// refuses for good is marked superseded in its reservation and never sent again (`supersede`); the next
    /// checkpoint, over its parent, takes its nonce.
    /// Error cases:
    /// - authorization, canonical progress, nonce ownership, durability, or RPC checks fail
    pub(in crate::checkpoints::rpc) async fn post_reserved(&self, cp: &Checkpoint) -> anyhow::Result<()> {
        self.submissions()?.validate_checkpoint(cp)?;
        let _lock = self.submissions()?.lock()?;
        if let Some(previous) = self.submissions()?.read()?.filter(|previous| previous.superseded)
            && previous.checkpoint == *cp
        {
            // The mark may be visible without being durable, as after a failed directory sync: the work is released
            // only once it is.
            self.submissions()?.sync()?;
            return Err(super::Superseded(previous.checkpoint).into());
        }
        let latest = self.checked_latest(cp).await?;
        if latest.checkpoint == Some((cp.seq, cp.root.clone())) {
            return Ok(());
        }
        self.check_parent(cp, &latest)?;
        let latest_nonce = self.relayer_nonce(BlockNumberOrTag::Latest).await?;
        let mut reservation = match self.submissions()?.read()? {
            Some(previous) if previous.checkpoint == *cp => {
                if latest_nonce > previous.nonce {
                    ensure!(latest_nonce == previous.nonce + 1, "unrelated relayer nonce consumption");
                    if let Some(moved) = self.after_superseded_consumer(cp, &previous, latest_nonce).await? {
                        moved
                    } else {
                        match previous.reused_through.as_ref() {
                            Some(obsolete) => {
                                self.check_finalized_parent(cp, obsolete).await?;
                                let (anchor, final_nonce, consumed_block, tx) = self.find_consumer(&previous).await?;
                                let decoded = self.decode_consumer(&tx)?;
                                // The reservation's own exact call can be the consumer whatever its
                                // reuse provenance: a send in flight when the guardian retires the
                                // signer reverts against the retired signer, consuming the nonce
                                // without committing the checkpoint.
                                let own = decoded.seq == cp.seq && decoded.root == cp.root;
                                if own {
                                    self.authenticate_own_call(cp, anchor, final_nonce, consumed_block, &tx).await?;
                                    self.reserve_after_revert(cp, latest_nonce, anchor).await?
                                } else {
                                    let consumed = self.obsolete_call(&tx, obsolete)?;
                                    self.authenticate_consumer(consumed, obsolete).await?;
                                    self.recheck_consumer(anchor, final_nonce, consumed_block).await?;
                                    self.reserve_after_progress(cp, latest_nonce, None).await?
                                }
                            }
                            None => self
                                .recover_reverted_send(cp, &previous, latest_nonce)
                                .await
                                .context("reserved nonce is consumed; await canonical checkpoint reconciliation")?,
                        }
                    }
                } else {
                    ensure!(latest_nonce == previous.nonce, behind_reservation(latest_nonce, previous.nonce));
                    previous
                }
            }
            // The store refuses for good a checkpoint past the cap from its parent, which an older release reserved
            // before the trading server rebuilt the missing links. A link rebuilt over that parent takes its nonce, or
            // one over a later link another relayer posted.
            Some(previous)
                if previous.superseded
                    || crate::checkpoints::history::past_cap(&previous.checkpoint, self.max_interval) =>
            {
                self.reserve_after_superseded(cp, &previous, latest_nonce).await?
            }
            Some(previous) => {
                ensure!(cp.seq > previous.checkpoint.seq, "checkpoint differs from its nonce reservation");
                // Neither public latest inclusion nor an account nonce proves obsolescence.
                self.check_finalized_parent(cp, &previous.checkpoint).await?;
                ensure!(latest_nonce >= previous.nonce, behind_reservation(latest_nonce, previous.nonce));
                let reused_through = if latest_nonce == previous.nonce {
                    Some(previous.checkpoint.clone())
                } else {
                    ensure!(latest_nonce == previous.nonce + 1, "unrelated relayer nonce consumption");
                    // Another relayer may have posted the reserved checkpoint before a call it superseded landed.
                    if self.consumed_by_superseded(&previous).await?.is_none() {
                        self.verify_consumer(&previous, &previous.checkpoint).await?;
                    }
                    None
                };
                self.reserve_after_progress(cp, latest_nonce, reused_through).await?
            }
            None => {
                self.check_free_nonce(latest_nonce).await?;
                self.submissions()?.reserve(cp.clone(), latest_nonce, None)?
            }
        };
        let tx = TransactionRequest::default()
            .to(crate::checkpoints::store::address(self.domain.vault))
            .from(self.relayer)
            .nonce(reservation.nonce)
            .input(checkpoint_input(cp)?.into());
        let tx = TransactionRequest { chain_id: Some(self.domain.chain_id), ..tx };
        if let Some(hash) = reservation.transaction_hash {
            let known: Option<TransactionRequest> =
                self.deadline(self.client.request("eth_getTransactionByHash", (hash,))).await?;
            if let Some(known) = known {
                ensure!(same_transaction(&known, &tx)?, "reserved transaction hash identifies another transaction");
                return Ok(());
            }
        }
        self.supersede_if_refused(&mut reservation).await?;
        // A preceding sync failure must not turn a merely visible reservation into a send.
        self.submissions()?.sync()?;
        let estimate: U64 = self.deadline(self.client.request("eth_estimateGas", (tx.clone(),))).await?;
        let estimate: u64 = estimate.to();
        let tx = TransactionRequest { gas: Some(estimate.saturating_add(estimate / POST_GAS_MARGIN_DIVISOR)), ..tx };
        // Durable before the send, so a call that may have been broadcast is never forgotten once superseded.
        let attempted_before = reservation.send_attempted;
        reservation.send_attempted = true;
        self.submissions()?.store(&reservation)?;
        let sent = timeout(self.timeout, self.client.request::<_, B256>("eth_sendTransaction", (tx,))).await;
        let hash = match sent {
            Ok(Ok(hash)) => hash,
            Ok(Err(error)) => {
                // An earlier send of this reservation may have been broadcast, whatever this one's answer says.
                if !attempted_before
                    && let Some(response) = error.as_error_resp()
                    && !may_be_known(&response.message)
                {
                    reservation.send_attempted = false;
                    self.submissions()?.store(&reservation)?;
                }
                return Err(anyhow!("checkpoint RPC failed: {}", redact(&error.to_string(), &self.redactions)));
            }
            Err(_) => return Err(anyhow!("checkpoint RPC timed out")),
        };
        reservation.transaction_hash = Some(hash);
        self.submissions()?.store(&reservation)?;
        Ok(())
    }

    /// Verifies the endpoint deployment and independently configured checkpoint authority.
    /// Error cases:
    /// - the endpoint, checkpoint, or actual vault signer differs
    pub(super) async fn checked_latest(&self, cp: &Checkpoint) -> anyhow::Result<VaultState> {
        let state = self.state(View::Latest).await?;
        ensure!(
            state.signer == cp.signer.parse::<engine_core::types::AccountId>()?,
            "vault signer differs from the submission authority"
        );
        Ok(state)
    }

    /// Requires the exact signed predecessor before relaying a successor.
    /// Error cases:
    /// - canonical progress differs from the signed parent
    pub(super) fn check_parent(&self, cp: &Checkpoint, state: &VaultState) -> anyhow::Result<()> {
        let expected = state
            .checkpoint
            .as_ref()
            .map(|(seq, root)| -> anyhow::Result<_> {
                Ok(CheckpointParent { has_checkpoint: true, seq: *seq, root: root.parse()? })
            })
            .transpose()?
            .unwrap_or_default();
        ensure!(cp.parent == Some(expected), "signed parent differs from canonical vault progress");
        Ok(())
    }

    /// Checks actual finalized coverage; journal provenance never substitutes for this read.
    /// Error cases:
    /// - finality lags, the authority/parent differs, or coverage conflicts
    pub(super) async fn check_finalized_parent(&self, cp: &Checkpoint, obsolete: &Checkpoint) -> anyhow::Result<()> {
        let state = self.state(View::Finalized).await?;
        ensure!(
            state.signer == cp.signer.parse::<engine_core::types::AccountId>()?,
            "finalized vault signer differs from submission authority"
        );
        self.check_parent(cp, &state)?;
        let (seq, root) = state.checkpoint.context("previous checkpoint submission is still pending finality")?;
        ensure!(
            seq >= obsolete.seq && (seq != obsolete.seq || root == obsolete.root),
            "previous checkpoint submission is still pending finality"
        );
        Ok(())
    }

    /// Refuses allocation around unidentified pending transactions or a moving account nonce.
    /// Error cases:
    /// - nonce reads changed, pending work exists, or the account is exhausted
    pub(super) async fn check_free_nonce(&self, nonce: u64) -> anyhow::Result<()> {
        let latest = self.relayer_nonce(BlockNumberOrTag::Latest).await?;
        let pending = self.relayer_nonce(BlockNumberOrTag::Pending).await?;
        ensure!(latest == nonce, "relayer nonce changed during reconciliation");
        ensure!(pending == nonce, "relayer has unreserved pending transactions; use a dedicated relayer");
        ensure!(nonce < u64::MAX, "relayer nonce is exhausted");
        Ok(())
    }

    /// Reads the relayer nonce at the requested progress tag.
    /// Error cases:
    /// - the RPC fails, times out, or returns a malformed quantity
    async fn relayer_nonce(&self, tag: BlockNumberOrTag) -> anyhow::Result<u64> {
        let nonce: U64 = self.deadline(self.client.request("eth_getTransactionCount", (self.relayer, tag))).await?;
        Ok(nonce.to())
    }

    /// Rechecks canonical parent and account freedom before atomically moving nonce ownership.
    /// Error cases:
    /// - progress changed, a nonce is occupied, or durable storage fails
    async fn reserve_after_progress(
        &self,
        cp: &Checkpoint,
        nonce: u64,
        reused_through: Option<Checkpoint>,
    ) -> anyhow::Result<Reservation> {
        self.check_parent(cp, &self.checked_latest(cp).await?)?;
        let previous = self.submissions()?.read()?.context("submission reservation disappeared")?;
        let obsolete = if previous.checkpoint == *cp {
            previous.reused_through.as_ref().context("consumed reservation has no reuse provenance")?
        } else {
            &previous.checkpoint
        };
        self.check_finalized_parent(cp, obsolete).await?;
        self.check_free_nonce(nonce).await?;
        // A superseded call may still consume a reused nonce, so it stays recognisable until the nonce is consumed.
        let calls = if reused_through.is_some() { previous.superseded_calls.clone() } else { Vec::new() };
        self.submissions()?.reserve_with(cp.clone(), nonce, reused_through, calls)
    }

    /// Proves the reservation's own exact call finalized as its nonce's consumer — whatever the
    /// reservation's reuse provenance — and moves the checkpoint to the next nonce.
    /// Error cases:
    /// - the consumption is not final, its consumer is another call, the checkpoint was accepted,
    ///   or the parent, authority or nonce checks fail
    async fn recover_reverted_send(
        &self,
        cp: &Checkpoint,
        previous: &Reservation,
        nonce: u64,
    ) -> anyhow::Result<Reservation> {
        let (anchor, final_nonce, consumed_block, tx) = self.find_consumer(previous).await?;
        self.authenticate_own_call(cp, anchor, final_nonce, consumed_block, &tx).await?;
        self.reserve_after_revert(cp, nonce, anchor).await
    }

    /// Moves a checkpoint to the next nonce once its own send consumed the reserved one without
    /// committing it, as a send in flight when the guardian retires the signer does: whatever the
    /// reservation's reuse provenance, the caller has proved finalized history holds this exact
    /// call as the nonce's consumer, and the vault at that block must still lack the checkpoint.
    /// Error cases:
    /// - the checkpoint was accepted, or the parent, authority or nonce checks fail
    pub(super) async fn reserve_after_revert(
        &self,
        cp: &Checkpoint,
        nonce: u64,
        anchor: B256,
    ) -> anyhow::Result<Reservation> {
        let store = crate::checkpoints::store::address(self.domain.vault);
        let call = hasCheckpointAtCall { seq: cp.seq }.abi_encode();
        let accepted =
            hasCheckpointAtCall::abi_decode_returns(&self.call(store, call, BlockId::hash_canonical(anchor)).await?)?;
        ensure!(!accepted, "the reserved checkpoint is accepted; await its canonical inclusion");
        self.check_parent(cp, &self.checked_latest(cp).await?)?;
        self.check_free_nonce(nonce).await?;
        self.submissions()?.reserve(cp.clone(), nonce, None)
    }
}

/// The refusal when the chain's relayer nonce has fallen behind the durable reservation. A
/// reservation moves to a later nonce only once the earlier one's consumer is final, so this is a
/// reorg deeper than the configured finality, or a backend that lags the one the reservation was
/// made from. The poster sends nothing at a nonce with a gap and changes nothing; a lagging read
/// clears on the next retry.
fn behind_reservation(chain_nonce: u64, reserved_nonce: u64) -> String {
    format!("relayer nonce {chain_nonce} is behind its reservation at {reserved_nonce}")
}

/// Encodes the exact enclave-authorized call to the vault's checkpoint store (`store::post_call`).
/// Error cases:
/// - `cp` is not a v3 checkpoint, or a root or either signature is malformed
pub(super) fn checkpoint_input(cp: &Checkpoint) -> anyhow::Result<Vec<u8>> {
    Ok(crate::checkpoints::store::post_call(cp)?.abi_encode())
}

/// Compares all transaction fields that identify one reserved checkpoint send.
/// Error cases:
/// - conflicting input/data aliases occur
fn same_transaction(left: &TransactionRequest, right: &TransactionRequest) -> anyhow::Result<bool> {
    Ok(left.from == right.from
        && left.to == right.to
        && left.nonce == right.nonce
        && left.chain_id == right.chain_id
        && left.value.unwrap_or_default() == right.value.unwrap_or_default()
        && left.input.unique_input()? == right.input.unique_input()?)
}

#[cfg(test)]
mod tests {
    use super::may_be_known;

    /// An answer that may mean the call is in the endpoint's pool, or that the endpoint gave up waiting, keeps the
    /// attempt; one that says it refused the call does not.
    #[test]
    fn an_answer_that_may_mean_the_call_is_pooled_keeps_the_attempt() {
        for message in ["Already Known", "AlreadyKnown", "replacement transaction underpriced", "request timed out"] {
            assert!(may_be_known(message), "{message}");
        }
        for message in ["insufficient funds for gas", "rejected before acceptance", "nonce too low"] {
            assert!(!may_be_known(message), "{message}");
        }
    }
}
