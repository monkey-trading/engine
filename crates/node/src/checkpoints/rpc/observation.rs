//! Canonical block-pinned collateral, payout, and checkpoint-authority reads.

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::{Address, U64, U256};
use alloy::rpc::types::Block;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::Fixed;
use futures_util::{StreamExt, TryStreamExt, stream};

use crate::checkpoints::rpc::authority::NotAccepted;
use crate::checkpoints::rpc::{
    CheckpointRpc, balanceOfCall, checkpointEpochAtCall, checkpointRootsCall, checkpointSignerAtCall,
    checkpointSignerCall, currentReleaseCall, depositCountCall, depositedThroughCall, distributionsPaidCall,
    hasCheckpointAtCall, hasCheckpointCall, latestSeqCall, releaseGenerationCall, signerAtEpochCall, signerEpochCall,
    signerPqAtEpochCall, syncedReleaseCall, totalDepositedCall, totalWithdrawnCall, usdcCall, usedNoncesCall,
    withdrawalsPausedCall,
};
use crate::checkpoints::store::{StoredCheckpoint, checkpointAtCall};
use crate::checkpoints::{
    APPROVAL_PAGE_SIZE, AcceptedCheckpoint, ApprovalId, ApprovalStatus, CurrentRelease, LifecycleEvidence, Observation,
    VaultState, View,
};
use crate::custody::usdc_to_fixed;

/// Nonce-use reads a page keeps in flight at once.
const CLAIM_READS_IN_FLIGHT: usize = 16;

/// What `CheckpointRpc::latest_record` says when the store's read at a block misses the posting that the vault's read
/// at the same block saw, which the next read settles.
const MISSED_POSTING: &str = "has no record in the same block's reads";

/// Whether `error`, from a read of the vault's latest state, is only `latest_record` missing a posting.
#[cfg(test)]
pub(crate) fn missed_posting(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains(MISSED_POSTING)
}

impl CheckpointRpc {
    /// Samples one canonical block and pins every lifecycle and collateral read to its hash.
    /// Error cases:
    /// - ancestry, deployment, token, page bounds, RPC responses, or numeric conversions fail
    pub(super) async fn read_observation(&self, view: View, approvals: &[ApprovalId]) -> anyhow::Result<Observation> {
        ensure!(approvals.len() <= APPROVAL_PAGE_SIZE, "approval query exceeds page size");
        let chain_id: u64 = self.deadline(self.client.request::<_, U64>("eth_chainId", ())).await?.to();
        ensure!(chain_id == self.domain.chain_id, "checkpoint endpoint is on another chain");
        let block = self.pinned_block(view).await?;
        let at = BlockId::hash_canonical(block.header.hash);
        let vault = Address::from(self.domain.vault.0);
        let token = usdcCall::abi_decode_returns(&self.call(vault, usdcCall {}.abi_encode(), at).await?)?;
        ensure!(token == self.token, "checkpoint vault holds another token");
        let signer = checkpointSignerCall::abi_decode_returns(
            &self.call(vault, checkpointSignerCall {}.abi_encode(), at).await?,
        )?;
        let has =
            hasCheckpointCall::abi_decode_returns(&self.call(vault, hasCheckpointCall {}.abi_encode(), at).await?)?;
        let checkpoint = if has {
            let seq = latestSeqCall::abi_decode_returns(&self.call(vault, latestSeqCall {}.abi_encode(), at).await?)?;
            let record = self.latest_record(seq, at).await?;
            Some((seq, format!("{:#x}", record.root)))
        } else {
            None
        };
        let balance = balanceOfCall::abi_decode_returns(
            &self.call(token, balanceOfCall { account: vault }.abi_encode(), at).await?,
        )?;
        let deposits =
            depositCountCall::abi_decode_returns(&self.call(vault, depositCountCall {}.abi_encode(), at).await?)?;
        let deposited =
            totalDepositedCall::abi_decode_returns(&self.call(vault, totalDepositedCall {}.abi_encode(), at).await?)?;
        let distributions_paid = distributionsPaidCall::abi_decode_returns(
            &self.call(vault, distributionsPaidCall {}.abi_encode(), at).await?,
        )?;
        let signer = engine_core::types::AccountId(signer.into());
        let signer_epoch =
            signerEpochCall::abi_decode_returns(&self.call(vault, signerEpochCall {}.abi_encode(), at).await?)?;
        ensure!(signer_epoch > 0, "vault signer epoch is zero");
        let withdrawals_paused = withdrawalsPausedCall::abi_decode_returns(
            &self.call(vault, withdrawalsPausedCall {}.abi_encode(), at).await?,
        )?;
        let paid =
            totalWithdrawnCall::abi_decode_returns(&self.call(vault, totalWithdrawnCall {}.abi_encode(), at).await?)?;
        let statuses = self.read_claims(at, approvals).await?;
        let lifecycle = LifecycleEvidence {
            height: block.header.number,
            block_hash: block.header.hash,
            signer,
            signer_epoch,
            withdrawals_paused,
            total_withdrawn: usdc_to_fixed(paid).context("vault paid total exceeds Fixed")?,
            checkpoint_seq: checkpoint.as_ref().map(|value| value.0),
            checkpoint_root: checkpoint.as_ref().map(|value| value.1.clone()),
            approvals: statuses,
        };
        Ok(Observation {
            view,
            state: VaultState {
                height: block.header.number,
                signer,
                checkpoint,
                balance: usdc_to_fixed(balance).context("vault balance exceeds Fixed")?,
                deposits: u64::try_from(deposits).context("vault deposit count exceeds u64")?,
                deposited: usdc_to_fixed(deposited).context("vault deposited total exceeds Fixed")?,
                distributions_paid: usdc_to_fixed(distributions_paid).context("distributions paid exceed Fixed")?,
            },
            lifecycle: Some(lifecycle),
        })
    }

    /// The checkpoint store's record of `seq`, the vault's latest, read in one call at `at`: the latest root comes from
    /// it, never from the vault's `latestRoot`, since a node answering its newest block from its live state can give two
    /// reads at one block two states, and the vault's two getters would then name two checkpoints. A posted seq's record
    /// never changes.
    /// Error cases:
    /// - the read fails, or the record names no signer: the read missed the posting the seq's read saw
    pub(super) async fn latest_record(&self, seq: u64, at: BlockId) -> anyhow::Result<StoredCheckpoint> {
        let store = crate::checkpoints::store::address(self.domain.vault);
        let read = self.call(store, checkpointAtCall { seq }.abi_encode(), at).await?;
        // A vault from before checkpoint v3 deploys no store at its CREATE nonce 2, which then answers nothing.
        let record = checkpointAtCall::abi_decode_returns(&read).with_context(|| {
            format!("decoding the checkpoint store's record of {seq}, at the vault's CREATE nonce 2")
        })?;
        ensure!(!record.signer.is_zero(), "the vault's latest checkpoint {seq} {MISSED_POSTING}");
        Ok(record)
    }

    /// The block `view` reads at: the latest, or the finality tag's block walked back `confirmations` parents.
    /// Error cases:
    /// - the RPC has no such block, or the ancestry is short or inconsistent
    pub(super) async fn pinned_block(&self, view: View) -> anyhow::Result<Block> {
        let tag = if view == View::Latest { BlockNumberOrTag::Latest } else { self.finality_tag };
        let tagged = self
            .deadline(self.client.request::<_, Option<Block>>("eth_getBlockByNumber", (tag, false)))
            .await?
            .context("checkpoint RPC has no finality block")?;
        // Follow immutable parent hashes from the exact sampled tag. A by-number read could
        // switch forks between requests and give an unconfirmed replacement the old tag's depth.
        let mut block = tagged;
        if view == View::Finalized {
            ensure!(block.header.number >= self.confirmations, "checkpoint chain has insufficient confirmation depth");
            for _ in 0..self.confirmations {
                let parent = self
                    .deadline(
                        self.client
                            .request::<_, Option<Block>>("eth_getBlockByHash", (block.header.parent_hash, false)),
                    )
                    .await?
                    .context("checkpoint confirmation ancestor is missing")?;
                ensure!(
                    parent.header.hash == block.header.parent_hash
                        && parent.header.number.checked_add(1) == Some(block.header.number),
                    "checkpoint confirmation ancestry is inconsistent"
                );
                block = parent;
            }
        }
        Ok(block)
    }

    /// The release id the vault names as holding the enclave's keys, at the exact canonical block of
    /// a finalized observation.
    /// Error cases:
    /// - the observation is not finalized and pinned, or the read fails
    pub(super) async fn read_current_release(&self, at: &Observation) -> anyhow::Result<CurrentRelease> {
        ensure!(at.view == View::Finalized, "the current release requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("the current release requires a pinned canonical observation")?;
        let (block, vault) = (BlockId::hash_canonical(evidence.block_hash), Address::from(self.domain.vault.0));
        let id = currentReleaseCall::abi_decode_returns(
            &self.call(vault, currentReleaseCall {}.abi_encode(), block).await?,
        )?;
        let generation = releaseGenerationCall::abi_decode_returns(
            &self.call(vault, releaseGenerationCall {}.abi_encode(), block).await?,
        )?;
        Ok(CurrentRelease { id: id.0, generation })
    }

    /// The release the vault's generation has folded, at the pinned block: key sealing waits for
    /// this to equal `currentRelease()`, so a key service never seals under a generation a later
    /// `syncRelease` would supersede.
    /// Error cases:
    /// - the observation is not finalized and pinned, or the RPC or decoding fails
    pub(super) async fn read_synced_release(&self, at: &Observation) -> anyhow::Result<[u8; 32]> {
        ensure!(at.view == View::Finalized, "the synced release requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("the synced release requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let vault = Address::from(self.domain.vault.0);
        let synced =
            syncedReleaseCall::abi_decode_returns(&self.call(vault, syncedReleaseCall {}.abi_encode(), block).await?)?;
        Ok(synced.0)
    }

    /// Reads immutable accepted metadata at the exact canonical block of a prior observation.
    /// Error cases:
    /// - no pinned lifecycle exists, metadata is absent, the block was orphaned, or RPC fails
    pub(super) async fn read_accepted_checkpoints(
        &self,
        at: &Observation,
        sequences: &[u64],
    ) -> anyhow::Result<Vec<AcceptedCheckpoint>> {
        ensure!(sequences.len() <= APPROVAL_PAGE_SIZE, "checkpoint authority query exceeds page size");
        ensure!(at.view == View::Finalized, "historical authority requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("checkpoint history requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let store = crate::checkpoints::store::address(self.domain.vault);
        let mut accepted = Vec::with_capacity(sequences.len());
        for seq in sequences {
            if at.state.checkpoint.as_ref().is_none_or(|(latest, _)| seq > latest) {
                return Err(NotAccepted("checkpoint is beyond the finalized anchor").into());
            }
            let has = hasCheckpointAtCall::abi_decode_returns(
                &self.call(store, hasCheckpointAtCall { seq: *seq }.abi_encode(), block).await?,
            )?;
            if !has {
                return Err(NotAccepted("checkpoint was not accepted by the vault").into());
            }
            let root = checkpointRootsCall::abi_decode_returns(
                &self.call(store, checkpointRootsCall { seq: *seq }.abi_encode(), block).await?,
            )?;
            let signer = checkpointSignerAtCall::abi_decode_returns(
                &self.call(store, checkpointSignerAtCall { seq: *seq }.abi_encode(), block).await?,
            )?;
            let signer_epoch = checkpointEpochAtCall::abi_decode_returns(
                &self.call(store, checkpointEpochAtCall { seq: *seq }.abi_encode(), block).await?,
            )?;
            ensure!(
                signer != Address::ZERO && signer_epoch > 0 && signer_epoch <= evidence.signer_epoch,
                "accepted checkpoint authority is invalid"
            );
            accepted.push(AcceptedCheckpoint {
                seq: *seq,
                root: format!("{root:#x}"),
                signer: engine_core::types::AccountId(signer.into()),
                signer_epoch,
            });
        }
        Ok(accepted)
    }

    /// What the checkpoint store keeps at `seq` at `at`'s pinned finalized block (`CheckpointStore.checkpointAt`).
    /// Error cases:
    /// - the observation is not finalized and pinned, or the read or decoding fails
    pub(super) async fn read_stored_checkpoint(
        &self,
        at: &Observation,
        seq: u64,
    ) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        use crate::checkpoints::store;
        ensure!(at.view == View::Finalized, "a stored checkpoint requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("a stored checkpoint requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let stored = self.call(store::address(self.domain.vault), checkpointAtCall { seq }.abi_encode(), block).await?;
        Ok(checkpointAtCall::abi_decode_returns(&stored)?)
    }

    /// Refuses a vault whose checkpoint store is not where the node posts to and reads from, its CREATE nonce 2
    /// (`store::address`), at `at`'s pinned finalized block.
    /// Error cases:
    /// - the observation is not pinned, the vault names no store, as one from before checkpoint v3, or another
    pub(crate) async fn check_store(&self, at: &Observation) -> anyhow::Result<()> {
        use crate::checkpoints::store::{self, checkpointStoreCall};
        let evidence = at.lifecycle.as_ref().context("the checkpoint store requires a pinned canonical observation")?;
        let (block, vault) = (BlockId::hash_canonical(evidence.block_hash), Address::from(self.domain.vault.0));
        let named = self
            .call(vault, checkpointStoreCall {}.abi_encode(), block)
            .await
            .and_then(|out| Ok(checkpointStoreCall::abi_decode_returns(&out)?))
            .context("the vault names no checkpoint store, as a vault from before checkpoint v3")?;
        let expected = store::address(self.domain.vault);
        ensure!(named == expected, "the vault's checkpoint store is at {named}, not at its CREATE nonce 2, {expected}");
        Ok(())
    }

    /// Whether a claim can prove against checkpoint `seq` at `at`'s pinned block: recorded in the
    /// epoch in force, whose signer is not retired, as the vault's claims check.
    /// Error cases:
    /// - no pinned lifecycle exists, the block was orphaned, or RPC fails
    pub(super) async fn read_claims_open(&self, at: &Observation, seq: u64) -> anyhow::Result<bool> {
        let evidence = at.lifecycle.as_ref().context("a claim's checkpoint requires a pinned canonical observation")?;
        if evidence.signer_retired() {
            return Ok(false);
        }
        let store = crate::checkpoints::store::address(self.domain.vault);
        let epoch = checkpointEpochAtCall::abi_decode_returns(
            &self
                .call(store, checkpointEpochAtCall { seq }.abi_encode(), BlockId::hash_canonical(evidence.block_hash))
                .await?,
        )?;
        Ok(epoch == evidence.signer_epoch)
    }

    /// Reads nonce use for a bounded page of approvals at `at`, a few requests at a time, in query
    /// order.
    /// Error cases:
    /// - the page exceeds its bound, the block was orphaned, or an RPC call or decoding fails
    pub(super) async fn read_claims(
        &self,
        at: BlockId,
        approvals: &[ApprovalId],
    ) -> anyhow::Result<Vec<ApprovalStatus>> {
        ensure!(approvals.len() <= APPROVAL_PAGE_SIZE, "approval query exceeds page size");
        stream::iter(approvals.iter().copied())
            .map(|approval| self.read_claim(at, approval))
            .buffered(CLAIM_READS_IN_FLIGHT)
            .try_collect()
            .await
    }

    /// Reads whether `approval`'s account nonce is used at `at`.
    /// Error cases:
    /// - the block was orphaned, or the RPC call or decoding fails
    async fn read_claim(&self, at: BlockId, approval: ApprovalId) -> anyhow::Result<ApprovalStatus> {
        let vault = Address::from(self.domain.vault.0);
        let call = usedNoncesCall { account: Address::from(approval.account.0), nonce: approval.nonce };
        let claimed = usedNoncesCall::abi_decode_returns(&self.call(vault, call.abi_encode(), at).await?)?;
        Ok(ApprovalStatus { approval, claimed })
    }

    /// Reads the running deposit total after deposit `count - 1` at a prior observation's block.
    /// Error cases:
    /// - no pinned lifecycle exists, `count` is zero or beyond the observed deposits, or RPC fails
    pub(super) async fn read_deposited_through(&self, at: &Observation, count: u64) -> anyhow::Result<Fixed> {
        ensure!(at.view == View::Finalized, "deposit totals require a finalized observation");
        ensure!(count > 0 && count <= at.state.deposits, "deposit total is outside the observed deposits");
        let evidence = at.lifecycle.as_ref().context("deposit totals require a pinned canonical observation")?;
        let vault = Address::from(self.domain.vault.0);
        let total = depositedThroughCall::abi_decode_returns(
            &self
                .call(
                    vault,
                    depositedThroughCall { id: U256::from(count - 1) }.abi_encode(),
                    BlockId::hash_canonical(evidence.block_hash),
                )
                .await?,
        )?;
        usdc_to_fixed(total).context("vault deposited total exceeds Fixed")
    }

    /// Authenticates payout signers independently of the epoch that accepted their proof root.
    /// Error cases:
    /// - an epoch is absent/future, the canonical block was orphaned, or RPC fails
    pub(super) async fn read_epoch_signers(
        &self,
        at: &Observation,
        epochs: &[u64],
    ) -> anyhow::Result<Vec<engine_core::types::AccountId>> {
        ensure!(epochs.len() <= APPROVAL_PAGE_SIZE, "signer epoch query exceeds page size");
        ensure!(at.view == View::Finalized, "signer history requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("signer history requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let vault = Address::from(self.domain.vault.0);
        let mut signers = Vec::with_capacity(epochs.len());
        for epoch in epochs {
            ensure!(*epoch > 0 && *epoch <= evidence.signer_epoch, "signer epoch is outside finalized history");
            let signer = signerAtEpochCall::abi_decode_returns(
                &self.call(vault, signerAtEpochCall { epoch: *epoch }.abi_encode(), block).await?,
            )?;
            ensure!(signer != Address::ZERO, "vault has no signer for the requested epoch");
            signers.push(engine_core::types::AccountId(signer.into()));
        }
        Ok(signers)
    }

    /// The PQ key id of each of `epochs` at `at`'s finalized block, in query order: zero for an epoch the vault
    /// records no ML-DSA key for.
    /// Error cases:
    /// - the page exceeds its bound, the observation is not finalized and pinned, an epoch is outside its
    ///   history, or a read fails, as on a vault that predates the signer pair
    pub(super) async fn read_epoch_pq_ids(&self, at: &Observation, epochs: &[u64]) -> anyhow::Result<Vec<[u8; 32]>> {
        ensure!(epochs.len() <= APPROVAL_PAGE_SIZE, "signer epoch query exceeds page size");
        ensure!(at.view == View::Finalized, "signer history requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("signer history requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let vault = Address::from(self.domain.vault.0);
        let mut ids = Vec::with_capacity(epochs.len());
        for epoch in epochs {
            ensure!(*epoch > 0 && *epoch <= evidence.signer_epoch, "signer epoch is outside finalized history");
            let call = signerPqAtEpochCall { epoch: *epoch }.abi_encode();
            let id = signerPqAtEpochCall::abi_decode_returns(&self.call(vault, call, block).await?)
                .context("the vault's signerPqAtEpoch, which a vault from before the signer pair lacks")?;
            ids.push(id.0);
        }
        Ok(ids)
    }

    /// The signer epoch the vault recorded each of `sequences` under at `at`'s finalized block, in query order:
    /// zero for a seq it took no checkpoint at; a few reads at a time.
    /// Error cases:
    /// - the page exceeds its bound, the observation is not finalized and pinned, or a read fails
    pub(super) async fn read_checkpoint_epochs(&self, at: &Observation, sequences: &[u64]) -> anyhow::Result<Vec<u64>> {
        ensure!(sequences.len() <= APPROVAL_PAGE_SIZE, "checkpoint epoch query exceeds page size");
        ensure!(at.view == View::Finalized, "checkpoint epochs require a finalized observation");
        let evidence = at.lifecycle.as_ref().context("checkpoint epochs require a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let store = crate::checkpoints::store::address(self.domain.vault);
        stream::iter(sequences.iter().copied())
            .map(|seq| async move {
                let call = checkpointEpochAtCall { seq }.abi_encode();
                Ok::<_, anyhow::Error>(checkpointEpochAtCall::abi_decode_returns(
                    &self.call(store, call, block).await?,
                )?)
            })
            .buffered(CLAIM_READS_IN_FLIGHT)
            .try_collect()
            .await
    }
}
