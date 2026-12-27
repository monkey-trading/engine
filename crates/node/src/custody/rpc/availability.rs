//! A watcher's availability reads through one endpoint: the logs that locate a challenge's publication with the input of
//! each transaction that emitted one, and a call estimated from the challenger, none when it reverts. Each runs under
//! the endpoint's deadline, its errors scrubbed of the URL, as the vault's reads are. The challenger's nonce, fees,
//! sends and receipts are the watcher's proofs' (`custody/rpc/transactions.rs`).

use std::collections::BTreeSet;

use alloy::primitives::{Address, B256, Bytes, U64};
use alloy::rpc::types::{Filter, Log, TransactionRequest};
use futures_util::{StreamExt, stream};
use serde::Deserialize;

use crate::custody::rpc::VaultRpc;

/// The input of a transaction, the only field the read takes.
#[derive(Debug, Deserialize)]
struct Input {
    input: Bytes,
}

/// What each log is charged against a read's bytes beside its topics and data: its other fields as a provider gives
/// them.
const LOG_BYTES: usize = 512;
/// The transaction inputs one read fetches at once.
const INPUTS_IN_FLIGHT: usize = 8;

/// Spends `bytes` from `left`, the bytes a read may still gather.
/// Error cases:
/// - `bytes` passes `left`
fn spend(left: &mut usize, bytes: usize) -> anyhow::Result<()> {
    *left = left.checked_sub(bytes).ok_or_else(|| anyhow::anyhow!("the calls read pass what one read gathers"))?;
    Ok(())
}

/// The first of `logs` that `filter` matches from each transaction, in chain order, every log spent from `left` by its
/// size before any is walked, so a provider's flood of logs, or of large ones, is refused at once.
/// Error cases:
/// - the logs pass `left`
fn firsts(filter: &Filter, logs: Vec<Log>, left: &mut usize) -> anyhow::Result<Vec<(B256, Log)>> {
    let size = |log: &Log| LOG_BYTES + 32 * log.topics().len() + log.data().data.len();
    spend(left, logs.iter().map(size).fold(0, usize::saturating_add))?;
    let mut seen = BTreeSet::new();
    Ok(logs
        .into_iter()
        .filter(|log| filter.matches(&log.inner))
        .filter_map(|log| log.transaction_hash.filter(|hash| seen.insert(*hash)).map(|hash| (hash, log)))
        .collect())
}

impl VaultRpc {
    /// The first log `filter` matches of each transaction that emitted one, with the transaction's input, in chain
    /// order, each log and each input spent from `left`, the bytes the read may still gather. The inputs are fetched
    /// `INPUTS_IN_FLIGHT` at a time.
    /// Error cases:
    /// - a request fails or times out, or the logs and inputs pass `left`
    pub(crate) async fn emitting_calls(&self, filter: &Filter, left: &mut usize) -> anyhow::Result<Vec<(Log, Bytes)>> {
        let logs: Vec<Log> = self.deadline("eth_getLogs", self.client.request("eth_getLogs", (filter,))).await?;
        let firsts = firsts(filter, logs, left)?;
        let mut calls = Vec::with_capacity(firsts.len());
        let mut inputs = stream::iter(firsts)
            .map(|(hash, log)| async move {
                let found = self.client.request::<_, Option<Input>>("eth_getTransactionByHash", (hash,));
                let input = self.deadline("eth_getTransactionByHash", found).await?;
                anyhow::Ok((log, input.map(|input| input.input).unwrap_or_default()))
            })
            .buffered(INPUTS_IN_FLIGHT);
        while let Some(call) = inputs.next().await {
            let (log, input) = call?;
            spend(left, input.len())?;
            calls.push((log, input));
        }
        Ok(calls)
    }

    /// The gas `data` sent from `from` to `to` takes at the latest block, none when it reverts there.
    /// Error cases:
    /// - the estimate fails other than by a revert, or times out
    pub(crate) async fn estimate_from(&self, from: Address, to: Address, data: Bytes) -> anyhow::Result<Option<u64>> {
        let request = TransactionRequest::default().from(from).to(to).input(data.into());
        match self.deadline("eth_estimateGas", self.client.request::<_, U64>("eth_estimateGas", (request,))).await {
            Ok(gas) => Ok(Some(gas.to())),
            Err(e) if format!("{e:#}").to_ascii_lowercase().contains("revert") => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{Address, B256, Bytes, LogData};
    use alloy::rpc::types::{Filter, Log};

    use super::{LOG_BYTES, firsts, spend};

    /// Each transaction's first log the filter matches is kept, in chain order, and every log is charged by its size
    /// before any is walked.
    #[test]
    fn each_transactions_first_log_is_kept_and_every_log_is_charged_by_its_size() {
        let contract = Address::repeat_byte(0xaa);
        let filter = Filter::new().address(contract).event_signature(B256::repeat_byte(0xee));
        let log = |hash: u8, index: u64, at: Address, data: usize| Log {
            inner: alloy::primitives::Log {
                address: at,
                data: LogData::new_unchecked(vec![B256::repeat_byte(0xee)], Bytes::from(vec![0; data])),
            },
            transaction_hash: Some(B256::repeat_byte(hash)),
            log_index: Some(index),
            ..Log::default()
        };
        let other = Address::repeat_byte(0xbb);
        // Transaction 1's first log is another contract's: its first the filter matches is kept.
        let logs = vec![
            log(1, 0, other, 0),
            log(1, 1, contract, 0),
            log(2, 2, contract, 0),
            log(1, 3, contract, 0),
            log(3, 4, other, 0),
        ];
        let mut left = 5 * (LOG_BYTES + 32);
        let kept = firsts(&filter, logs, &mut left).unwrap();
        let kept: Vec<(B256, Option<u64>)> = kept.into_iter().map(|(hash, log)| (hash, log.log_index)).collect();
        assert_eq!(kept, [(B256::repeat_byte(1), Some(1)), (B256::repeat_byte(2), Some(2))], "the filter's alone");
        assert_eq!(left, 0, "every log charged");
        let mut ample = 2 * (LOG_BYTES + 32);
        assert!(firsts(&filter, vec![log(1, 0, contract, 0), log(2, 1, contract, 0)], &mut ample).is_ok());
        let mut short = 2 * (LOG_BYTES + 32);
        let large = vec![log(1, 0, contract, 0), log(2, 1, contract, 1)];
        assert!(firsts(&filter, large, &mut short).is_err(), "a log's data is charged");
    }

    /// A read stops once the inputs it gathered pass what it may gather, so one provider's answer cannot grow without
    /// bound.
    #[test]
    fn a_read_stops_once_its_inputs_pass_what_it_may_gather() {
        let mut left = 10;
        spend(&mut left, 6).unwrap();
        spend(&mut left, 4).unwrap();
        assert_eq!(left, 0, "every byte spent");
        assert!(spend(&mut left, 1).is_err(), "a byte past it");
    }
}
