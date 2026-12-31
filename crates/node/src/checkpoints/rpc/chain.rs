//! The checkpoint chain over the transaction RPC: each read and post delegated to the reader or submission that
//! makes it.

use alloy::eips::BlockId;
use alloy::primitives::{Address, U256};
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::types::Millis;

use crate::checkpoints::rpc::{CheckpointRpc, exitStartedAtCall, handoverSourceCall, registryCall};
use crate::checkpoints::{
    AcceptedCheckpoint, ApprovalId, ApprovalStatus, CheckpointChain, CheckpointTimes, CurrentRelease, HandoverSource,
    LifecycleEvidence, Observation, ScheduledTurn, VaultState, View,
};
use crate::log::Checkpoint;

impl CheckpointChain for CheckpointRpc {
    fn max_interval(&self) -> Option<u64> {
        self.max_interval
    }

    fn reserved_checkpoint(&self) -> anyhow::Result<Option<Checkpoint>> {
        // A superseded reservation holds no live work: the vault refuses its checkpoint for good, a recovery's
        // outstanding work leaves it once a checkpoint over its parent follows, and its nonce passes on as posting does.
        Ok(self
            .submissions()?
            .read()?
            .filter(|reservation| !reservation.superseded)
            .map(|reservation| reservation.checkpoint))
    }

    /// Reads checkpoint state and collateral from one pinned canonical block.
    /// Error cases:
    /// - the endpoint is on the wrong chain or token, or an RPC/decoding error occurs
    async fn state(&self, view: View) -> anyhow::Result<VaultState> {
        Ok(self.read_observation(view, &[]).await?.state)
    }

    async fn observe(&self, view: View, approvals: &[ApprovalId]) -> anyhow::Result<Observation> {
        self.read_observation(view, approvals).await
    }

    async fn accepted_checkpoints(
        &self,
        at: &Observation,
        sequences: &[u64],
    ) -> anyhow::Result<Vec<AcceptedCheckpoint>> {
        self.read_accepted_checkpoints(at, sequences).await
    }

    async fn claims_open(&self, at: &Observation, seq: u64) -> anyhow::Result<bool> {
        self.read_claims_open(at, seq).await
    }

    async fn checkpoint_times(&self, at: &LifecycleEvidence, seqs: &[u64]) -> anyhow::Result<Vec<CheckpointTimes>> {
        self.read_checkpoint_times(at, seqs).await
    }

    async fn payable_from(&self, at: &Observation, seq: u64) -> anyhow::Result<Option<u64>> {
        self.read_payable_from(at, seq).await.map(Some)
    }

    async fn strikes(&self, from: Option<u64>, span: u64) -> anyhow::Result<crate::checkpoints::strikes::Strikes> {
        self.read_strikes(from, span).await
    }

    async fn retired(&self) -> anyhow::Result<Option<crate::checkpoints::strikes::Retired>> {
        self.read_retired().await
    }

    async fn exit_checkpoint(&self, at: &Observation) -> anyhow::Result<Option<u64>> {
        self.read_exit_checkpoint(at).await
    }

    async fn epoch_signers(
        &self,
        at: &Observation,
        epochs: &[u64],
    ) -> anyhow::Result<Vec<engine_core::types::AccountId>> {
        self.read_epoch_signers(at, epochs).await
    }

    async fn epoch_pq_ids(&self, at: &Observation, epochs: &[u64]) -> anyhow::Result<Vec<[u8; 32]>> {
        self.read_epoch_pq_ids(at, epochs).await
    }

    async fn checkpoint_epochs(&self, at: &Observation, sequences: &[u64]) -> anyhow::Result<Vec<u64>> {
        self.read_checkpoint_epochs(at, sequences).await
    }

    async fn deposited_through(&self, at: &Observation, count: u64) -> anyhow::Result<engine_core::Fixed> {
        self.read_deposited_through(at, count).await
    }

    async fn current_release(&self, at: &Observation) -> anyhow::Result<CurrentRelease> {
        self.read_current_release(at).await
    }

    async fn scheduled_turn(&self, at: &Observation, now_ms: Millis) -> anyhow::Result<Option<ScheduledTurn>> {
        self.read_scheduled_turn(at, now_ms).await
    }

    async fn turn_order(&self, at: &Observation, turn: u64) -> anyhow::Result<Vec<HandoverSource>> {
        self.read_turn_order(at, turn).await
    }

    async fn reassignments(&self, turns: std::ops::Range<u64>) -> anyhow::Result<Vec<crate::checkpoints::Assigned>> {
        self.read_reassignments(turns).await
    }

    async fn handover_source_at(
        &self,
        at: &Observation,
        candidate: engine_core::types::AccountId,
    ) -> anyhow::Result<Option<HandoverSource>> {
        self.read_handover_source(at, candidate).await
    }

    async fn superseded_members(&self, at: &Observation, turn: u64) -> anyhow::Result<Vec<HandoverSource>> {
        self.read_superseded_members(at, turn).await
    }

    fn reads_release_fold(&self) -> bool {
        true
    }

    async fn synced_release(&self, at: &Observation) -> anyhow::Result<[u8; 32]> {
        self.read_synced_release(at).await
    }

    async fn claims(&self, at: &LifecycleEvidence, approvals: &[ApprovalId]) -> anyhow::Result<Vec<ApprovalStatus>> {
        self.read_claims(BlockId::hash_canonical(at.block_hash), approvals).await
    }

    /// Reads the vault's exit start at the latest block.
    /// Error cases:
    /// - an RPC call or decoding fails
    async fn exit_started(&self) -> anyhow::Result<bool> {
        let vault = Address::from(self.domain.vault.0);
        let input = exitStartedAtCall {}.abi_encode();
        let started = exitStartedAtCall::abi_decode_returns(&self.call(vault, input, BlockId::latest()).await?)?;
        Ok(started != 0)
    }

    /// The relayer's balance in the highest block the custody providers agree is final.
    /// Error cases:
    /// - the custody providers have no quorum on it
    async fn relayer_balance(&self) -> anyhow::Result<Option<U256>> {
        match &self.balances {
            Some(balances) => balances.balance(self.relayer).await.map(Some),
            None => Ok(None),
        }
    }

    /// Reads whether the vault's registry has rotation on, at the latest block; a vault with no
    /// registry set reads `false`.
    /// Error cases:
    /// - an RPC call or decoding fails
    async fn rotation_enabled(&self) -> anyhow::Result<bool> {
        self.rotation_at(BlockId::latest()).await
    }

    /// Reads the registry's rotation switch at the pinned block of a finalized observation.
    /// Error cases:
    /// - the observation is not finalized and pinned, or an RPC call or decoding fails
    async fn rotation_enabled_at(&self, at: &Observation) -> anyhow::Result<bool> {
        ensure!(at.view == View::Finalized, "the rotation switch requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("the rotation switch requires a pinned canonical observation")?;
        self.rotation_at(BlockId::hash_canonical(evidence.block_hash)).await
    }

    /// The handover source the vault's registry recorded when the election in effect was made.
    /// Error cases:
    /// - an RPC call or decoding fails, or the vault has no registry
    async fn handover_source(&self) -> anyhow::Result<HandoverSource> {
        let vault = Address::from(self.domain.vault.0);
        let at = BlockId::latest();
        let registry = registryCall::abi_decode_returns(
            &self.call(vault, registryCall {}.abi_encode(), at).await.context("reading the vault's registry")?,
        )
        .context("decoding the vault's registry")?;
        ensure!(!registry.is_zero(), "the vault follows no operator registry");
        let raw = self
            .call(registry, handoverSourceCall {}.abi_encode(), at)
            .await
            .context("reading the registry's handover source")?;
        let source = handoverSourceCall::abi_decode_returns(&raw).context("decoding the registry's handover source")?;
        Ok(HandoverSource {
            candidate: engine_core::types::AccountId(source.candidate.0.0),
            release: source.release.0,
            api_hostname: source.apiHostname,
            handover_endpoint: source.handoverEndpoint,
        })
    }

    /// The API hostname the candidate the registry names as the operator in effect registered, at
    /// the latest block.
    /// Error cases:
    /// - an RPC call or decoding fails, or the vault has no registry
    async fn operator_hostname(&self) -> anyhow::Result<String> {
        self.hostname_at(BlockId::latest(), None).await
    }

    /// The same registered hostname at the pinned block of a finalized observation.
    /// Error cases:
    /// - the observation is not finalized and pinned, or an RPC call or decoding fails
    async fn operator_hostname_at(&self, at: &Observation) -> anyhow::Result<String> {
        ensure!(at.view == View::Finalized, "the registered hostname requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("the registered hostname requires a pinned observation")?;
        self.hostname_at(BlockId::hash_canonical(evidence.block_hash), None).await
    }

    /// `candidate`'s registered hostname at the pinned block of a finalized observation.
    /// Error cases:
    /// - the observation is not finalized and pinned, or an RPC call or decoding fails
    async fn candidate_hostname_at(
        &self,
        at: &Observation,
        candidate: engine_core::types::AccountId,
    ) -> anyhow::Result<String> {
        ensure!(at.view == View::Finalized, "the registered hostname requires a finalized observation");
        let evidence = at.lifecycle.as_ref().context("the registered hostname requires a pinned observation")?;
        self.hostname_at(BlockId::hash_canonical(evidence.block_hash), Some(Address::from(candidate.0))).await
    }

    async fn stored_checkpoint(
        &self,
        at: &Observation,
        seq: u64,
    ) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        self.read_stored_checkpoint(at, seq).await
    }

    /// Relays at a durable explicit nonce; only later canonical state reads confirm inclusion.
    /// Error cases:
    /// - authorization, reservation durability/ownership, or an RPC request fails
    async fn post(&self, cp: &Checkpoint) -> anyhow::Result<()> {
        self.post_reserved(cp).await
    }
}
