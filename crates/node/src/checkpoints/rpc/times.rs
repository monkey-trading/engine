//! The checkpoint store's times for a checkpoint: when its challenge window ends and when it stops being young.

use alloy::eips::BlockId;
use alloy::primitives::{Address, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;

use crate::checkpoints::rpc::{CheckpointRpc, exitSeqCall, exitStartedAtCall};
use crate::checkpoints::store::{self, challengeWindowCall, latestPastWindowCall, payableFromCall, uncappedFromCall};
use crate::checkpoints::{CheckpointTimes, LifecycleEvidence, Observation, TIMES_PER_READ};

impl CheckpointRpc {
    /// The times of the checkpoints at `seqs` the store holds at `at`'s pinned block, in query order: a seq it holds
    /// no checkpoint at reads as zero and is left out.
    /// Error cases:
    /// - more seqs than one read takes, the block was orphaned, or an RPC call or its decoding fails
    pub(super) async fn read_checkpoint_times(
        &self,
        at: &LifecycleEvidence,
        seqs: &[u64],
    ) -> anyhow::Result<Vec<CheckpointTimes>> {
        anyhow::ensure!(seqs.len() <= TIMES_PER_READ, "checkpoint times query exceeds its bound");
        let block = BlockId::hash_canonical(at.block_hash);
        let mut times = Vec::with_capacity(seqs.len());
        for &seq in seqs {
            let payable_from = self.payable_at(seq, block).await?;
            if payable_from == 0 {
                continue;
            }
            let answer = self.call(store::address(self.domain.vault), uncappedFromCall { seq }.abi_encode(), block);
            let uncapped_from = seconds(uncappedFromCall::abi_decode_returns(&answer.await?)?)?;
            times.push(CheckpointTimes { seq, payable_from, uncapped_from });
        }
        Ok(times)
    }

    /// When the challenge window of checkpoint `seq` ends, at `at`'s pinned block.
    /// Error cases:
    /// - no pinned lifecycle exists, the block was orphaned, an RPC call or its decoding fails, or the store holds
    ///   no checkpoint at `seq`
    pub(super) async fn read_payable_from(&self, at: &Observation, seq: u64) -> anyhow::Result<u64> {
        let evidence = at.lifecycle.as_ref().context("a checkpoint's times require a pinned canonical observation")?;
        let payable_from = self.payable_at(seq, BlockId::hash_canonical(evidence.block_hash)).await?;
        anyhow::ensure!(payable_from != 0, "the checkpoint store holds no checkpoint at seq {seq}");
        Ok(payable_from)
    }

    /// The seq of the checkpoint the vault's exit proves against at `at`'s pinned block: the vault's `exitSeq` once
    /// the exit has started, before it the store's `latestPastWindow`, which the exit would freeze.
    /// Error cases:
    /// - no pinned lifecycle exists, the block was orphaned, or an RPC call or its decoding fails
    pub(super) async fn read_exit_checkpoint(&self, at: &Observation) -> anyhow::Result<Option<u64>> {
        let evidence =
            at.lifecycle.as_ref().context("the exit's checkpoint requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let vault = Address::from(self.domain.vault.0);
        let started = self.call(vault, exitStartedAtCall {}.abi_encode(), block).await?;
        if exitStartedAtCall::abi_decode_returns(&started)? != 0 {
            let seq = self.call(vault, exitSeqCall {}.abi_encode(), block).await?;
            return Ok(Some(exitSeqCall::abi_decode_returns(&seq)?));
        }
        let store = store::address(self.domain.vault);
        let past = self.call(store, latestPastWindowCall {}.abi_encode(), block).await?;
        let past = latestPastWindowCall::abi_decode_returns(&past)?;
        Ok(past.found.then_some(past.seq))
    }

    /// The latest settled checkpoint at `at`'s pinned block, with its root (`latestPastWindow`): past its window with no
    /// hold on it or an earlier one, so no strike can refuse it, as a strike refuses only checkpoints that are not
    /// settled; none before the first.
    /// Error cases:
    /// - the observation pins no block, or the RPC call or its decoding fails
    pub(crate) async fn read_past_window(&self, at: &Observation) -> anyhow::Result<Option<(u64, String)>> {
        let evidence = at.lifecycle.as_ref().context("the past-window read requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let past = self.call(store::address(self.domain.vault), latestPastWindowCall {}.abi_encode(), block).await?;
        let past = latestPastWindowCall::abi_decode_returns(&past)?;
        Ok(past.found.then(|| (past.seq, format!("{:#x}", past.root))))
    }

    /// The store's `challengeWindow`, fixed at its deployment, at the latest block.
    /// Error cases:
    /// - the RPC call or its decoding fails
    pub(crate) async fn read_challenge_window(&self) -> anyhow::Result<std::time::Duration> {
        let call = challengeWindowCall {}.abi_encode();
        let answer = self.call(store::address(self.domain.vault), call, BlockId::latest()).await?;
        Ok(std::time::Duration::from_secs(challengeWindowCall::abi_decode_returns(&answer)?))
    }

    /// The store's `payableFrom(seq)` at `block`: zero for a seq it holds no checkpoint at.
    /// Error cases:
    /// - the RPC call or its decoding fails, or the time exceeds `u64`
    async fn payable_at(&self, seq: u64, block: BlockId) -> anyhow::Result<u64> {
        let answer = self.call(store::address(self.domain.vault), payableFromCall { seq }.abi_encode(), block).await?;
        seconds(payableFromCall::abi_decode_returns(&answer)?)
    }
}

/// A store time, a `uint256` of Unix seconds, as `u64`.
/// Error cases:
/// - it exceeds `u64`
fn seconds(time: U256) -> anyhow::Result<u64> {
    u64::try_from(time).context("checkpoint store time exceeds u64")
}
