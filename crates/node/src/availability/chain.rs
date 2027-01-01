//! The `Availability` contract as the node reads it, at a block the custody quorum agrees on, and sends to it, through
//! the checkpoint endpoint from the availability relayer.

use std::future::IntoFuture;
use std::time::Duration;

use alloy::primitives::{Address, B256, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::{TransactionReceipt, TransactionRequest};
use alloy::sol;
use alloy::sol_types::SolCall;
use alloy::transports::http::reqwest::redirect::Policy;
use alloy::transports::http::reqwest::{Certificate, Client};
use anyhow::{Context, anyhow, bail};
use tokio::time::{Instant, sleep, timeout};

use crate::config::{AvailabilitySection, CheckpointSection, redact};
use crate::handover::assigned::call;
use crate::standby_key::chain::AgreedBlock;

// The `Availability` contract's reads and calls, as `contracts/src/Availability.sol` declares them.
sol! {
    #[derive(Debug, PartialEq, Eq)]
    struct Point {
        uint64 seq;
        bytes32 prefix;
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Bounds {
        uint64 count;
        bytes32 tree;
        Point start;
        bytes32[] startPath;
        Point end;
        bytes32[] endPath;
        bytes32[] firstPath;
        bytes32[] lastPath;
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Challenge {
        address challenger;
        uint64 seq;
        uint32 index;
        uint64 dueAt;
        uint64 postedAt;
        uint64 epoch;
        uint16 position;
        uint8 status;
        bool bounded;
        bool command;
        uint64 turn;
        uint64 firstSeq;
        uint64 endSeq;
        uint256 bond;
        bytes32 points;
        bytes32 startPrefix;
        bytes32 endPrefix;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Track {
        bytes32 prefix;
        bytes32 entry;
        uint64 nextSeq;
        uint32 chunks;
        bool malformed;
        bool started;
        uint256 calldataBytes;
    }

    function challengeCount() external view returns (uint256);
    function challengeOf(uint256 id) external view returns (Challenge memory);
    function trackOf(uint256 id, address publisher) external view returns (Track memory);
    function deadline() external view returns (uint64);
    function challenge(uint64 seq, uint32 index, uint256 maxBond) external returns (uint256 id);
    function bound(uint256 id, Bounds bounds) external;
    function publish(uint256 id, bytes pieces) external;
    function publishCommand(uint256 id, bytes pieces, bytes previousTail) external;
}

/// A challenge that is open: `Availability.Status.Open`.
pub(crate) const OPEN: u8 = 1;
/// What a call's gas limit adds to its estimate.
const GAS_MARGIN_DIVISOR: u64 = 4;
/// How long a sent transaction is waited for before the next poll looks again.
pub(crate) const RECEIPT_WAIT: Duration = Duration::from_secs(120);
/// How often a sent transaction's receipt is asked for.
pub(crate) const RECEIPT_POLL: Duration = Duration::from_millis(500);
/// How long a sent transaction that has not landed is waited on before it counts as dropped.
pub(crate) const PENDING_LIMIT: Duration = Duration::from_secs(600);

/// What the node reads of the contract at one agreed block.
pub(crate) trait Reads: Send + Sync {
    /// The block's time, in Unix seconds.
    fn time(&self) -> u64;

    /// The block's number.
    fn number(&self) -> u64;

    /// The challenges opened so far, the highest id.
    /// Error cases:
    /// - no quorum, or the answer does not decode
    fn count(&self, contract: Address) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// Seconds from a challenge's opening to its deadline.
    /// Error cases:
    /// - as `count`
    fn deadline(&self, contract: Address) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// Challenge `id`.
    /// Error cases:
    /// - as `count`
    fn challenge(&self, contract: Address, id: u64) -> impl Future<Output = anyhow::Result<Challenge>> + Send;

    /// `publisher`'s publication of challenge `id`'s range.
    /// Error cases:
    /// - as `count`
    fn track(
        &self,
        contract: Address,
        id: u64,
        publisher: Address,
    ) -> impl Future<Output = anyhow::Result<Track>> + Send;
}

/// How the node sends a call: estimated first, then sent from the availability relayer, and waited for.
pub(crate) trait Sending: Send + Sync {
    /// Sends `data` to `to` and waits for it to land, returning the number of the block it landed in.
    /// Error cases:
    /// - the estimate shows the chain would refuse it, the send fails, it reverts, or it does not land in time
    fn send(&self, to: Address, data: Vec<u8>) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// Waits on a call sent earlier that did not land in time: none while none is pending, or once it counts as
    /// dropped, and the number of the block it landed in once it has.
    /// Error cases:
    /// - it is still pending, or its receipt cannot be read
    fn settle(&self) -> impl Future<Output = anyhow::Result<Option<u64>>> + Send;
}

impl<B: AgreedBlock> Reads for B {
    fn time(&self) -> u64 {
        AgreedBlock::time(self)
    }

    fn number(&self) -> u64 {
        AgreedBlock::number(self)
    }

    async fn count(&self, contract: Address) -> anyhow::Result<u64> {
        let count = call(self, "availability_count", contract, challengeCountCall {}).await?;
        u64::try_from(count).context("a challenge count past u64")
    }

    async fn deadline(&self, contract: Address) -> anyhow::Result<u64> {
        call(self, "availability_deadline", contract, deadlineCall {}).await
    }

    async fn challenge(&self, contract: Address, id: u64) -> anyhow::Result<Challenge> {
        call(self, "availability_challenge", contract, challengeOfCall { id: U256::from(id) }).await
    }

    async fn track(&self, contract: Address, id: u64, publisher: Address) -> anyhow::Result<Track> {
        call(self, "availability_track", contract, trackOfCall { id: U256::from(id), publisher }).await
    }
}

/// The availability relayer's endpoint: the checkpoint endpoint, which signs for it.
pub(crate) struct Endpoint {
    client: RpcClient,
    redactions: Vec<String>,
    relayer: Address,
    chain_id: u64,
    timeout: Duration,
    /// The call sent last that had not landed when its wait ended, and when it was sent.
    pending: std::sync::Mutex<Option<(B256, Instant)>>,
}

impl Endpoint {
    /// Builds the client without accessing the network, trusting the binary's built-in TLS roots.
    /// Error cases:
    /// - the URL, the roots or the client cannot be built
    pub(crate) fn new(
        checkpoints: &CheckpointSection,
        cfg: &AvailabilitySection,
        chain_id: u64,
    ) -> anyhow::Result<Self> {
        let url = checkpoints.rpc_url.expose()?;
        // The enclave image holds no system certificate store: the roots are the binary's own.
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading the built-in TLS roots")?;
        let http = Client::builder()
            .user_agent(concat!("engine-availability/", env!("CARGO_PKG_VERSION")))
            .tls_certs_only(roots)
            // A redirect would leave the origin the attested config fixes, carrying the key with it.
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            client: crate::rpc_transport::bounded_client(http, url),
            redactions: checkpoints.rpc_url.redactions()?,
            relayer: cfg.relayer,
            chain_id,
            timeout: checkpoints.rpc_timeout,
            pending: std::sync::Mutex::new(None),
        })
    }

    /// Bounds a request and redacts the endpoint's credentials from its error.
    /// Error cases:
    /// - transport failure or timeout
    async fn deadline<T, E>(&self, future: impl IntoFuture<Output = Result<T, E>>) -> anyhow::Result<T>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        match timeout(self.timeout, future.into_future()).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(anyhow!("availability RPC failed: {}", redact(&error.to_string(), &self.redactions))),
            Err(_) => Err(anyhow!("availability RPC timed out")),
        }
    }
}

impl Sending for Endpoint {
    async fn send(&self, to: Address, data: Vec<u8>) -> anyhow::Result<u64> {
        let tx = TransactionRequest::default().to(to).from(self.relayer).input(data.into());
        let tx = TransactionRequest { chain_id: Some(self.chain_id), ..tx };
        let estimate: U64 = self
            .deadline(self.client.request("eth_estimateGas", (tx.clone(),)))
            .await
            .context("estimating the publication's gas")?;
        let estimate: u64 = estimate.to();
        let tx = TransactionRequest { gas: Some(estimate.saturating_add(estimate / GAS_MARGIN_DIVISOR)), ..tx };
        let hash: B256 = self.deadline(self.client.request("eth_sendTransaction", (tx,))).await?;
        let waited = Instant::now();
        *self.pending.lock().expect("the pending call's lock is never poisoned") = Some((hash, waited));
        loop {
            let receipt: Option<TransactionReceipt> =
                self.deadline(self.client.request("eth_getTransactionReceipt", (hash,))).await?;
            match receipt {
                Some(receipt) => {
                    *self.pending.lock().expect("the pending call's lock is never poisoned") = None;
                    if !receipt.status() {
                        bail!("the publication's transaction {hash} reverted");
                    }
                    return receipt.block_number.context("a landed transaction's receipt names no block");
                }
                None if waited.elapsed() >= RECEIPT_WAIT => {
                    bail!("the publication's transaction {hash} has not landed")
                }
                None => sleep(RECEIPT_POLL).await,
            }
        }
    }

    async fn settle(&self) -> anyhow::Result<Option<u64>> {
        let pending = *self.pending.lock().expect("the pending call's lock is never poisoned");
        let Some((hash, sent)) = pending else { return Ok(None) };
        let receipt: Option<TransactionReceipt> =
            self.deadline(self.client.request("eth_getTransactionReceipt", (hash,))).await?;
        let clear = || *self.pending.lock().expect("the pending call's lock is never poisoned") = None;
        match receipt {
            Some(receipt) => {
                clear();
                Ok(Some(receipt.block_number.unwrap_or_default()))
            }
            None if sent.elapsed() >= PENDING_LIMIT => {
                clear();
                tracing::warn!(%hash, "a publication call never landed: it counts as dropped");
                Ok(None)
            }
            None => bail!("the publication's transaction {hash} is still pending"),
        }
    }
}

/// The calldata of `bound(id, bounds)`.
pub(crate) fn bound_call(id: u64, bounds: Bounds) -> Vec<u8> {
    boundCall { id: U256::from(id), bounds }.abi_encode()
}

/// The calldata of `publish(id, pieces)`.
pub(crate) fn publish_call(id: u64, pieces: Vec<u8>) -> Vec<u8> {
    publishCall { id: U256::from(id), pieces: pieces.into() }.abi_encode()
}
