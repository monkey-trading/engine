//! Checkpoint relaying through an operator-funded transaction RPC. The RPC cannot forge enclave
//! commitments. Reads currently trust this endpoint's canonical chain; RPC quorum is separate.

use std::future::IntoFuture;
use std::path::Path;
use std::time::Duration;

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::{Address, Bytes};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::SolCall;
use alloy::transports::http::reqwest::redirect::Policy;
use alloy::transports::http::reqwest::{Certificate, Client};
use anyhow::{Context, anyhow, ensure};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::checkpoints::{Observation, RegistryOperator, View};
use crate::config::{CheckpointSection, FinalityTag, redact};
use crate::custody::BalanceQuorum;
use crate::log::CheckpointDomain;

mod authority;
mod chain;
mod observation;
mod schedule;
mod strikes;
mod submission;
mod takeover;
mod times;
use crate::checkpoints::rpc::submission::SubmissionStore;
#[cfg(test)]
pub(super) use observation::missed_posting;
pub(crate) use submission::Superseded;

sol! {
    function checkpointSigner() external view returns (address);
    function hasCheckpoint() external view returns (bool);
    function latestSeq() external view returns (uint64);
    function depositCount() external view returns (uint256);
    function signerEpoch() external view returns (uint64);
    function signerAtEpoch(uint64 epoch) external view returns (address);
    function signerPqAtEpoch(uint64 epoch) external view returns (bytes32);
    function withdrawalsPaused() external view returns (bool);
    function totalWithdrawn() external view returns (uint256);
    function totalDeposited() external view returns (uint256);
    function depositedThrough(uint256 id) external view returns (uint256);
    function usedNonces(address account, uint64 nonce) external view returns (bool);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
    function checkpointRoots(uint64 seq) external view returns (bytes32);
    function checkpointSignerAt(uint64 seq) external view returns (address);
    function checkpointEpochAt(uint64 seq) external view returns (uint64);
    function distributionsPaid() external view returns (uint256);
    function usdc() external view returns (address);
    function balanceOf(address account) external view returns (uint256);
    function exitStartedAt() external view returns (uint64);
    function exitSeq() external view returns (uint64);
    function currentRelease() external view returns (bytes32);
    function releaseGeneration() external view returns (uint64);
    function syncedRelease() external view returns (bytes32);
    function registry() external view returns (address);
    function rotationEnabled() external view returns (bool);
    function lastCheckpointAt() external view returns (uint64);
    function pendingElection()
        external
        view
        returns (uint64 epoch, address candidate, address adminKey, bytes32 adminPqKeyId, bytes32 release, uint64 effectiveAt);
    function operatorInEffect() external view returns (address candidate, address adminKey, bytes32 adminPqKeyId, bytes32 release, uint64 since);
    function namedOperator() external view returns (address candidate, address adminKey, bytes32 adminPqKeyId, bytes32 release, uint64 since);
    function pendingPromotion() external view returns (bool);
    // A struct return with dynamic members is offset-prefixed on the wire; a named struct return
    // decodes it, a flat tuple does not.
    struct HandoverSourceReturn {
        address candidate;
        bytes32 release;
        string apiHostname;
        string handoverEndpoint;
    }
    function handoverSource() external view returns (HandoverSourceReturn memory source);
    struct CandidateReturn {
        address adminKey;
        bytes32 adminPqKeyId;
        address enclave;
        uint256 bond;
        bytes32 release;
        uint64 registration;
        string apiHostname;
        string handoverEndpoint;
    }
    function candidateOf(address candidate) external view returns (CandidateReturn memory);
    function parameters()
        external
        view
        returns (
            uint64 epochLength,
            uint64 finalityMargin,
            uint16 eligibilityBps,
            uint16 quorumBps,
            uint16 maxCandidates,
            uint256 minSelfBond,
            uint64 livenessTimeout
        );
}

pub(crate) struct CheckpointRpc {
    client: RpcClient,
    /// The endpoint URL and key in every form, kept only to scrub them from errors.
    redactions: Vec<String>,
    domain: CheckpointDomain,
    token: Address,
    relayer: Address,
    timeout: Duration,
    finality_tag: BlockNumberOrTag,
    confirmations: u64,
    submissions: Option<SubmissionStore>,
    /// The custody providers' view of the relayer's balance, when its gas is watched.
    balances: Option<BalanceQuorum>,
    /// The store's interval cap, as the start read it through the custody quorum; `None` for a store with none.
    max_interval: Option<u64>,
}

/// Why a standby takes over: the vault's latest accepted checkpoint — the anchor the published
/// log must extend — and the signer the vault recorded there, whose later published checkpoints
/// the copy keeps. A cut's `takeover.json` marker holds these fields (`standby::cut`), so an
/// interrupted finalization repairs on restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Takeover {
    pub seq: u64,
    pub root: String,
    pub signer: engine_core::types::AccountId,
}

impl CheckpointRpc {
    /// Builds a client and checks existing nonce storage without requests or filesystem writes.
    /// Error cases:
    /// - the URL/certificates/client or an existing submission reservation is invalid
    pub fn new(
        cfg: &CheckpointSection,
        domain: CheckpointDomain,
        token: Address,
        finality: FinalityTag,
        confirmations: u64,
        log_dir: &Path,
        signer: engine_core::types::AccountId,
    ) -> anyhow::Result<Self> {
        let mut client = Self::read_only(cfg, domain, token, finality, confirmations)?;
        client.submissions = Some(SubmissionStore::pending(log_dir, domain, cfg.relayer, signer)?);
        Ok(client)
    }

    /// Builds an audit client without opening or trusting any local posting journal.
    /// Error cases:
    /// - URL, certificate, or HTTP client construction fails
    pub(crate) fn read_only(
        cfg: &CheckpointSection,
        domain: CheckpointDomain,
        token: Address,
        finality: FinalityTag,
        confirmations: u64,
    ) -> anyhow::Result<Self> {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()?;
        let http = Client::builder()
            // A provider can refuse a request without one, and the client sends none by default.
            .user_agent(concat!("engine-checkpoints/", env!("CARGO_PKG_VERSION")))
            .tls_certs_only(roots)
            // A redirect would leave the origin the attested config fixes, carrying the key with it.
            .redirect(Policy::none())
            .build()?;
        let client = crate::rpc_transport::bounded_client(http, cfg.rpc_url.expose()?);
        Ok(Self {
            client,
            redactions: cfg.rpc_url.redactions()?,
            domain,
            token,
            relayer: cfg.relayer,
            timeout: cfg.rpc_timeout,
            finality_tag: match finality {
                FinalityTag::Latest => BlockNumberOrTag::Latest,
                FinalityTag::Safe => BlockNumberOrTag::Safe,
                FinalityTag::Finalized => BlockNumberOrTag::Finalized,
            },
            confirmations,
            submissions: None,
            balances: None,
            max_interval: None,
        })
    }

    /// Watches the relayer's balance through the custody providers.
    pub(crate) fn with_balance_quorum(mut self, balances: BalanceQuorum) -> Self {
        self.balances = Some(balances);
        self
    }

    /// Takes the store's interval cap, `None` for a store with none, which decides whether a stale checkpoint is
    /// refused for good (`supersede`).
    pub(crate) fn with_max_interval(mut self, max_interval: Option<u64>) -> Self {
        self.max_interval = max_interval;
        self
    }

    /// Grants posting access only to clients constructed with a durable reservation store.
    /// Error cases:
    /// - the client was constructed for read-only audit
    fn submissions(&self) -> anyhow::Result<&SubmissionStore> {
        self.submissions.as_ref().context("read-only checkpoint client cannot access posting reservations")
    }

    /// Whether the vault's registry has rotation on at `at`; a vault with no registry has none.
    /// Error cases:
    /// - an RPC call or decoding fails
    async fn rotation_at(&self, at: BlockId) -> anyhow::Result<bool> {
        let vault = Address::from(self.domain.vault.0);
        let registry = registryCall::abi_decode_returns(&self.call(vault, registryCall {}.abi_encode(), at).await?)?;
        if registry.is_zero() {
            return Ok(false);
        }
        Ok(rotationEnabledCall::abi_decode_returns(
            &self.call(registry, rotationEnabledCall {}.abi_encode(), at).await?,
        )?)
    }

    /// The API hostname `candidate`, or else the candidate the registry names as the operator,
    /// registered, at `at`.
    /// Error cases:
    /// - an RPC call or decoding fails, or the vault has no registry
    async fn hostname_at(&self, at: BlockId, candidate: Option<Address>) -> anyhow::Result<String> {
        let vault = Address::from(self.domain.vault.0);
        let registry = registryCall::abi_decode_returns(&self.call(vault, registryCall {}.abi_encode(), at).await?)?;
        ensure!(!registry.is_zero(), "the vault follows no operator registry");
        // The operator the vault names, not the one in effect: a promoted standby's release moves
        // at once, while its key waits out the notice.
        let candidate = match candidate {
            Some(candidate) => candidate,
            None => {
                let named = self.call(registry, namedOperatorCall {}.abi_encode(), at).await?;
                namedOperatorCall::abi_decode_returns(&named)?.candidate
            }
        };
        Ok(candidateOfCall::abi_decode_returns(
            &self.call(registry, candidateOfCall { candidate }.abi_encode(), at).await?,
        )?
        .apiHostname)
    }

    /// The operator the vault's registry names in effect at the pinned block of a finalized
    /// observation, while rotation is off; `None` while rotation is on, when elections move the key,
    /// or for a vault that follows no registry.
    /// Error cases:
    /// - the observation is not finalized and pinned, or an RPC call or decoding fails
    /// - the seating time passes `i64` milliseconds
    pub(crate) async fn registry_operator_at(&self, at: &Observation) -> anyhow::Result<Option<RegistryOperator>> {
        ensure!(at.view == View::Finalized, "the registry's operator requires a finalized observation");
        let evidence =
            at.lifecycle.as_ref().context("the registry's operator requires a pinned canonical observation")?;
        let block = BlockId::hash_canonical(evidence.block_hash);
        let vault = Address::from(self.domain.vault.0);
        let registry = registryCall::abi_decode_returns(&self.call(vault, registryCall {}.abi_encode(), block).await?)?;
        if registry.is_zero()
            || rotationEnabledCall::abi_decode_returns(
                &self.call(registry, rotationEnabledCall {}.abi_encode(), block).await?,
            )?
        {
            return Ok(None);
        }
        let in_effect = operatorInEffectCall::abi_decode_returns(
            &self.call(registry, operatorInEffectCall {}.abi_encode(), block).await?,
        )?;
        let since = i64::try_from(in_effect.since)
            .ok()
            .and_then(|seconds| seconds.checked_mul(1000))
            .context("the registry's seating time is out of range")?;
        let admin_key = engine_core::types::AccountId(in_effect.adminKey.0.0);
        let admin_pq_key_id = (!in_effect.adminPqKeyId.is_zero()).then_some(in_effect.adminPqKeyId);
        Ok(Some(RegistryOperator { admin_key, admin_pq_key_id, since }))
    }

    /// Executes a read at one canonical block hash.
    /// Error cases:
    /// - transport, timeout, EVM, or canonical-block errors
    async fn call(&self, to: Address, input: Vec<u8>, block: BlockId) -> anyhow::Result<Bytes> {
        self.deadline(
            self.client.request("eth_call", (TransactionRequest::default().to(to).input(input.into()), block)),
        )
        .await
    }

    /// Bounds requests and redacts transport credentials from their errors.
    /// Error cases:
    /// - transport failure or timeout
    async fn deadline<T, E>(&self, future: impl IntoFuture<Output = Result<T, E>>) -> anyhow::Result<T>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        match timeout(self.timeout, future.into_future()).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(anyhow!("checkpoint RPC failed: {}", redact(&error.to_string(), &self.redactions))),
            Err(_) => Err(anyhow!("checkpoint RPC timed out")),
        }
    }
}

#[cfg(test)]
mod tests;
