//! What the watcher reads of the chain, and how it walks the vault's `CheckpointPosted` events: a pass reads
//! the blocks after the last one every event of which matched, window by window, and the events of the blocks
//! the chain has not finalized are read again on the next pass, so a reorganisation drops what it undid.

use std::collections::BTreeSet;

use alloy::primitives::{Address, Bytes, U256};
use alloy::rpc::types::Filter;
use anyhow::{Context, bail};
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::custody::{BlockRef, Observed, PostedCheckpoint, Receipt, WatchReader};
pub(crate) use crate::log_heads::pq::Verdict as HeadVerdict;

/// The most windows one poll reads while it catches up on the vault's history.
pub(super) const MAX_WINDOWS_PER_POLL: usize = 16;

/// The chain reads the watcher makes, each at a block a strict majority of the custody providers agrees on.
pub(crate) trait WatchChain {
    /// The vault and log heads at the latest agreed block.
    /// Error cases:
    /// - the providers have no quorum, or serve another chain
    async fn observe(&self) -> anyhow::Result<Observed>;

    /// The vault's `CheckpointPosted` events over blocks `from..=to`, with the block `to` they are bound to, where
    /// `agreed` is the block the last read agreed on.
    /// Error cases:
    /// - the providers have no quorum on the range
    async fn checkpoints(
        &self,
        from: u64,
        to: u64,
        agreed: BlockRef,
    ) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)>;

    /// The agreed header of block `number`.
    /// Error cases:
    /// - the providers have no quorum on the header
    async fn header(&self, number: u64) -> anyhow::Result<BlockRef>;

    /// Every signer of epochs `1..=epoch` at the agreed block `at`.
    /// Error cases:
    /// - the providers have no quorum on a read
    async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>>;

    /// What the vault's checkpoint store keeps at `seq`, at the agreed block `at`.
    /// Error cases:
    /// - the providers have no quorum on the read
    async fn stored(&self, at: BlockRef, seq: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint>;

    /// Whether the ML-DSA half of `head`, signer epoch `epoch`'s newest posted head at `at`, verifies under `key`.
    /// Error cases:
    /// - a read fails, or the half cannot be checked (see `WatchReader::head_verdict`)
    async fn head_verdict(
        &self,
        at: BlockRef,
        head: (u64, (u64, B256)),
        key: Option<&PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict>;

    /// The return data of the view call `data` to `to`, voted at the agreed block `at` under `operation`.
    /// Error cases:
    /// - no quorum, or a chain that makes no proofs
    async fn view(&self, at: BlockRef, operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let _ = (at, operation, to, data);
        bail!("this chain makes no proofs")
    }

    /// `view`, with none where a strict majority of the providers answers that the call reverts.
    /// Error cases:
    /// - no quorum, or a chain that makes no proofs
    async fn view_or_revert(
        &self,
        at: BlockRef,
        operation: &'static str,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Option<Bytes>> {
        let _ = (at, operation, to, data);
        bail!("this chain makes no proofs")
    }

    /// The least `block.number` a contract reads in a transaction mined after the agreed block `at`, voted.
    /// Error cases:
    /// - no quorum, or a chain that makes no proofs
    async fn next_block_number(&self, at: BlockRef) -> anyhow::Result<u64> {
        let _ = at;
        bail!("this chain makes no proofs")
    }

    /// The ETH balance of `account`, voted at the agreed block `at`.
    /// Error cases:
    /// - no quorum, or a chain that makes no proofs
    async fn balance(&self, at: BlockRef, account: Address) -> anyhow::Result<U256> {
        let _ = (at, account);
        bail!("this chain makes no proofs")
    }

    /// The contract called and the input of each transaction that emitted a log `filter` matches, and of each call to
    /// `contract` one that did not call it itself made, and whether a strict majority of the providers read in full.
    /// Error cases:
    /// - no provider answers, or a chain that makes no proofs
    async fn emitting_inputs(
        &self,
        filter: &Filter,
        contract: Address,
    ) -> anyhow::Result<(Vec<(Option<Address>, Bytes)>, bool)> {
        let _ = (filter, contract);
        bail!("this chain makes no proofs")
    }

    /// How many transactions `account` has had mined, voted at the agreed block `at`.
    /// Error cases:
    /// - no strict majority, or a chain that makes no proofs
    async fn mined_nonce(&self, at: BlockRef, account: Address) -> anyhow::Result<u64> {
        let _ = (at, account);
        bail!("this chain makes no proofs")
    }

    /// The gas `data` sent from `from` to `to` would take at the latest block.
    /// Error cases:
    /// - no provider estimates it, or a chain that makes no proofs
    async fn estimate_gas(&self, from_to: (Address, Address), data: Bytes) -> anyhow::Result<u64> {
        let _ = (from_to, data);
        bail!("this chain makes no proofs")
    }

    /// The gas price and the suggested priority fee, in wei.
    /// Error cases:
    /// - no provider answers, or a chain that makes no proofs
    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        bail!("this chain makes no proofs")
    }

    /// Sends the signed transaction `raw`.
    /// Error cases:
    /// - every provider refuses it, or a chain that makes no proofs
    async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<()> {
        let _ = raw;
        bail!("this chain makes no proofs")
    }

    /// The receipt of transaction `hash`, none while it has not landed.
    /// Error cases:
    /// - no provider answers, or a chain that makes no proofs
    async fn receipt(&self, hash: B256) -> anyhow::Result<Option<Receipt>> {
        let _ = hash;
        bail!("this chain makes no proofs")
    }

    /// `data` sent from `from` to `to` with `gas`, simulated at the latest block: its return data, or its revert data.
    /// Error cases:
    /// - no provider runs it, or a chain that makes no proofs
    async fn simulate(
        &self,
        from_to: (Address, Address),
        data: Bytes,
        gas: u64,
    ) -> anyhow::Result<Result<Bytes, Bytes>> {
        let _ = (from_to, data, gas);
        bail!("this chain makes no proofs")
    }
}

impl WatchChain for WatchReader {
    /// See `WatchReader::observe`.
    async fn observe(&self) -> anyhow::Result<Observed> {
        WatchReader::observe(self).await
    }

    /// The window read, bound to the hash of its last block.
    async fn checkpoints(
        &self,
        from: u64,
        to: u64,
        agreed: BlockRef,
    ) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        let end = if to == agreed.number { agreed } else { self.block(to).await? };
        Ok((WatchReader::checkpoints(self, from, end).await?, end))
    }

    /// See `WatchReader::block`.
    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        self.block(number).await
    }

    /// See `WatchReader::signers`.
    async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        WatchReader::signers(self, at, epoch).await
    }

    /// See `WatchReader::stored`.
    async fn stored(&self, at: BlockRef, seq: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        WatchReader::stored(self, at, seq).await
    }

    /// See `WatchReader::head_verdict`.
    async fn head_verdict(
        &self,
        at: BlockRef,
        head: (u64, (u64, B256)),
        key: Option<&PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        WatchReader::head_verdict(self, at, head, key).await
    }

    /// See `WatchReader::view`.
    async fn view(&self, at: BlockRef, operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        WatchReader::view(self, at, operation, to, data).await
    }

    /// See `WatchReader::view_or_revert`.
    async fn view_or_revert(
        &self,
        at: BlockRef,
        operation: &'static str,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Option<Bytes>> {
        WatchReader::view_or_revert(self, at, operation, to, data).await
    }

    /// See `WatchReader::next_block_number`.
    async fn next_block_number(&self, at: BlockRef) -> anyhow::Result<u64> {
        WatchReader::next_block_number(self, at).await
    }

    /// See `WatchReader::balance`.
    async fn balance(&self, at: BlockRef, account: Address) -> anyhow::Result<U256> {
        WatchReader::balance(self, at, account).await
    }

    /// See `WatchReader::emitting_inputs`.
    async fn emitting_inputs(
        &self,
        filter: &Filter,
        contract: Address,
    ) -> anyhow::Result<(Vec<(Option<Address>, Bytes)>, bool)> {
        WatchReader::emitting_inputs(self, filter, contract).await
    }

    /// See `WatchReader::mined_nonce`.
    async fn mined_nonce(&self, at: BlockRef, account: Address) -> anyhow::Result<u64> {
        WatchReader::mined_nonce(self, at, account).await
    }

    /// See `WatchReader::estimate_gas`.
    async fn estimate_gas(&self, from_to: (Address, Address), data: Bytes) -> anyhow::Result<u64> {
        WatchReader::estimate_gas(self, from_to, data).await
    }

    /// See `WatchReader::fees`.
    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        WatchReader::fees(self).await
    }

    /// See `WatchReader::send_raw`.
    async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<()> {
        WatchReader::send_raw(self, raw).await
    }

    /// See `WatchReader::receipt`.
    async fn receipt(&self, hash: B256) -> anyhow::Result<Option<Receipt>> {
        WatchReader::receipt(self, hash).await
    }

    /// See `WatchReader::simulate`.
    async fn simulate(
        &self,
        from_to: (Address, Address),
        data: Bytes,
        gas: u64,
    ) -> anyhow::Result<Result<Bytes, Bytes>> {
        WatchReader::simulate(self, from_to, data, gas).await
    }
}

/// The walk over the vault's posted checkpoints.
pub(super) struct Scan {
    /// The last block before which every event matched and that the chain had finalized: a restart's start.
    settled_through: u64,
    /// The last block this pass has read, and the block it reads through.
    walked: u64,
    target: u64,
    /// The block the pass last read through, as the window that read it was bound to it: a pass that goes on after a
    /// poll first finds it still the chain's, or starts over.
    boundary: Option<BlockRef>,
    /// The events of the blocks after `settled_through` up to `walked`, in chain order.
    events: Vec<PostedCheckpoint>,
}

impl Scan {
    /// A walk whose first pass starts after block `settled_through`.
    pub(super) fn after(settled_through: u64) -> Self {
        Self { settled_through, walked: settled_through, target: settled_through, boundary: None, events: Vec::new() }
    }

    /// A walk that has read `events`, for tests of what is made of them.
    #[cfg(test)]
    pub(super) fn holding(events: Vec<PostedCheckpoint>) -> Self {
        Self { events, ..Self::after(0) }
    }

    /// The last block before which every event matched.
    pub(super) fn settled_through(&self) -> u64 {
        self.settled_through
    }

    /// The events this pass has read.
    pub(super) fn events(&self) -> &[PostedCheckpoint] {
        &self.events
    }

    /// The block the pass reads through.
    pub(super) fn target(&self) -> u64 {
        self.target
    }

    /// Whether the pass has read every block it set out to.
    pub(super) fn pass_done(&self) -> bool {
        self.walked >= self.target
    }

    /// Reads on, `range` blocks and at most `MAX_WINDOWS_PER_POLL` windows at a time, through the block the pass
    /// set out for, which is the latest agreed block `at` when a pass starts: a pass that has read its last block
    /// starts again after `settled_through`, so the blocks the chain has not finalized are read again.
    /// Error cases:
    /// - a window cannot be read
    pub(super) async fn read(&mut self, chain: &impl WatchChain, at: BlockRef, range: u64) -> anyhow::Result<()> {
        // A pass the last poll left unfinished goes on only while the block it read through is still the chain's: a
        // reorganisation there makes the events read so far another chain's.
        if let (false, Some(boundary)) = (self.pass_done(), self.boundary)
            && chain.header(boundary.number).await? != boundary
        {
            self.walked = self.target;
        }
        if self.pass_done() {
            self.walked = self.settled_through;
            self.target = at.number.max(self.settled_through);
            self.boundary = None;
            self.events.clear();
        }
        for _ in 0..MAX_WINDOWS_PER_POLL {
            if self.pass_done() {
                break;
            }
            let from = self.walked + 1;
            let to = self.target.min(from.saturating_add(range - 1));
            let (window, end) =
                chain.checkpoints(from, to, at).await.with_context(|| format!("blocks {from} to {to}"))?;
            self.events.extend(window);
            (self.walked, self.boundary) = (to, Some(end));
        }
        Ok(())
    }

    /// Advances `settled_through` over the blocks that are final, read, and hold only events `matched` accepts;
    /// whether it moved.
    pub(super) fn settle(&mut self, finalized: Option<u64>, matched: impl Fn(&PostedCheckpoint) -> bool) -> bool {
        let readable = self.walked.min(finalized.unwrap_or(0));
        let first_open = self.events.iter().filter(|event| !matched(event)).map(|event| event.block).min();
        let through = first_open.map_or(readable, |block| block.saturating_sub(1).min(readable));
        let moved = through > self.settled_through;
        self.settled_through = self.settled_through.max(through);
        moved
    }
}
