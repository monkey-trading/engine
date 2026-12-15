//! The vault through an EVM JSON-RPC endpoint: the chain id and the vault's token, the head and
//! the tagged block, block headers, deposit logs, and the vault's deposit count, each request
//! under a deadline, and every method a standard one.
//! Errors never carry the endpoint URL, which may hold an API key. TLS trusts only the root
//! certificates compiled into this binary, never the host-supplied store, and config validation
//! refuses plain HTTP off this machine, so the host cannot forge answers in transit.
//!
//! The quorum reader compares these answers across independent providers before the watcher
//! uses them. Configured provider independence remains an operator responsibility.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::{Address, B256, Bytes, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::{Block, Filter, Header, Log, TransactionRequest};
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use alloy::transports::RpcError;
use alloy::transports::http::reqwest::redirect::Policy;
use alloy::transports::http::reqwest::{Certificate, Client};
use anyhow::{Context, anyhow, bail};
use tokio::time::timeout;
use tracing::debug;

use crate::config::{EvmCustodySection, FinalityTag, SecretUrl, redact};
use crate::custody::chain::BlockLink;
use crate::custody::evm::{
    BlockRef, Finality, GovernanceRecord, PostedHead, StakingEvent, VaultDeposit, VaultIdentity, VaultReader,
    VaultRecord,
};

// The vault's ABI, as `contracts/src/Vault.sol` declares it.
sol! {
    event Deposited(uint256 indexed id, address indexed account, address indexed from, uint256 amount);
    event HouseDeposited(uint256 indexed id, address indexed from, uint256 amount);
    event SurplusBooked(uint256 indexed id, uint256 amount);
    function depositCount() external view returns (uint256);
    function depositRecords(uint256 id) external view returns (address payer, uint96 amount);
    function depositAccounts(uint256 id) external view returns (address account);
    function usdc() external view returns (address);
    function signerEpoch() external view returns (uint64);
}

// The LogHeads companion contract's ABI, as `contracts/src/LogHeads.sol` declares it (#541).
sol! {
    function heads(uint64 epoch) external view returns (uint64 seq, bytes32 link, uint64 signedAt, uint64 boundBlock, uint64 postedAt);
}

// The staking contract's mirrorable events, as `contracts/src/Staking.sol` declares them, and the getters that
// bind the mirrored contracts to one another: the registry's staking contract and schedule, and a schedule's
// registry, as `OperatorRegistry.sol` and `OperatorSchedule.sol` declare them.
sol! {
    event Staked(address indexed account, uint256 amount);
    event UnstakeCompleted(address indexed account, uint256 amount);
    event Slashed(
        address indexed account,
        address indexed slasher,
        address recipient,
        uint256 amount,
        uint256 unstaking,
        uint256 bond
    );
    function staking() external view returns (address);
    function registry() external view returns (address);
    function schedule() external view returns (address);
}

mod decode;
pub(super) use decode::decode_count;
mod record;
mod staking;

/// Historical vault events cannot authenticate a trader's funding address.
pub(super) mod legacy {
    use alloy::sol;
    sol! {
        event Deposited(uint256 indexed id, address indexed account, uint256 amount);
    }
}

pub struct VaultRpc {
    client: RpcClient,
    /// The endpoint URL and key in every form, kept only to scrub them from errors.
    redactions: Vec<String>,
    vault: Address,
    /// The staking contract whose events mirror into the engine; `None` without one.
    staking: Option<Address>,
    /// The operator registry whose events mirror with the staking contract's; `None` without one.
    registry: Option<Address>,
    /// The registry's schedule, whose rotation sets and turns mirror with them; `None` without one.
    schedule: Option<Address>,
    /// The vote contract over the schedule, whose passed proposals mirror with them; `None` without one.
    vote: Option<Address>,
    /// The fault proof contract over the vault, whose proven faults mirror with them; `None` without one.
    fault_proof: Option<Address>,
    finality_tag: BlockNumberOrTag,
    withdrawal_finality_tag: BlockNumberOrTag,
    rpc_timeout: Duration,
}

/// Explicit RPC-content inconsistency, distinct from an unavailable transport.
#[derive(Debug)]
pub(super) struct InvalidRpcResponse;

impl fmt::Display for InvalidRpcResponse {
    /// Formats the content failure without carrying an endpoint credential.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("inconsistent RPC response")
    }
}

impl std::error::Error for InvalidRpcResponse {}

/// Validates an explicit RPC header response against its requested height.
/// Error cases:
/// - the successful response is null or names another height
pub(super) fn decode_header(header: Option<Header>, number: u64) -> anyhow::Result<BlockLink> {
    let header = header.ok_or(InvalidRpcResponse).with_context(|| format!("the RPC has no block {number}"))?;
    if header.number != number {
        return Err(anyhow::Error::new(InvalidRpcResponse)
            .context(format!("asked for block {number}, got block {}", header.number)));
    }
    Ok(BlockLink { number, hash: header.hash, parent_hash: header.parent_hash, timestamp: header.timestamp })
}

impl VaultReader for VaultRpc {
    /// The chain id the endpoint serves and the token the vault holds; no token when nothing
    /// answers at the vault address, as on the wrong chain.
    /// Error cases:
    /// - a request fails or times out, or a non-empty answer does not decode as an address
    async fn identity(&self) -> anyhow::Result<VaultIdentity> {
        let chain_id = self.deadline("eth_chainId", self.client.request::<_, U64>("eth_chainId", ())).await?.to();
        let out = self.call(usdcCall {}.abi_encode(), BlockId::latest()).await.context("reading the vault's token")?;
        let token = if out.is_empty() {
            None
        } else {
            Some(usdcCall::abi_decode_returns(&out).context("decoding the vault's token")?)
        };
        Ok(VaultIdentity { chain_id, token })
    }

    /// The head and its timestamp, and the block at the finality tag.
    /// Error cases:
    /// - a request fails or times out, or the endpoint has no head
    async fn finality(&self) -> anyhow::Result<Finality> {
        self.read_finality(self.finality_tag).await
    }

    /// The distinct tag that releases principal for withdrawals.
    async fn withdrawal_finality(&self) -> anyhow::Result<Finality> {
        self.read_finality(self.withdrawal_finality_tag).await
    }

    /// The headers of blocks `from..=to`, read in one JSON-RPC batch.
    /// Error cases:
    /// - the batch fails or times out, or a block is missing or answers for another height
    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        let mut batch = self.client.new_batch();
        let waiters = (from..=to)
            .map(|number| {
                batch.add_call::<_, Option<Header>>("eth_getBlockByNumber", &(BlockNumberOrTag::Number(number), false))
            })
            .collect::<Result<Vec<_>, _>>()
            .context("building the header batch")?;
        self.deadline("eth_getBlockByNumber batch", batch.send()).await?;
        let mut links = Vec::with_capacity(waiters.len());
        for (number, waiter) in (from..=to).zip(waiters) {
            let header = self.deadline("eth_getBlockByNumber", waiter).await?;
            links.push(decode_header(header, number)?);
        }
        Ok(links)
    }

    /// Every deposit log the vault emits, sorted by block and log index.
    /// Error cases:
    /// - the request fails or times out
    /// - a log is removed, lacks its position, or does not decode as a vault deposit
    async fn deposits(&self, from: u64, to: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        let filter = Filter::new()
            .address(self.vault)
            .event_signature(vec![
                Deposited::SIGNATURE_HASH,
                HouseDeposited::SIGNATURE_HASH,
                SurplusBooked::SIGNATURE_HASH,
                legacy::Deposited::SIGNATURE_HASH,
            ])
            .from_block(from)
            .to_block(to);
        let logs = self.deadline("eth_getLogs", self.client.request::<_, Vec<Log>>("eth_getLogs", (filter,))).await?;
        let mut deposits = logs.iter().map(|log| self.decode(log)).collect::<anyhow::Result<Vec<_>>>()?;
        deposits.sort_by_key(|d| (d.block, d.log_index));
        Ok(deposits)
    }

    /// `depositCount()` executed in block `at`, which the endpoint must hold as canonical. A node
    /// that does not have that block, holds it off its canonical chain, or has pruned its state,
    /// errors.
    /// Error cases:
    /// - the call fails or times out, or the result does not decode (see `decode_count`)
    async fn deposit_count(&self, at: BlockRef) -> anyhow::Result<u64> {
        let out =
            self.call(depositCountCall {}.abi_encode(), BlockId::hash_canonical(at.hash)).await.with_context(|| {
                format!("reading depositCount at block {}; the endpoint must serve past state", at.number)
            })?;
        decode_count(&out)
    }

    /// `depositRecords(id)` and `depositAccounts(id)`, each executed in block `at`, which the endpoint must
    /// hold as canonical.
    /// Error cases:
    /// - a call fails or times out, or its result does not decode
    async fn deposit_record(&self, at: BlockRef, id: u64) -> anyhow::Result<VaultRecord> {
        let (block, id) = (BlockId::hash_canonical(at.hash), U256::from(id));
        let out = self.call(depositRecordsCall { id }.abi_encode(), block).await.context("reading a deposit record")?;
        let record = depositRecordsCall::abi_decode_returns(&out).context("decoding a deposit record")?;
        let out =
            self.call(depositAccountsCall { id }.abi_encode(), block).await.context("reading a deposit's account")?;
        let account = depositAccountsCall::abi_decode_returns(&out).context("decoding a deposit's account")?;
        Ok(VaultRecord { payer: record.payer, units: U256::from(record.amount.to::<u128>()), account })
    }

    /// The staking contract the configured registry records as the one it deployed, read in the
    /// canonical block `at`; `None` where the registry has no code yet, before its deployment.
    /// Error cases:
    /// - no registry is configured, the call fails or times out, or a non-empty answer does not
    ///   decode as an address
    async fn registry_staking(&self, at: BlockRef) -> anyhow::Result<Option<Address>> {
        let registry = self.registry.context("no registry is configured")?;
        let request = TransactionRequest::default().to(registry).input(stakingCall {}.abi_encode().into());
        let out: Bytes = self
            .deadline("eth_call", self.client.request("eth_call", (request, BlockId::hash_canonical(at.hash))))
            .await
            .context("reading the registry's staking contract")?;
        if out.is_empty() {
            return Ok(None);
        }
        Ok(Some(stakingCall::abi_decode_returns(&out).context("decoding the registry's staking contract")?))
    }

    /// The schedule the configured registry names, read in the canonical block `at`.
    /// Error cases:
    /// - no registry is configured, the call fails or times out, or the answer does not decode
    async fn registry_schedule(&self, at: BlockRef) -> anyhow::Result<Address> {
        let registry = self.registry.context("no registry is configured")?;
        let request = TransactionRequest::default().to(registry).input(scheduleCall {}.abi_encode().into());
        let out: Bytes = self
            .deadline("eth_call", self.client.request("eth_call", (request, BlockId::hash_canonical(at.hash))))
            .await
            .context("reading the registry's schedule")?;
        scheduleCall::abi_decode_returns(&out).context("decoding the registry's schedule")
    }

    /// The registry the configured schedule records, read in the canonical block `at`; `None`
    /// where the schedule has no code yet.
    /// Error cases:
    /// - no schedule is configured, the call fails or times out, or a non-empty answer does not
    ///   decode as an address
    async fn schedule_registry(&self, at: BlockRef) -> anyhow::Result<Option<Address>> {
        let schedule = self.schedule.context("no schedule is configured")?;
        let request = TransactionRequest::default().to(schedule).input(registryCall {}.abi_encode().into());
        let out: Bytes = self
            .deadline("eth_call", self.client.request("eth_call", (request, BlockId::hash_canonical(at.hash))))
            .await
            .context("reading the schedule's registry")?;
        if out.is_empty() {
            return Ok(None);
        }
        Ok(Some(registryCall::abi_decode_returns(&out).context("decoding the schedule's registry")?))
    }

    /// The contracts the configured schedule's governance record names in the canonical block `at` (`record`).
    async fn governance_record(&self, at: BlockRef) -> anyhow::Result<GovernanceRecord> {
        self.read_governance_record(at).await
    }

    /// `account`'s native balance in the canonical block `at`.
    /// Error cases:
    /// - the request fails or times out, or the endpoint does not hold that block as canonical
    async fn account_balance(&self, at: BlockRef, account: Address) -> anyhow::Result<U256> {
        self.deadline(
            "eth_getBalance",
            self.client.request::<_, U256>("eth_getBalance", (account, BlockId::hash_canonical(at.hash))),
        )
        .await
    }

    /// `data` called on the contract `to` and executed in the canonical block `at`, the vault's
    /// reads' way: by hash, so a node on another chain errors instead of answering for its own.
    /// Error cases:
    /// - the call fails, reverts, or times out, or the endpoint does not hold the block as canonical
    async fn contract_call(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let request = TransactionRequest::default().to(to).input(data.into());
        self.deadline("eth_call", self.client.request("eth_call", (request, BlockId::hash_canonical(at.hash)))).await
    }

    /// `contract_call`, but `None` where the call reverts.
    /// Error cases:
    /// - the call fails other than by a revert, or times out, or the endpoint does not hold the block as canonical
    async fn contract_call_or_revert(&self, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Option<Bytes>> {
        let request = TransactionRequest::default().to(to).input(data.into());
        self.deadline("eth_call", async {
            match self.client.request::<_, Bytes>("eth_call", (request, BlockId::hash_canonical(at.hash))).await {
                Ok(out) => Ok(Some(out)),
                // A contract with no such function and no fallback reverts, with no data; a provider that
                // lacks the block, or any other failure, is an error.
                Err(RpcError::ErrorResp(payload)) if payload.message.contains("revert") => Ok(None),
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// The runtime code at `address` in the canonical block `at`, by hash as `contract_call` reads.
    /// Error cases:
    /// - the request fails or times out, or the endpoint does not hold the block as canonical
    async fn contract_code(&self, at: BlockRef, address: Address) -> anyhow::Result<Bytes> {
        let code = self.client.request("eth_getCode", (address, BlockId::hash_canonical(at.hash)));
        self.deadline("eth_getCode", code).await
    }

    /// The newest posted log head for the vault's current signer epoch, both calls in the canonical
    /// block `at`; `None` before the epoch's first post.
    /// Error cases:
    /// - a call fails or times out, or an answer does not decode
    async fn log_head(&self, contract: Address, at: BlockRef) -> anyhow::Result<PostedHead> {
        let block = BlockId::hash_canonical(at.hash);
        let epoch = signerEpochCall::abi_decode_returns(
            &self.call(signerEpochCall {}.abi_encode(), block).await.context("reading the vault's signer epoch")?,
        )
        .context("decoding the vault's signer epoch")?;
        let request = TransactionRequest::default().to(contract).input(headsCall { epoch }.abi_encode().into());
        let out: Bytes = self.deadline("eth_call", self.client.request("eth_call", (request, block))).await?;
        let returned = headsCall::abi_decode_returns(&out).context("decoding the log-head contract's head")?;
        // Seq 0 is the unattested empty log: the contract initializes to it and nothing posts it.
        Ok(PostedHead { epoch, head: (returned.seq > 0).then_some((returned.seq, returned.link)) })
    }

    /// The head block's height and hash.
    /// Error cases:
    /// - the request fails or times out, or the endpoint has no head
    async fn latest_block(&self) -> anyhow::Result<(u64, B256)> {
        let header: Option<Header> = self
            .deadline(
                "eth_getBlockByNumber",
                self.client.request("eth_getBlockByNumber", (BlockNumberOrTag::Latest, false)),
            )
            .await?;
        let header = header.ok_or(InvalidRpcResponse).context("the RPC has no latest block")?;
        Ok((header.number, header.hash))
    }

    /// Every event the staking mirror reads over the range, in one log read (`staking`).
    async fn staking_events(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        self.ranged_staking_events(from, to.number).await
    }

    /// Every event the staking mirror reads, at each block by its hash (`staking`).
    async fn pinned_staking_events(&self, blocks: &[BlockRef]) -> anyhow::Result<Vec<StakingEvent>> {
        self.hash_pinned_staking_events(blocks).await
    }
}

impl VaultRpc {
    /// Reads a tag and the current head, each under the configured request deadline. The two
    /// are separate requests, and the chain can move between them — a reorg or revert can drop
    /// the head under a tag read a moment earlier, or the two requests can be answered from
    /// backends at different heights — so a pair whose tag names a block above its head is
    /// re-read once before it is returned for the quorum's contradiction check.
    /// Error cases:
    /// - a request fails or the provider has no head
    async fn read_finality(&self, tag: BlockNumberOrTag) -> anyhow::Result<Finality> {
        let mut answer = self.read_tag_and_head(tag).await?;
        if let Some(tagged) = answer.tagged.filter(|tagged| tagged.number > answer.head) {
            debug!(tagged = tagged.number, head = answer.head, "finality tag is above the head; re-reading the pair");
            answer = self.read_tag_and_head(tag).await?;
        }
        Ok(answer)
    }

    /// One tag read followed by one head read, with no consistency requirement between them.
    /// Error cases:
    /// - a request fails or the provider has no head
    async fn read_tag_and_head(&self, tag: BlockNumberOrTag) -> anyhow::Result<Finality> {
        let tagged = self
            .deadline(
                "eth_getBlockByNumber",
                self.client.request::<_, Option<Block>>("eth_getBlockByNumber", (tag, false)),
            )
            .await?;
        let head = self
            .deadline(
                "eth_getBlockByNumber",
                self.client.request::<_, Option<Block>>("eth_getBlockByNumber", (BlockNumberOrTag::Latest, false)),
            )
            .await?
            .context("the RPC has no latest block")?;
        Ok(Finality {
            head_support: None,
            head: head.header.number,
            head_time: head.header.timestamp,
            tagged: tagged.map(|block| BlockRef { number: block.header.number, hash: block.header.hash }),
        })
    }

    /// A client for the configured endpoint that trusts only the compiled-in TLS roots. It sends
    /// nothing until the watcher polls.
    /// Error cases:
    /// - the RPC URL is invalid, or the HTTP client cannot be built
    pub fn new(cfg: &EvmCustodySection, rpc_url: &SecretUrl, vault: Address) -> anyhow::Result<Self> {
        let url = rpc_url.expose()?;
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading the built-in TLS roots")?;
        let http = Client::builder()
            // A provider can refuse a request without one, and the client sends none by default.
            .user_agent(concat!("engine-custody/", env!("CARGO_PKG_VERSION")))
            .tls_certs_only(roots)
            // A redirect would leave the origin the attested config fixes, carrying the key with it.
            .redirect(Policy::none())
            .build()
            .context("building the RPC client")?;
        let client = RpcClient::new_http_with_client(http, url);
        Ok(VaultRpc {
            client,
            redactions: rpc_url.redactions()?,
            vault,
            staking: cfg.staking.as_ref().map(|staking| staking.contract),
            registry: cfg.staking.as_ref().map(|staking| staking.registry.contract),
            schedule: cfg.staking.as_ref().and_then(|staking| staking.registry.schedule),
            vote: cfg.staking.as_ref().and_then(|staking| staking.registry.vote.as_ref()).map(|vote| vote.contract),
            fault_proof: cfg
                .staking
                .as_ref()
                .and_then(|staking| staking.registry.fault_proof.as_ref())
                .map(|fault_proof| fault_proof.contract),
            withdrawal_finality_tag: match cfg.withdrawal_finality_tag {
                FinalityTag::Latest => BlockNumberOrTag::Latest,
                FinalityTag::Safe => BlockNumberOrTag::Safe,
                FinalityTag::Finalized => BlockNumberOrTag::Finalized,
            },
            finality_tag: match cfg.finality_tag {
                FinalityTag::Latest => BlockNumberOrTag::Latest,
                FinalityTag::Safe => BlockNumberOrTag::Safe,
                FinalityTag::Finalized => BlockNumberOrTag::Finalized,
            },
            rpc_timeout: cfg.rpc_timeout,
        })
    }

    /// A read-only call to the vault at `block`.
    /// Error cases:
    /// - the call fails, reverts, or times out
    async fn call(&self, input: Vec<u8>, block: BlockId) -> anyhow::Result<Bytes> {
        let request = TransactionRequest::default().to(self.vault).input(input.into());
        self.deadline("eth_call", self.client.request("eth_call", (request, block))).await
    }

    /// Awaits one RPC request under the configured timeout.
    /// Error cases:
    /// - the request times out or fails; the error text has the endpoint URL scrubbed out
    async fn deadline<T, E>(&self, method: &str, request: impl IntoFuture<Output = Result<T, E>>) -> anyhow::Result<T>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        match timeout(self.rpc_timeout, request.into_future()).await {
            Err(_) => bail!("{method} timed out after {:?}", self.rpc_timeout),
            Ok(Err(e)) => {
                let cause = anyhow::Error::new(e);
                let malformed = cause
                    .downcast_ref::<alloy::transports::TransportError>()
                    .is_some_and(|cause| cause.is_deser_error());
                let message = format!("{method} failed: {}", self.scrub(&format!("{cause:#}")));
                if malformed {
                    Err(anyhow::Error::new(InvalidRpcResponse).context(message))
                } else {
                    Err(anyhow!(message))
                }
            }
            Ok(Ok(value)) => Ok(value),
        }
    }

    /// `text` with the endpoint URL and its key redacted: transport errors quote the URL, and a
    /// provider's refusal can echo the key.
    fn scrub(&self, text: &str) -> String {
        redact(text, &self.redactions)
    }
}
