//! What a watcher reads of the chain, through the custody quorum: the vault's latest checkpoint, signer and
//! the posted log head at one block a strict majority agrees on, the vault's `CheckpointPosted` events over a
//! block range, and the signer of each epoch; and, for a watcher that proves, the reads and sends its proofs make
//! (`proofs`).

use std::collections::BTreeSet;

use alloy::primitives::{Address, B256};
use alloy::sol;
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;
use tracing::debug;

use crate::checkpoints::store::checkpointAtCall;
use crate::config::CustodySection;
use crate::custody::evm::{BlockRef, PostedCheckpoint, VaultReader};
use crate::custody::quorum::Quorum;
use crate::custody::rpc::VaultRpc;
use crate::custody::standby_keys::QuorumBlock;
use crate::handover::assigned::call;
use crate::log_heads::{Head, pq};
use crate::standby_key::chain::AgreedBlock;

// The vault's getters, as `contracts/src/Vault.sol` declares them.
sol! {
    function checkpointSigner() external view returns (address);
    function hasCheckpoint() external view returns (bool);
    function latestSeq() external view returns (uint64);
    function signerAtEpoch(uint64 epoch) external view returns (address);
}

/// What one agreed block shows of the vault and the log heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The agreed block.
    pub at: BlockRef,
    /// The block's time, in seconds.
    pub time: u64,
    /// The vault's checkpoint signer and its epoch.
    pub signer: AccountId,
    pub epoch: u64,
    /// The vault's latest checkpoint, `(seq, root)`; `None` too where the block's reads straddle the posting of
    /// `seq` (`WatchReader::observe`).
    pub latest: Option<(u64, B256)>,
    /// The newest head the LogHeads contract holds for the epoch, `(seq, link)`.
    pub head: Option<(u64, B256)>,
    /// The highest block a strict majority holds final by the withdrawal finality tag.
    pub finalized: Option<BlockRef>,
}

/// The custody providers, read as a quorum for the watcher.
pub(crate) struct WatchReader<R = VaultRpc> {
    quorum: Quorum<R>,
    vault: Address,
    log_heads: Address,
    chain_id: u64,
}

impl WatchReader<VaultRpc> {
    /// Builds the clients without touching the network; `log_heads` is the LogHeads contract.
    /// Error cases:
    /// - EVM custody without its `[custody.evm]` section, fewer than three providers, or `vault` or a client
    ///   does not parse
    pub(crate) fn connect(cfg: &CustodySection, log_heads: Address) -> anyhow::Result<Self> {
        Self::connect_as(cfg, log_heads, "watch")
    }

    /// `connect`, its quorum's alerts naming `name`, so another process's reads keep episodes of their own.
    /// Error cases:
    /// - as `connect`'s
    pub(crate) fn connect_as(cfg: &CustodySection, log_heads: Address, name: &'static str) -> anyhow::Result<Self> {
        let evm = cfg.evm.as_ref().context("a watcher reads the chain through [custody.evm]")?;
        let vault: Address = cfg.vault.parse().context("custody.vault")?;
        let quorum = Quorum::connect(evm, vault)?.named(name, false);
        Ok(Self { quorum, vault, log_heads, chain_id: cfg.chain_id })
    }
}

impl WatchReader<VaultRpc> {
    /// The vault the watcher reads.
    pub(crate) fn vault(&self) -> Address {
        self.vault
    }

    /// The custody chain's id.
    pub(crate) fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// The logs `filter` matches, as every provider that answers gives them, one after another: for logs whose bytes
    /// the caller checks against a hash it read through the quorum, so one provider that leaves a log out cannot hide it
    /// while another serves it.
    /// Error cases:
    /// - no provider answers
    pub(crate) async fn logs(&self, filter: &alloy::rpc::types::Filter) -> anyhow::Result<Vec<alloy::rpc::types::Log>> {
        let (mut logs, mut failures, mut answered) = (Vec::new(), Vec::new(), false);
        for (name, provider) in &self.quorum.providers {
            match provider.logs(filter).await {
                Ok(read) => (logs, answered) = ([logs, read].concat(), true),
                Err(e) => failures.push(format!("{name}: {e:#}")),
            }
        }
        anyhow::ensure!(answered, "no provider read the logs: {}", failures.join("; "));
        Ok(logs)
    }
}

impl<R: VaultReader + Send + Sync> WatchReader<R> {
    /// Admits the providers that serve the vault's chain, as `observe` does first, for a reader that reads contracts
    /// with no observation of its own.
    /// Error cases:
    /// - the providers serve another chain or hold no vault, or have no quorum on their identity
    pub(crate) async fn admit(&self) -> anyhow::Result<()> {
        let identity = self.quorum.identity().await?;
        ensure!(
            identity.chain_id == self.chain_id,
            "the custody quorum serves chain {}, not {}",
            identity.chain_id,
            self.chain_id
        );
        ensure!(identity.token.is_some(), "no vault answers on the custody quorum's chain");
        Ok(())
    }

    /// The vault and log heads at the latest block a strict majority agrees on. The latest root is the store's record
    /// at the latest seq, which never changes once posted, so two reads that straddle a new block, as a node answering
    /// its newest block from its live state gives, cannot pair one checkpoint's seq with another's root; a seq whose
    /// record the second read does not hold yet shows no latest checkpoint.
    /// Error cases:
    /// - the providers serve another chain or hold no vault, or have no quorum on the block, the head or a
    ///   call
    pub(crate) async fn observe(&self) -> anyhow::Result<Observed> {
        self.admit().await?;
        let (posted, at) = self.quorum.posted_head(self.log_heads).await?;
        let block = QuorumBlock::at(&self.quorum, at).await?;
        let signer = call(&block, "watch_signer", self.vault, checkpointSignerCall {}).await?;
        let has = call(&block, "watch_has_checkpoint", self.vault, hasCheckpointCall {}).await?;
        let latest = match has {
            true => {
                let seq = call(&block, "watch_latest_seq", self.vault, latestSeqCall {}).await?;
                let store = crate::checkpoints::store::address(AccountId(self.vault.0.0));
                let record = call(&block, "watch_latest_root", store, checkpointAtCall { seq }).await?;
                if record.signer.is_zero() {
                    debug!(seq, "the vault's latest seq has no record in the same block's read yet");
                }
                (!record.signer.is_zero()).then_some((seq, record.root))
            }
            false => None,
        };
        let finalized = self.quorum.withdrawal_finality().await?.tagged;
        Ok(Observed {
            at,
            time: block.time(),
            signer: AccountId(signer.into()),
            epoch: posted.epoch,
            latest,
            head: posted.head,
            finalized,
        })
    }

    /// The vault's `CheckpointPosted` events over blocks `from..=to.number`, in chain order.
    /// Error cases:
    /// - the providers have no quorum on the range
    pub(crate) async fn checkpoints(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<PostedCheckpoint>> {
        self.quorum.checkpoints(from, to).await
    }

    /// The agreed header of block `number`.
    /// Error cases:
    /// - the providers have no quorum on the header
    pub(crate) async fn block(&self, number: u64) -> anyhow::Result<BlockRef> {
        let header = crate::custody::quorum::last_header(self.quorum.headers(number, number).await?, number)?;
        Ok(BlockRef { number, hash: header.hash })
    }

    /// What the vault's checkpoint store keeps at `seq`, at the agreed block `at`.
    /// Error cases:
    /// - the providers have no quorum on the block or the read
    pub(crate) async fn stored(
        &self,
        at: BlockRef,
        seq: u64,
    ) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        use crate::checkpoints::store;
        let block = QuorumBlock::at(&self.quorum, at).await?;
        let store = store::address(AccountId(self.vault.0.0));
        call(&block, "watch_stored_checkpoint", store, checkpointAtCall { seq }).await
    }

    /// The verdict on `head`, signer epoch `epoch`'s newest posted head at the agreed block `at`, under `key`, the
    /// ML-DSA key held for the epoch's signer (`log_heads::pq::verdict`): whether its ML-DSA half verifies.
    /// Error cases:
    /// - as `log_heads::pq::verdict`
    pub(crate) async fn head_verdict(
        &self,
        at: BlockRef,
        (epoch, (seq, link)): (u64, (u64, B256)),
        key: Option<&PqPublicKey>,
    ) -> anyhow::Result<pq::Verdict> {
        let block = QuorumBlock::at(&self.quorum, at).await?;
        pq::verdict(&block, (self.log_heads, self.vault), (epoch, Head { seq, link }), key).await
    }

    /// The signer of each of epochs `1..=epoch` at the agreed block `at`: every key that may have sealed a
    /// command or signed a checkpoint of this vault's log.
    /// Error cases:
    /// - the providers have no quorum on a read
    pub(crate) async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        let block = QuorumBlock::at(&self.quorum, at).await?;
        let mut signers = BTreeSet::new();
        for epoch in 1..=epoch {
            let signer = call(&block, "watch_signer_epoch", self.vault, signerAtEpochCall { epoch }).await?;
            signers.insert(AccountId(signer.into()));
        }
        Ok(signers)
    }
}

mod availability;
mod proofs;
mod vote;

#[cfg(test)]
mod tests;
