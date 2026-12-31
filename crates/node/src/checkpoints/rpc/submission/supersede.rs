//! A checkpoint the vault refuses for good, and the reservation that hands its nonce to the next checkpoint.
//!
//! The checkpoint store refuses a stamp more than its tolerance from the block's time, but for a checkpoint covering
//! exactly its interval cap, and an epoch that is not the vault's current one. Block time and the signer epoch only
//! rise, so once the finalized block's time is past a checkpoint's stamp by more than the tolerance, the checkpoint
//! covering fewer commands than the cap, or its epoch past the checkpoint's, while the store at that block lacks the
//! checkpoint, no later block can take it, and none before the finalized one took it. Only then is it
//! superseded: marked so in its reservation before anything else hears of it, after which the next checkpoint, signed
//! over the same parent or, for the first after `Chains::secure`, the fallback chain's newest link when there is one
//! (`sequencer::checkpoints::chains`), takes its nonce.

use alloy::eips::BlockId;
use alloy::primitives::{Address, B256, keccak256};
use alloy::rpc::types::{Block, TransactionRequest};
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};

use crate::checkpoints::View;
use crate::checkpoints::rpc::submission::Reservation;
use crate::checkpoints::rpc::submission::posting::checkpoint_input;
use crate::checkpoints::rpc::{CheckpointRpc, checkpointEpochAtCall, hasCheckpointAtCall, signerEpochCall};
use crate::checkpoints::store::{self, stampToleranceCall};
use crate::log::Checkpoint;

/// The vault refuses this checkpoint for good, and its reservation marks it superseded: the checkpoint worker drops
/// it and every checkpoint signed past it, and the sequencer signs the next over its parent.
#[derive(Debug)]
pub(crate) struct Superseded(pub Checkpoint);

impl std::fmt::Display for Superseded {
    /// Names the checkpoint and why the vault refuses it.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v3 = self.0.v3.as_ref();
        write!(
            formatter,
            "the vault refuses checkpoint {} for good: its stamp {} is past the store's tolerance of finalized block \
             time, or its signer epoch {} is past",
            self.0.seq,
            v3.map_or(0, |v3| v3.stamp),
            v3.map_or(0, |v3| v3.epoch),
        )
    }
}

impl std::error::Error for Superseded {}

impl CheckpointRpc {
    /// Marks `reservation`'s checkpoint superseded, durably, when the vault refuses it for good (`refused_for_good`),
    /// and returns `Superseded`.
    /// Error cases:
    /// - the checkpoint is superseded (`Superseded`), or a read or the reservation's write fails
    pub(super) async fn supersede_if_refused(&self, reservation: &mut Reservation) -> anyhow::Result<()> {
        if !self.refused_for_good(&reservation.checkpoint).await? {
            return Ok(());
        }
        reservation.superseded = true;
        self.submissions()?.store(reservation)?;
        Err(Superseded(reservation.checkpoint.clone()).into())
    }

    /// Whether the vault refuses `cp` for good: the latest block refuses it, and so does the finalized one, the block
    /// the checkpoint worker's finalized observations read at, whose store lacks it. A v1 or v2 checkpoint, which the
    /// store never takes, is not refused here.
    /// Error cases:
    /// - a block or a read at it fails
    pub(super) async fn refused_for_good(&self, cp: &Checkpoint) -> anyhow::Result<bool> {
        if cp.v3.is_none() {
            return Ok(false);
        }
        if !self.refuses(cp, &self.pinned_block(View::Latest).await?).await? {
            return Ok(false);
        }
        let finalized = self.pinned_block(View::Finalized).await?;
        Ok(!self.stored_at(cp.seq, finalized.header.hash).await? && self.refuses(cp, &finalized).await?)
    }

    /// Reserves `cp` after `previous`, whose checkpoint the vault refuses for good. `cp` must be signed over the same
    /// parent, at a later seq. It may instead be the same checkpoint signed again under a later epoch. The gate signs
    /// such a link again when the vault superseded the first copy for its past epoch. When the refused checkpoint is
    /// past the cap from its parent, `cp` may stand at any seq over any parent. It is then a link rebuilt over that
    /// parent, or over a later link another relayer posted. `cp` may also stand over the vault's finalized latest, at
    /// or past the refused one, as over a replacement another relayer posted. The vault's latest must still be `cp`'s
    /// parent.
    ///
    /// While nothing consumed the reserved nonce, `cp` takes it with every call that may still consume it. Those are
    /// `previous`'s reuse provenance and superseded calls, and its own call, which a send whose answer was lost may
    /// have sent with no hash saved. Once finalized history shows one of those calls consumed the nonce, `cp` takes
    /// the next nonce. The consumer may be the refused call, one of its superseded calls or a call in its reuse
    /// provenance's prefix, each authenticated as the live reservation's are.
    /// Error cases:
    /// - `cp` does not supersede the refused checkpoint, or the nonce, consumer or authority checks fail
    pub(super) async fn reserve_after_superseded(
        &self,
        cp: &Checkpoint,
        previous: &Reservation,
        latest_nonce: u64,
    ) -> anyhow::Result<Reservation> {
        let refused = &previous.checkpoint;
        let past_cap = crate::checkpoints::history::past_cap(refused, self.max_interval);
        let epoch = |checkpoint: &Checkpoint| checkpoint.v3.as_ref().map_or(0, |v3| v3.epoch);
        let signed_again = cp.seq == refused.seq && cp.root == refused.root && epoch(cp) > epoch(refused);
        let sibling = (cp.seq > refused.seq || signed_again) && cp.parent == refused.parent;
        if !past_cap && !sibling {
            // Another relayer may have posted the refused checkpoint's replacement, which the vault has finalized.
            self.check_finalized_parent(cp, refused).await.with_context(|| {
                format!(
                    "checkpoint {} is signed neither over refused checkpoint {}'s parent nor over finalized progress \
                     past it",
                    cp.seq, refused.seq
                )
            })?;
        }
        if latest_nonce == previous.nonce {
            self.check_parent(cp, &self.checked_latest(cp).await?)?;
            self.check_free_nonce(latest_nonce).await?;
            let mut calls = previous.superseded_calls.clone();
            // A call never sent cannot consume the nonce, so only one whose send was attempted is kept.
            if previous.send_attempted || previous.transaction_hash.is_some() {
                calls.push(keccak256(checkpoint_input(refused)?));
            }
            // Every call that may still consume the nonce stays recognizable until it is consumed, so past the bound
            // the nonce goes to no further checkpoint: posting waits, paging `checkpoint_post_failed`, until finalized
            // history shows the nonce consumed.
            ensure!(
                calls.len() <= super::MAX_SUPERSEDED_CALLS,
                "the reserved nonce {} already holds {} superseded calls that may consume it; checkpoint {} waits for it \
                 to be consumed",
                previous.nonce,
                previous.superseded_calls.len(),
                cp.seq
            );
            return self.submissions()?.reserve_with(cp.clone(), latest_nonce, previous.reused_through.clone(), calls);
        }
        ensure!(latest_nonce == previous.nonce + 1, "unrelated relayer nonce consumption");
        let (anchor, final_nonce, consumed_block, tx) = self.find_consumer(previous).await?;
        let input = tx.input.unique_input()?.context("nonce consumer has no checkpoint calldata")?;
        // A copy of the refused link signed in an earlier epoch has its seq and root, but another call.
        if input.as_ref() == checkpoint_input(refused)?.as_slice() {
            self.authenticate_own_call(refused, anchor, final_nonce, consumed_block, &tx).await?;
            ensure!(!self.took(refused, anchor).await?, "the vault took checkpoint {} it refuses", refused.seq);
        } else if self.superseded_consumer(previous, &tx, anchor).await? {
            self.recheck_consumer(anchor, final_nonce, consumed_block).await?;
        } else {
            let obsolete =
                previous.reused_through.as_ref().context("the reserved nonce was consumed by another call")?;
            self.check_finalized_parent(cp, obsolete).await?;
            let consumed = self.obsolete_call(&tx, obsolete)?;
            self.authenticate_consumer(consumed, obsolete).await?;
            self.recheck_consumer(anchor, final_nonce, consumed_block).await?;
        }
        self.check_parent(cp, &self.checked_latest(cp).await?)?;
        self.check_free_nonce(latest_nonce).await?;
        self.submissions()?.reserve(cp.clone(), latest_nonce, None)
    }

    /// Moves `cp`, `reservation`'s live checkpoint, to `nonce`, the next, when finalized history shows one of the
    /// superseded calls it keeps consumed the reserved one; `None` when it keeps none, or another call consumed it.
    /// Error cases:
    /// - the consumption is not final, or the parent, authority or nonce checks fail
    pub(super) async fn after_superseded_consumer(
        &self,
        cp: &Checkpoint,
        reservation: &Reservation,
        nonce: u64,
    ) -> anyhow::Result<Option<Reservation>> {
        if reservation.superseded_calls.is_empty() {
            return Ok(None);
        }
        let Some(anchor) = self.consumed_by_superseded(reservation).await? else { return Ok(None) };
        self.reserve_after_revert(cp, nonce, anchor).await.map(Some)
    }

    /// Returns the finalized block that shows a superseded call consumed `reservation`'s nonce. Returns `None` when
    /// `reservation` keeps no superseded call, or when another call consumed the nonce. A superseded call may land
    /// after another relayer posted the reservation's own checkpoint. So the next checkpoint over that checkpoint
    /// looks for a superseded consumer before it looks for the reservation's own call.
    /// Error cases:
    /// - the consumption is not final, the store took the superseded checkpoint, or a read fails
    pub(super) async fn consumed_by_superseded(&self, reservation: &Reservation) -> anyhow::Result<Option<B256>> {
        if reservation.superseded_calls.is_empty() {
            return Ok(None);
        }
        let (anchor, final_nonce, consumed_block, tx) = self.find_consumer(reservation).await?;
        if !self.superseded_consumer(reservation, &tx, anchor).await? {
            return Ok(None);
        }
        self.recheck_consumer(anchor, final_nonce, consumed_block).await?;
        Ok(Some(anchor))
    }

    /// Returns whether `tx`, the finalized consumer of `reservation`'s nonce at `anchor`, is one of the superseded
    /// calls the reservation keeps. Each is a send of a checkpoint the vault refuses for good, so the store at the
    /// anchor lacks that checkpoint (`took`).
    /// Error cases:
    /// - it is such a call and the store holds its checkpoint, or a read fails
    async fn superseded_consumer(
        &self,
        reservation: &Reservation,
        tx: &TransactionRequest,
        anchor: B256,
    ) -> anyhow::Result<bool> {
        let input = tx.input.unique_input()?.context("nonce consumer has no checkpoint calldata")?;
        if !reservation.superseded_calls.contains(&keccak256(input)) {
            return Ok(false);
        }
        let consumer = self.decode_consumer(tx)?;
        ensure!(!self.took(&consumer, anchor).await?, "the vault took superseded checkpoint {}", consumer.seq);
        Ok(true)
    }

    /// Returns whether the store at the block `anchor` holds `call`'s checkpoint. The store may instead hold the same
    /// seq under a later epoch, as it holds a link signed again there. A call signed under an earlier epoch never
    /// commits once the vault has moved past that epoch.
    /// Error cases:
    /// - a read fails
    async fn took(&self, call: &Checkpoint, anchor: B256) -> anyhow::Result<bool> {
        let seq = call.seq;
        if !self.stored_at(seq, anchor).await? {
            return Ok(false);
        }
        let at = BlockId::hash_canonical(anchor);
        let stored = self.call(store::address(self.domain.vault), checkpointEpochAtCall { seq }.abi_encode(), at);
        let stored = checkpointEpochAtCall::abi_decode_returns(&stored.await?)?;
        Ok(call.v3.as_ref().map_or(0, |v3| v3.epoch) >= stored)
    }

    /// Whether the store at the block `anchor` holds a checkpoint at `seq`.
    /// Error cases:
    /// - the read fails
    async fn stored_at(&self, seq: u64, anchor: B256) -> anyhow::Result<bool> {
        let call = hasCheckpointAtCall { seq }.abi_encode();
        let stored = self.call(store::address(self.domain.vault), call, BlockId::hash_canonical(anchor)).await?;
        Ok(hasCheckpointAtCall::abi_decode_returns(&stored)?)
    }

    /// Whether `block` refuses `cp` for good: its time is past the stamp by more than the store's tolerance and the
    /// checkpoint covers other than exactly the store's interval cap, as the start read it, which the store takes
    /// however old its stamp, or its signer epoch is past the checkpoint's. A checkpoint that covers more than the cap
    /// is refused for good too: the store never takes it, and the sequencer rebuilds the links its chain lacks
    /// (`sequencer::checkpoints::rebuild`).
    /// Error cases:
    /// - the block has no time, or a read at it fails
    async fn refuses(&self, cp: &Checkpoint, block: &Block) -> anyhow::Result<bool> {
        let v3 = cp.v3.as_ref().context("only a v3 checkpoint carries a stamp")?;
        ensure!(block.header.timestamp > 0, "the checkpoint RPC's block {} has no time", block.header.number);
        let at = BlockId::hash_canonical(block.header.hash);
        let store = store::address(self.domain.vault);
        let tolerance =
            stampToleranceCall::abi_decode_returns(&self.call(store, stampToleranceCall {}.abi_encode(), at).await?)?;
        let vault = Address::from(self.domain.vault.0);
        let epoch = signerEpochCall::abi_decode_returns(&self.call(vault, signerEpochCall {}.abi_encode(), at).await?)?;
        let stale = u128::from(v3.stamp) + u128::from(tolerance) * 1000 < u128::from(block.header.timestamp) * 1000;
        let interval = cp.parent.and_then(|parent| parent.interval_to(cp.seq));
        let full = self.max_interval.is_some_and(|max| interval == Some(max));
        let over = self.max_interval.is_some_and(|max| interval.is_some_and(|interval| interval > max));
        Ok((stale && !full) || over || v3.epoch < epoch)
    }
}
