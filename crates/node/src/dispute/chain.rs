//! What a side of a replay dispute reads and sends: the game's state at a block the custody quorum agrees on, the
//! moves it sends from its own account, and the logs that carry what the game keeps only by hash, the claims a
//! defender posted and the lists each side posted, which are checked against those hashes before they are used.

use std::future::IntoFuture;
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::{Filter, Log, TransactionReceipt, TransactionRequest};
use alloy::sol_types::{SolCall, SolEvent};
use alloy::transports::http::reqwest::redirect::Policy;
use alloy::transports::http::reqwest::{Certificate, Client};
use anyhow::{Context, anyhow, ensure};
use tokio::time::{Instant, sleep, timeout};

use crate::config::{CheckpointSection, redact};

use crate::dispute::contract::{ClaimsPosted, GameClaim, Listed};
use crate::standby_key::chain::AgreedBlock;

/// How far back, in blocks, a side looks for a game's logs.
const LOOKBACK: u64 = 500_000;
/// The blocks one log read covers, within the ranges providers take for `eth_getLogs`: a side reads back from the pinned
/// block one window at a time and stops at the first log that matches.
const LOG_WINDOW: u64 = 10_000;
/// What a call's gas limit adds to its estimate.
const GAS_MARGIN_DIVISOR: u64 = 4;
/// The most gas that the margin raises a call's limit to, 32 million, which is an Arbitrum block's gas. A verifier's
/// transaction of a step's proof can take more than 25 million, which the margin would otherwise raise past a block's
/// gas.
const MARGIN_CAP: u64 = 32_000_000;
/// A sent transaction is waited for six minutes. A congested chain can take a few minutes to land one, and six minutes
/// is still well inside a move's 30 minutes.
pub(crate) const RECEIPT_WAIT: Duration = Duration::from_secs(360);
/// How often a sent transaction's receipt is asked for. Asking twice a second sees a move that lands within a block or
/// two.
const RECEIPT_POLL: Duration = Duration::from_millis(500);
/// How many receipt polls pass between two checks that the endpoint still knows a transaction that has not landed. Ten
/// polls make one check every five seconds. If the endpoint knows nothing of the transaction at two checks in a row, the
/// chain dropped it.
const KNOWN_CHECK_POLLS: u32 = 10;

/// The Unix time by which a send's move must land. It is the game's deadline for the move. A move that anyone may make
/// at any time has none, and carries `WHENEVER`.
pub(crate) type Due = u64;

/// The deadline of a move that has none. Such a move goes after every move that has a deadline.
pub(crate) const WHENEVER: Due = u64::MAX;

/// What a side reads of the chain at one agreed block.
pub(crate) trait Reads: Send + Sync {
    /// The block's time, in Unix seconds.
    fn time(&self) -> u64;

    /// The block's number.
    fn number(&self) -> u64;

    /// The decoded return of `call` to `to` at the block.
    /// Error cases:
    /// - no quorum, or the return does not decode
    fn view<C: SolCall + Send>(&self, to: Address, call: C) -> impl Future<Output = anyhow::Result<C::Return>> + Send;
}

impl<B: AgreedBlock> Reads for B {
    fn time(&self) -> u64 {
        AgreedBlock::time(self)
    }

    fn number(&self) -> u64 {
        AgreedBlock::number(self)
    }

    async fn view<C: SolCall + Send>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        crate::handover::assigned::call(self, "replay_dispute", to, call).await
    }
}

/// How a side sends its moves and reads logs.
pub(crate) trait Sends: Send + Sync {
    /// The account the moves come from.
    fn sender(&self) -> Address;

    /// Sends `data` to `to` from the side's account and waits for it to land, returning the block it landed in: what it
    /// did shows in a read at that block or later, so an earlier read says nothing of it. The move must land by `due`. A
    /// side whose sends wait in a queue sends the earliest due first.
    /// Error cases:
    /// - the estimate shows the chain would refuse it, the send fails, it reverts, or it does not land in time
    fn send(&self, to: Address, data: Vec<u8>, due: Due) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// The logs `filter` selects.
    /// Error cases:
    /// - the read fails or times out
    fn logs(&self, filter: Filter) -> impl Future<Output = anyhow::Result<Vec<Log>>> + Send;
}

/// An account's transactions, each sent in two steps. The first submits it, and the second waits for it to land. The
/// next transaction can then be submitted while the last one waits (`defend::DeadlineSends`).
pub(crate) trait Submits: Send + Sync {
    /// The account the transactions come from.
    fn sender(&self) -> Address;

    /// The account's next nonce, as the endpoint counts it. The count includes the transactions the endpoint holds that
    /// wait to land, up to the first gap.
    /// Error cases:
    /// - the read fails or times out
    fn pending_nonce(&self) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// Estimates `data` to `to`, then sends it at `nonce` and returns its hash. With no nonce, the endpoint gives one.
    /// Error cases:
    /// - the estimate shows the chain would refuse it (`Refusal`), or the send fails
    fn submit(
        &self,
        to: Address,
        data: Vec<u8>,
        nonce: Option<u64>,
    ) -> impl Future<Output = anyhow::Result<B256>> + Send;

    /// Waits for the transaction `hash` to land, and returns the block it landed in. A read that fails is made again
    /// until the wait ends.
    /// Error cases:
    /// - it reverts (`Refusal`)
    /// - the chain dropped it, or it does not land in time
    fn landed(&self, hash: B256) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// The logs `filter` selects.
    /// Error cases:
    /// - the read fails or times out
    fn logs(&self, filter: Filter) -> impl Future<Output = anyhow::Result<Vec<Log>>> + Send;
}

/// A side's account at an endpoint that signs for it: the trading server's checkpoint endpoint, or a development
/// chain's unlocked account.
pub(crate) struct Endpoint {
    client: RpcClient,
    sender: Address,
    chain_id: u64,
    timeout: Duration,
    /// The forms of the URL's delivered credentials, redacted from every error.
    redactions: Vec<String>,
}

impl Endpoint {
    /// The endpoint at `client`, sending from `sender` on chain `chain_id`, each request bounded by `timeout`, with no
    /// credential to redact.
    pub(crate) fn new(client: RpcClient, sender: Address, chain_id: u64, timeout: Duration) -> Self {
        Self { client, sender, chain_id, timeout, redactions: Vec::new() }
    }

    /// The trading server's checkpoint endpoint, which signs for `relayer`, built without accessing the network and
    /// trusting the binary's built-in TLS roots.
    /// Error cases:
    /// - the URL, the roots or the client cannot be built
    pub(crate) fn checkpoint(checkpoints: &CheckpointSection, relayer: Address, chain_id: u64) -> anyhow::Result<Self> {
        let url = checkpoints.rpc_url.expose()?;
        let redactions = checkpoints.rpc_url.redactions()?;
        // The enclave image holds no system certificate store: the roots are the binary's own.
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading the built-in TLS roots")?;
        let http = Client::builder()
            .user_agent(concat!("engine-replay-dispute/", env!("CARGO_PKG_VERSION")))
            .tls_certs_only(roots)
            // A redirect would leave the origin the attested config fixes, carrying the key with it.
            .redirect(Policy::none())
            .build()?;
        // Every answer is read only up to its method's bound, as every node client of a chain provider's is.
        let client = crate::rpc_transport::bounded_client(http, url);
        Ok(Self { redactions, ..Self::new(client, relayer, chain_id, checkpoints.rpc_timeout) })
    }

    /// Bounds a request and redacts the endpoint's credentials from its error.
    /// Error cases:
    /// - transport failure or timeout
    async fn bounded<T, E>(&self, what: &str, future: impl IntoFuture<Output = Result<T, E>>) -> anyhow::Result<T>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        match timeout(self.timeout, future.into_future()).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                Err(anyhow!("replay dispute {what} failed: {}", redact(&error.to_string(), &self.redactions)))
            }
            Err(_) => Err(anyhow!("replay dispute {what} timed out")),
        }
    }
}

impl Submits for Endpoint {
    fn sender(&self) -> Address {
        self.sender
    }

    async fn pending_nonce(&self) -> anyhow::Result<u64> {
        let count: U64 = self
            .bounded("nonce read", self.client.request("eth_getTransactionCount", (self.sender, "pending")))
            .await?;
        Ok(count.to())
    }

    async fn submit(&self, to: Address, data: Vec<u8>, nonce: Option<u64>) -> anyhow::Result<B256> {
        let tx = TransactionRequest::default().to(to).from(self.sender).input(data.into());
        let tx = TransactionRequest { chain_id: Some(self.chain_id), ..tx };
        let estimate: U64 = match self.bounded("estimate", self.client.request("eth_estimateGas", (tx.clone(),))).await
        {
            Ok(estimate) => estimate,
            // An estimate that reverts is the chain refusing the move, before any nonce is taken.
            Err(e) if refused(&e) => return Err(Refusal(format!("{e:#}")).into()),
            Err(e) => return Err(e),
        };
        let estimate: u64 = estimate.to();
        let limit = estimate.saturating_add(estimate / GAS_MARGIN_DIVISOR).min(MARGIN_CAP.max(estimate));
        let tx = TransactionRequest { gas: Some(limit), nonce, ..tx };
        self.bounded("send", self.client.request("eth_sendTransaction", (tx,))).await
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<u64> {
        let waited = Instant::now();
        let (mut poll, mut unknown) = (0u32, 0);
        loop {
            poll += 1;
            let receipt: anyhow::Result<Option<TransactionReceipt>> =
                self.bounded("receipt", self.client.request("eth_getTransactionReceipt", (hash,))).await;
            match receipt {
                Ok(Some(receipt)) if receipt.status() => return Ok(receipt.block_number.unwrap_or_default()),
                Ok(Some(_)) => return Err(Refusal(format!("the move's transaction {hash} reverted")).into()),
                Ok(None) if poll.is_multiple_of(KNOWN_CHECK_POLLS) => {
                    let known: anyhow::Result<Option<serde_json::Value>> = self
                        .bounded("transaction read", self.client.request("eth_getTransactionByHash", (hash,)))
                        .await;
                    unknown = match known {
                        Ok(None) => unknown + 1,
                        Ok(Some(_)) => 0,
                        Err(_) => unknown,
                    };
                    ensure!(unknown < 2, "the move's transaction {hash} was dropped: the endpoint no longer knows it");
                }
                // No receipt yet, or a read that failed, which is made again.
                Ok(None) | Err(_) => {}
            }
            ensure!(waited.elapsed() < RECEIPT_WAIT, "the move's transaction {hash} has not landed");
            sleep(RECEIPT_POLL).await;
        }
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        self.bounded("log read", self.client.request("eth_getLogs", (filter,))).await
    }
}

/// A development chain's other sides send each move at the nonce the endpoint gives, and wait for it to land. Only the
/// scenarios use this.
#[cfg(test)]
impl Sends for Endpoint {
    fn sender(&self) -> Address {
        self.sender
    }

    async fn send(&self, to: Address, data: Vec<u8>, _: Due) -> anyhow::Result<u64> {
        let hash = self.submit(to, data, None).await?;
        self.landed(hash).await
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        Submits::logs(self, filter).await
    }
}

/// Returns the current bond of `kind` (`crate::dispute::contract::kind`), in USDC base units, from the escrow of the
/// replay game at `contract`, read at the block that `reads` is pinned to. A call that posts a bond or a deposit
/// specifies this amount as the most it pays. The game therefore rejects the call when the bond rises before the call
/// lands.
/// Error cases:
/// - a read fails
pub(crate) async fn bond_of(reads: &impl Reads, contract: Address, kind: u8) -> anyhow::Result<U256> {
    let escrow = reads.view(contract, crate::dispute::contract::escrowCall {}).await?;
    reads.view(escrow, crate::dispute::contract::bondOfCall { kind }).await
}

/// The claims the defender of `game` posted last, as the `ClaimsPosted` log at or before block `at` carries them,
/// checked against `posted`, the hash the game keeps.
/// Error cases:
/// - no log in reach carries claims of that hash, or the read fails
pub(crate) async fn posted_claims(
    sends: &impl Sends,
    contract: Address,
    game: u64,
    at: u64,
    posted: B256,
) -> anyhow::Result<Vec<GameClaim>> {
    let filter = Filter::new()
        .address(contract)
        .event_signature(ClaimsPosted::SIGNATURE_HASH)
        .topic1(B256::from(U256::from(game)));
    let found = newest_matching(sends, filter, at, |log| {
        let event = ClaimsPosted::decode_log_data(&log.inner.data).ok()?;
        let hash = alloy::primitives::keccak256(alloy::sol_types::SolValue::abi_encode(&event.claims));
        (hash == posted).then_some(event.claims)
    })
    .await?;
    found.with_context(|| format!("no ClaimsPosted log of game {game} carries the claims it holds"))
}

/// The list `side` posted in `game`, as its `Listed` log at or before block `at` carries it, checked against `hash`.
/// Error cases:
/// - no log in reach carries a list of that hash, or the read fails
pub(crate) async fn posted_list(
    sends: &impl Sends,
    contract: Address,
    (game, side): (u64, Address),
    at: u64,
    hash: B256,
) -> anyhow::Result<Bytes> {
    let filter = Filter::new()
        .address(contract)
        .event_signature(Listed::SIGNATURE_HASH)
        .topic1(B256::from(U256::from(game)))
        .topic2(side.into_word());
    let found = newest_matching(sends, filter, at, |log| {
        let event = Listed::decode_log_data(&log.inner.data).ok()?;
        (alloy::primitives::keccak256(&event.entries) == hash).then_some(event.entries)
    })
    .await?;
    found.with_context(|| format!("no Listed log of game {game} carries the list it holds for {side}"))
}

/// The newest log `filter` selects at or before block `at`, within `LOOKBACK` blocks, that `matching` takes: read back
/// from `at` in windows of `LOG_WINDOW` blocks, the newest first, stopping at the first window that holds one.
/// Error cases:
/// - a read fails
async fn newest_matching<T>(
    sends: &impl Sends,
    filter: Filter,
    at: u64,
    matching: impl Fn(&Log) -> Option<T>,
) -> anyhow::Result<Option<T>> {
    let floor = at.saturating_sub(LOOKBACK);
    let mut to = at;
    loop {
        let from = to.saturating_sub(LOG_WINDOW - 1).max(floor);
        let window = filter.clone().from_block(from).to_block(to);
        if let Some(found) = sends.logs(window).await?.iter().rev().find_map(&matching) {
            return Ok(Some(found));
        }
        if from == floor {
            return Ok(None);
        }
        to = from - 1;
    }
}

/// The chain refused a transaction: its estimate showed it would revert, or it reverted.
#[derive(Debug)]
pub(crate) struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

/// Whether a failed send is the chain refusing it: a `Refusal` anywhere in its chain, as the watcher's sends give one,
/// or an endpoint's error naming a revert.
pub(crate) fn refused(error: &anyhow::Error) -> bool {
    if error.chain().any(|cause| cause.is::<Refusal>()) {
        return true;
    }
    let text = format!("{error:#}");
    text.contains("revert") || text.contains("execution reverted")
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use alloy::primitives::Address;
    use alloy::rpc::types::{Filter, Log};

    use super::{LOG_WINDOW, LOOKBACK, Refusal, Sends, Submits, newest_matching, refused};

    /// Logs at block numbers, and the windows read.
    struct Windows {
        at: Vec<u64>,
        read: Mutex<Vec<(u64, u64)>>,
    }

    impl Sends for Windows {
        fn sender(&self) -> Address {
            Address::ZERO
        }

        async fn send(&self, _: Address, _: Vec<u8>, _: super::Due) -> anyhow::Result<u64> {
            anyhow::bail!("sends nothing")
        }

        async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
            let (from, to) = (filter.get_from_block().unwrap(), filter.get_to_block().unwrap());
            self.read.lock().unwrap().push((from, to));
            let logs = self.at.iter().filter(|&&block| (from..=to).contains(&block));
            Ok(logs.map(|&block| Log { block_number: Some(block), ..Default::default() }).collect())
        }
    }

    #[tokio::test]
    async fn logs_are_read_back_a_window_at_a_time_to_the_newest_that_matches() {
        let windows = Windows { at: vec![100, 945_000, 960_500], read: Mutex::new(Vec::new()) };
        let newest = newest_matching(&windows, Filter::new(), 1_000_000, |log| log.block_number).await.unwrap();
        assert_eq!(newest, Some(960_500));
        let read = windows.read.lock().unwrap().clone();
        assert!(read.iter().all(|(from, to)| to - from < LOG_WINDOW), "{read:?}");
        assert_eq!(read.first(), Some(&(1_000_000 - LOG_WINDOW + 1, 1_000_000)), "the newest window first");
        assert_eq!(read.len(), 4, "and none past the window that holds it");
        let none = Windows { at: vec![100], read: Mutex::new(Vec::new()) };
        assert_eq!(newest_matching(&none, Filter::new(), 1_000_000, |log| log.block_number).await.unwrap(), None);
        let read = none.read.lock().unwrap().clone();
        assert_eq!(
            read.last().map(|(from, _)| *from),
            Some(1_000_000 - LOOKBACK),
            "read back no further than the lookback"
        );
    }

    #[test]
    fn a_refusal_is_read_as_one_through_its_context_whatever_its_words() {
        let error = anyhow::Error::from(Refusal("the chain would refuse the call to 0x01".to_owned()));
        assert!(refused(&error.context("sending answer")));
        assert!(refused(&anyhow::anyhow!("the move's transaction 0x02 reverted")));
        assert!(!refused(&anyhow::anyhow!("replay dispute send timed out")));
    }

    /// An estimate the endpoint reverts is a refusal, and nothing is sent. A send it allows goes out at the nonce given.
    /// The count is the endpoint's own.
    #[tokio::test]
    async fn a_reverted_estimate_is_a_refusal_and_a_send_carries_its_nonce() {
        use alloy::primitives::B256;
        use std::sync::Arc;
        let sent = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let recorded = sent.clone();
        let answer = move |axum::Json(request): axum::Json<serde_json::Value>| {
            let recorded = recorded.clone();
            async move {
                let id = request["id"].clone();
                let reply = |result| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                axum::Json(match request["method"].as_str().unwrap() {
                    "eth_estimateGas" if request["params"][0]["input"] == "0xee" => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "error": {"code": 3, "message": "execution reverted"}
                    }),
                    "eth_estimateGas" => reply(serde_json::json!("0x5208")),
                    "eth_getTransactionCount" => reply(serde_json::json!("0x7")),
                    _ => {
                        recorded.lock().unwrap().push(request["params"][0].clone());
                        reply(serde_json::json!(B256::ZERO))
                    }
                })
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(axum::routing::post(answer))).await.unwrap()
        });
        let section: crate::config::CheckpointSection = toml::from_str(&format!(
            "rpc_url = '{url}'\nrelayer = '{}'\nretry_interval = '1s'\nrpc_timeout = '2s'",
            Address::ZERO
        ))
        .unwrap();
        let endpoint = super::Endpoint::checkpoint(&section, Address::repeat_byte(1), 31_337).unwrap();
        let refused = Submits::submit(&endpoint, Address::ZERO, vec![0xee], Some(3)).await.unwrap_err();
        assert!(refused.chain().any(|cause| cause.is::<Refusal>()), "{refused:#}");
        assert!(sent.lock().unwrap().is_empty(), "nothing sent");
        assert_eq!(Submits::pending_nonce(&endpoint).await.unwrap(), 7);
        Submits::submit(&endpoint, Address::ZERO, vec![0x01], Some(7)).await.unwrap();
        assert_eq!(sent.lock().unwrap()[0]["nonce"], "0x7", "sent at the nonce given");
    }

    /// A receipt read that fails is made again, so the wait goes on to the receipt. A transaction the endpoint no longer
    /// knows ends its wait at the second check, about ten seconds on, as dropped and not as a refusal.
    #[tokio::test]
    async fn a_failed_receipt_read_is_made_again_and_a_dropped_transaction_ends_its_wait() {
        use alloy::primitives::B256;
        use std::sync::Arc;
        let (landing, dropped) = (B256::repeat_byte(1), B256::repeat_byte(2));
        let reads = Arc::new(Mutex::new(0u32));
        let counted = reads.clone();
        let answer = move |axum::Json(request): axum::Json<serde_json::Value>| {
            let counted = counted.clone();
            async move {
                let id = request["id"].clone();
                let reply = |result| serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                let asks_landing = request["params"][0] == serde_json::json!(landing);
                axum::Json(match request["method"].as_str().unwrap() {
                    "eth_getTransactionReceipt" if asks_landing => {
                        let read = std::mem::replace(&mut *counted.lock().unwrap(), 1);
                        match read {
                            // The first read fails at the endpoint.
                            0 => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": -32000, "message": "temporarily unavailable"}
                            }),
                            _ => reply(serde_json::json!({
                                "type": "0x2", "status": "0x1", "cumulativeGasUsed": "0x5208", "logs": [],
                                "logsBloom": format!("0x{}", "00".repeat(256)), "transactionHash": landing,
                                "transactionIndex": "0x0", "blockHash": B256::repeat_byte(9), "blockNumber": "0x7",
                                "gasUsed": "0x5208", "effectiveGasPrice": "0x1", "from": Address::ZERO,
                                "to": Address::ZERO, "contractAddress": null
                            })),
                        }
                    }
                    // Neither a receipt nor the transaction: the chain dropped it.
                    _ => reply(serde_json::Value::Null),
                })
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(axum::routing::post(answer))).await.unwrap()
        });
        let section: crate::config::CheckpointSection = toml::from_str(&format!(
            "rpc_url = '{url}'\nrelayer = '{}'\nretry_interval = '1s'\nrpc_timeout = '2s'",
            Address::ZERO
        ))
        .unwrap();
        let endpoint = super::Endpoint::checkpoint(&section, Address::repeat_byte(1), 31_337).unwrap();
        let started = std::time::Instant::now();
        let (landed, lost) = tokio::join!(Submits::landed(&endpoint, landing), Submits::landed(&endpoint, dropped));
        assert_eq!(landed.unwrap(), 7, "the receipt read after the failed one");
        let lost = lost.unwrap_err();
        assert!(
            !lost.chain().any(|cause| cause.is::<Refusal>()) && format!("{lost:#}").contains("dropped"),
            "{lost:#}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "well inside the six minutes a send waits");
    }

    /// A transport failure at the checkpoint endpoint names none of its URL's credential-bearing parts.
    #[tokio::test]
    async fn the_endpoints_credentials_are_redacted_from_its_errors() {
        let section: crate::config::CheckpointSection = toml::from_str(
            "rpc_url = 'http://127.0.0.1:1/FAKE-path?FAKE-query'\n\
             relayer = '0x0000000000000000000000000000000000000001'\n\
             retry_interval = '40ms'\n\
             rpc_timeout = '5s'",
        )
        .unwrap();
        let endpoint = super::Endpoint::checkpoint(&section, Address::repeat_byte(1), 1).unwrap();
        let error = Submits::logs(&endpoint, Filter::new()).await.unwrap_err().to_string();
        assert!(error.contains("<redacted>") && !error.contains("FAKE"), "{error}");
    }
}

#[cfg(test)]
mod unknown_answers;
