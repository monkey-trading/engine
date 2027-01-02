//! An account's reads and sends through one endpoint, for a watcher that proves what it finds: logs and the input of
//! the transaction that emitted each, the account's mined nonce at a block, the block number a later transaction reads,
//! the chain's fees and a call's gas, a signed transaction sent, its receipt, and a call simulated at the latest block
//! with the revert data it ends with. Each request runs under the endpoint's deadline, its errors scrubbed of the URL,
//! as the vault's reads are. A transaction, a block and a receipt are read for the fields a proof needs alone, so a
//! chain's own types cannot fail the read.

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::{Address, B256, Bytes, U64, U128};
use alloy::rpc::types::{Filter, Log, TransactionRequest};
use alloy::transports::RpcError;
use anyhow::Context;
use serde::Deserialize;

use crate::custody::evm::BlockRef;
use crate::custody::rpc::VaultRpc;

/// The fields of a block a proof reads: its number and, on a chain that keeps one, as Arbitrum does, the number of the
/// Ethereum block it follows, which a contract reads as `block.number`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Block {
    number: U64,
    l1_block_number: Option<U64>,
}

/// The most calls of a transaction's trace that are searched: a posting's wrapper makes a few, and a provider that
/// answers more has not answered in full.
const MAX_CALLS: usize = 4_096;

/// A call a transaction made, as an endpoint's call tracer gives it, with the calls it made in turn.
#[derive(Debug, Deserialize)]
struct Call {
    to: Option<Address>,
    #[serde(default)]
    input: Bytes,
    #[serde(default)]
    calls: Vec<Call>,
}

/// The input of each call to `contract` in `root`'s tree, the outermost first; none when the tree holds more than
/// `MAX_CALLS` calls, which are not all searched.
fn calls_to(root: Call, contract: Address) -> Option<Vec<(Option<Address>, Bytes)>> {
    let (mut found, mut searched) = (Vec::new(), 0);
    let mut pending = vec![root];
    while let Some(call) = pending.pop() {
        searched += 1;
        if searched > MAX_CALLS {
            return None;
        }
        if call.to == Some(contract) {
            found.push((call.to, call.input));
        }
        pending.extend(call.calls.into_iter().rev());
    }
    Some(found)
}

/// The fields of a transaction a proof reads: the call it made.
#[derive(Debug, Deserialize)]
struct Transaction {
    to: Option<Address>,
    input: Bytes,
}

/// The fields of a receipt a submitter reads.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
    /// `0x1` for a transaction that took effect, `0x0` for one that reverted.
    pub status: Option<U64>,
    #[serde(default)]
    pub logs: Vec<Log>,
    /// The block the transaction landed in.
    #[serde(default)]
    pub block_number: Option<U64>,
}

impl Receipt {
    /// Whether the transaction took effect.
    pub(crate) fn succeeded(&self) -> bool {
        self.status == Some(U64::from(1))
    }
}

impl VaultRpc {
    /// The logs `filter` matches.
    /// Error cases:
    /// - the request fails or times out
    pub(crate) async fn logs(&self, filter: &Filter) -> anyhow::Result<Vec<Log>> {
        self.deadline("eth_getLogs", self.client.request::<_, Vec<Log>>("eth_getLogs", (filter,))).await
    }

    /// The contract transaction `hash` called and its input, none for a transaction the endpoint does not know.
    /// Error cases:
    /// - the request fails or times out, or the answer does not decode
    pub(crate) async fn transaction_input(&self, hash: B256) -> anyhow::Result<Option<(Option<Address>, Bytes)>> {
        let found = self.client.request::<_, Option<Transaction>>("eth_getTransactionByHash", (hash,));
        Ok(self.deadline("eth_getTransactionByHash", found).await?.map(|tx| (tx.to, tx.input)))
    }

    /// The input of each call to `contract` transaction `hash` made, the outermost first, as the endpoint's call tracer
    /// (`debug_traceTransaction`) gives them: how a call made through another contract is read. None when the trace
    /// holds more than `MAX_CALLS` calls, which are not all searched.
    /// Error cases:
    /// - the endpoint offers no trace, or the request fails or times out, or the answer does not decode
    pub(crate) async fn call_inputs(
        &self,
        hash: B256,
        contract: Address,
    ) -> anyhow::Result<Option<Vec<(Option<Address>, Bytes)>>> {
        let tracer = serde_json::json!({ "tracer": "callTracer" });
        let trace = self.client.request::<_, Call>("debug_traceTransaction", (hash, tracer));
        Ok(calls_to(self.deadline("debug_traceTransaction", trace).await?, contract))
    }

    /// How many transactions `account` has had mined, as the canonical block `at` holds it: the nonce its next one
    /// takes once every earlier one has landed.
    /// Error cases:
    /// - the request fails or times out, or the endpoint does not hold the block as canonical
    pub(crate) async fn nonce_at(&self, account: Address, at: BlockRef) -> anyhow::Result<u64> {
        let block = BlockId::hash_canonical(at.hash);
        let count = self.client.request::<_, U64>("eth_getTransactionCount", (account, block));
        Ok(self.deadline("eth_getTransactionCount", count).await?.to())
    }

    /// The least `block.number` a contract reads in a transaction mined after block `at`: on a chain whose blocks keep
    /// the number of the Ethereum block they follow, that number in `at`, which no later block's is below; else one
    /// past `at`'s own number.
    /// Error cases:
    /// - the endpoint does not hold the block, or the request fails or times out
    pub(crate) async fn next_block_number(&self, at: BlockRef) -> anyhow::Result<u64> {
        let block = self.client.request::<_, Option<Block>>("eth_getBlockByHash", (at.hash, false));
        let block =
            self.deadline("eth_getBlockByHash", block).await?.context("the endpoint does not hold the block")?;
        Ok(match block.l1_block_number {
            Some(number) => number.to(),
            None => block.number.to::<u64>().saturating_add(1),
        })
    }

    /// The gas `data` sent from `from` to `to` would take at the latest block, as the endpoint estimates it, its
    /// chain's own parts, such as an L1 data charge, included.
    /// Error cases:
    /// - the call reverts, or the request fails or times out
    pub(crate) async fn estimate_gas(&self, (from, to): (Address, Address), data: Bytes) -> anyhow::Result<u64> {
        let request = TransactionRequest::default().from(from).to(to).input(data.into());
        let gas = self.client.request::<_, U64>("eth_estimateGas", (request, BlockNumberOrTag::Latest));
        Ok(self.deadline("eth_estimateGas", gas).await?.to())
    }

    /// The chain's gas price and the priority fee it suggests, in wei; a chain that suggests none, zero.
    /// Error cases:
    /// - the gas price cannot be read
    pub(crate) async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        let price: U128 = self.deadline("eth_gasPrice", self.client.request("eth_gasPrice", ())).await?;
        let priority = self.client.request::<_, U128>("eth_maxPriorityFeePerGas", ());
        let priority = self.deadline("eth_maxPriorityFeePerGas", priority).await.map_or(0, |fee| fee.to());
        Ok((price.to(), priority))
    }

    /// Sends the signed transaction `raw`. Returns the hash that the endpoint gives for it, or the reason with which
    /// the endpoint rejected it. An error answer that says nothing of the transaction, such as a rate limit's, is not
    /// a rejection (`about_the_transaction`).
    /// Error cases:
    /// - The request fails in a way other than the endpoint's rejection, or it times out.
    pub(crate) async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<Result<B256, String>> {
        self.deadline("eth_sendRawTransaction", async {
            match self.client.request::<_, B256>("eth_sendRawTransaction", (raw,)).await {
                Ok(hash) => Ok(Ok(hash)),
                Err(RpcError::ErrorResp(payload)) if about_the_transaction(payload.code, &payload.message) => {
                    Ok(Err(self.scrub(&payload.message)))
                }
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// The receipt of transaction `hash`, none while it has not landed.
    /// Error cases:
    /// - the request fails or times out, or the answer does not decode
    pub(crate) async fn receipt(&self, hash: B256) -> anyhow::Result<Option<Receipt>> {
        self.deadline("eth_getTransactionReceipt", self.client.request("eth_getTransactionReceipt", (hash,))).await
    }

    /// `data` sent from `from` to `to` with `gas`, executed at the latest block: its return data, or the revert data
    /// it ends with.
    /// Error cases:
    /// - the call fails other than by a revert, or times out
    pub(crate) async fn simulate(
        &self,
        (from, to): (Address, Address),
        data: Bytes,
        gas: u64,
    ) -> anyhow::Result<Result<Bytes, Bytes>> {
        let request = TransactionRequest::default().from(from).to(to).input(data.into()).gas_limit(gas);
        self.deadline("eth_call", async {
            match self.client.request::<_, Bytes>("eth_call", (request, BlockNumberOrTag::Latest)).await {
                Ok(out) => Ok(Ok(out)),
                Err(RpcError::ErrorResp(payload)) => match payload.as_revert_data() {
                    Some(data) => Ok(Err(data)),
                    // A revert with no data, as a call out of gas ends.
                    None if payload.message.contains("revert") => Ok(Err(Bytes::new())),
                    None => Err(RpcError::ErrorResp(payload)),
                },
                Err(error) => Err(error),
            }
        })
        .await
    }
}

/// The JSON-RPC error codes of an answer that says only that the endpoint could not take the request. They are:
///
/// - a resource that the endpoint lacks, -32002;
/// - a method that it does not serve, -32004 and -32601;
/// - a limit passed, -32005;
/// - its own failure, -32603.
const SAYS_NOTHING: [i64; 5] = [-32002, -32004, -32005, -32601, -32603];
/// The words of an answer that tell only that the endpoint is limited, overloaded or out of its allowance.
const LIMITED: [&str; 7] =
    ["rate limit", "too many requests", "limit exceeded", "request limit", "capacity", "quota", "throttl"];

/// Returns whether an endpoint's error answer to a transaction's broadcast says something of the transaction, as a
/// rejection of it does. The answer has the code `code` and the message `message`. An answer that tells only that the
/// endpoint could not take the request, by its code or its words (`SAYS_NOTHING`, `LIMITED`), tells no more than no
/// answer. The endpoint may hold the transaction all the same.
fn about_the_transaction(code: i64, message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    !SAYS_NOTHING.contains(&code) && !LIMITED.iter().any(|words| message.contains(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_answer_that_says_nothing_of_the_transaction_is_no_refusal_of_it() {
        assert!(about_the_transaction(-32000, "nonce too low: next nonce 4, tx nonce 3"));
        assert!(about_the_transaction(-32000, "insufficient funds for gas * price + value"));
        assert!(about_the_transaction(-32003, "transaction rejected"));
        assert!(!about_the_transaction(-32005, "limit exceeded"), "a rate limit, by its code");
        assert!(!about_the_transaction(-32603, "internal error"), "the endpoint's own failure");
        assert!(!about_the_transaction(-32000, "Your app has exceeded its compute units per second capacity"));
        assert!(!about_the_transaction(429, "Too Many Requests"), "a rate limit, by its words");
    }

    #[test]
    fn a_traces_calls_to_the_contract_are_found_wherever_they_sit_and_an_oversized_trace_is_incomplete() {
        let store = "0x00000000000000000000000000000000000000cc";
        let trace = serde_json::json!({
            "to": "0x00000000000000000000000000000000000000aa", "input": "0x01",
            "calls": [
                { "to": "0x00000000000000000000000000000000000000bb", "input": "0x02",
                  "calls": [{ "to": store, "input": "0x03" }] },
                { "to": store, "input": "0x04" }
            ]
        });
        let contract: Address = store.parse().unwrap();
        let calls = calls_to(serde_json::from_value(trace).unwrap(), contract).expect("searched in full");
        let inputs: Vec<u8> = calls.iter().map(|(_, input)| input[0]).collect();
        assert_eq!(inputs, [3, 4], "each call to the contract, however deep, in order");
        let inner = vec![serde_json::json!({ "input": "0x05" }); MAX_CALLS];
        let wide = serde_json::json!({ "to": null, "input": "0x", "calls": inner });
        assert!(calls_to(serde_json::from_value(wide).unwrap(), contract).is_none(), "more than it searches");
    }
}
