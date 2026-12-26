//! The JSON-RPC transport every node client of a chain provider uses: HTTP over `reqwest`, as `alloy`'s own, but each
//! answer's bytes are bounded before they are read whole or decoded, by the class of the method asked. One provider
//! that answers with more than any honest one would is that provider's failure, never memory the node allocates.

use std::fmt;
use std::task::{Context, Poll};

use alloy::rpc::client::RpcClient;
use alloy::rpc::json_rpc::{RequestPacket, ResponsePacket};
use alloy::transports::utils::guess_local_url;
use alloy::transports::{TransportError, TransportErrorKind, TransportFut};
use reqwest::{Client, Url};
use tower_service::Service;

#[cfg(test)]
mod tests;

/// The most bytes of an answer that names no number, a hash, or a quantity: the chain id, the head, a balance, a
/// nonce, a fee, a gas estimate, the hash a sent transaction answers.
pub(crate) const SCALAR_ANSWER_BYTES: usize = 16 * 1024;
/// The most bytes of an `eth_call` or `eth_getCode` answer: a contract's runtime code is at most 24 KiB, which is 48
/// KiB in hex, and the registry's pages of candidates are the largest call answer.
pub(crate) const CALL_ANSWER_BYTES: usize = 1024 * 1024;
/// The most bytes of a transaction's or its receipt's answer.
pub(crate) const TRANSACTION_ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// The most bytes of a block's answer, whether it lists its transactions' hashes or gives them whole.
pub(crate) const BLOCK_ANSWER_BYTES: usize = 16 * 1024 * 1024;
/// The most bytes of an `eth_getLogs` answer.
pub(crate) const LOGS_ANSWER_BYTES: usize = 32 * 1024 * 1024;
/// The most bytes of an answer to a method that no class names.
pub(crate) const OTHER_ANSWER_BYTES: usize = 1024 * 1024;
/// The bytes a JSON-RPC envelope adds to each answer of a batch: its version, id and braces.
const ENVELOPE_BYTES: usize = 256;

/// The most bytes an honest answer to `method` has, its envelope excluded.
pub(crate) fn answer_limit(method: &str) -> usize {
    match method {
        "eth_chainId"
        | "eth_blockNumber"
        | "eth_getBalance"
        | "eth_getTransactionCount"
        | "eth_maxPriorityFeePerGas"
        | "eth_estimateGas"
        | "eth_sendTransaction"
        | "eth_accounts" => SCALAR_ANSWER_BYTES,
        "eth_call" | "eth_getCode" => CALL_ANSWER_BYTES,
        "eth_getTransactionByHash" | "eth_getTransactionReceipt" => TRANSACTION_ANSWER_BYTES,
        "eth_getBlockByNumber" | "eth_getBlockByHash" => BLOCK_ANSWER_BYTES,
        "eth_getLogs" => LOGS_ANSWER_BYTES,
        _ => OTHER_ANSWER_BYTES,
    }
}

/// The most bytes an honest answer to `request` has: the sum of its methods' limits and their envelopes.
pub(crate) fn packet_limit(request: &RequestPacket) -> usize {
    request
        .method_names()
        .map(|method| answer_limit(method).saturating_add(ENVELOPE_BYTES))
        .fold(0, usize::saturating_add)
}

/// A provider's answer that was longer than its method's class allows. It names the methods and the limit, never the
/// endpoint.
#[derive(Debug)]
pub(crate) struct OversizedAnswer {
    methods: String,
    limit: usize,
}

impl fmt::Display for OversizedAnswer {
    /// Formats the refusal with the methods asked and the limit, and nothing of the endpoint.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "the answer to {} is over {} bytes", self.methods, self.limit)
    }
}

impl std::error::Error for OversizedAnswer {}

/// An HTTP transport that reads an answer only up to its request's limit.
#[derive(Clone)]
struct BoundedHttp {
    client: Client,
    url: Url,
}

impl BoundedHttp {
    /// Posts `request` and returns the answer, read in chunks and refused once it passes the request's limit, whether
    /// the provider declares its length or streams without one.
    /// Error cases:
    /// - the request cannot be sent or the body cannot be read
    /// - the answer is longer than `packet_limit` allows (`OversizedAnswer`), which is refused before a byte past the
    ///   limit is kept
    /// - the status is not a success, or the body does not decode as an answer
    async fn send(self, request: RequestPacket) -> Result<ResponsePacket, TransportError> {
        let limit = packet_limit(&request);
        let oversized = || {
            TransportErrorKind::custom(OversizedAnswer {
                methods: request.method_names().take(3).collect::<Vec<_>>().join(", "),
                limit,
            })
        };
        let mut response = self
            .client
            .post(self.url)
            .json(&request)
            .headers(request.headers())
            .send()
            .await
            .map_err(TransportErrorKind::custom)?;
        let status = response.status();
        if response.content_length().is_some_and(|declared| declared > limit as u64) {
            return Err(oversized());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(TransportErrorKind::custom)? {
            if body.len().saturating_add(chunk.len()) > limit {
                return Err(oversized());
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(TransportErrorKind::http_error(status.as_u16(), String::from_utf8_lossy(&body).into_owned()));
        }
        serde_json::from_slice(&body).map_err(|err| TransportError::deser_err(err, String::from_utf8_lossy(&body)))
    }
}

impl Service<RequestPacket> for BoundedHttp {
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    /// Always ready, as `reqwest`'s is.
    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    /// Sends `request` through a clone of the client.
    fn call(&mut self, request: RequestPacket) -> Self::Future {
        Box::pin(self.clone().send(request))
    }
}

/// An RPC client for `url` over `http` whose answers are bounded by their methods' classes. Every node client of a
/// chain provider is built with it, so no answer is decoded before its size is known.
pub(crate) fn bounded_client(http: Client, url: Url) -> RpcClient {
    let is_local = guess_local_url(url.as_str());
    RpcClient::new(BoundedHttp { client: http, url }, is_local)
}
