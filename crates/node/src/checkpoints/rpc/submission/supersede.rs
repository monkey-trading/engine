//! A checkpoint the vault refuses for good, and the reservation that hands its nonce to the next checkpoint.
//!
//! The checkpoint store refuses a stamp more than its tolerance from the block's time and an epoch that is not the
//! vault's current one. Block time and the signer epoch only rise, so once the finalized block's time is past a
//! checkpoint's stamp by more than the tolerance, or its epoch past the checkpoint's, while the store at that block
//! lacks the checkpoint, no later block can take it, and none before the finalized one took it. Only then is it
//! superseded: marked so in its reservation before anything else hears of it, after which the next checkpoint,
//! signed over the same parent, takes its nonce.

use alloy::eips::BlockId;
use alloy::primitives::Address;
use alloy::rpc::types::Block;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};

use crate::checkpoints::View;
use crate::checkpoints::rpc::submission::Reservation;
use crate::checkpoints::rpc::{CheckpointRpc, hasCheckpointAtCall, signerEpochCall};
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
        let at = BlockId::hash_canonical(finalized.header.hash);
        let accepted = hasCheckpointAtCall::abi_decode_returns(
            &self.call(store::address(self.domain.vault), hasCheckpointAtCall { seq: cp.seq }.abi_encode(), at).await?,
        )?;
        Ok(!accepted && self.refuses(cp, &finalized).await?)
    }

    /// Whether `block` refuses `cp` for good: its time is past the stamp by more than the store's tolerance, or its
    /// signer epoch past the checkpoint's.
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
        Ok(stale || v3.epoch < epoch)
    }
}
