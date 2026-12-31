//! The watcher's availability reads and sends through the custody providers (`watch::availability`): views and the
//! challenger's nonce voted at an agreed block, as the vault's reads are; a challenge's publish calls from every
//! provider that answers, a list per publisher, read in windows of blocks from the challenge's opening to its deadline,
//! which the caller checks by rehashing, so one honest provider is enough; and the challenger's transactions, sent to
//! all when most providers find them succeed, and taken as refused only when most find they revert, at the fees and
//! with the receipts the watcher's proofs read
//! (`custody/watch_reader/proofs.rs`), whose effect the caller confirms through voted reads.

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::rpc::types::Filter;
use anyhow::bail;
use futures_util::future::join_all;
use tracing::warn;

use crate::custody::evm::{BlockRef, VaultReader};
use crate::custody::rpc::VaultRpc;
use crate::custody::watch_reader::WatchReader;
use crate::watch::availability::chain::AvailabilityChain;

/// The blocks one log read spans, within what providers that bound `eth_getLogs` take.
const LOG_WINDOW: u64 = 10_000;
/// The most windows one provider's read-back scan reads: three million blocks, past the seven days at four blocks a
/// second of the longest deadline the contract takes.
const MAX_WINDOWS: u64 = 300;
/// The longest one provider's whole read-back scan may take before its answer is not waited for.
const SCAN_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);
/// The most logs and call input one provider's read-back scan gathers: an operational limit. A range spans at most
/// 1,000 instructions or 1 MiB of log entries, past which one entry ends it, but nothing bounds that entry's events, so
/// a valid range's publication can pass it, and is then not read back.
const MAX_READ_BACK_BYTES: usize = 64 << 20;
/// The most gas an estimate may name: Arbitrum's per-transaction limit. A provider's larger answer is not taken.
const MAX_GAS: u64 = 32_000_000;
/// The events of `contracts/src/Availability.sol` the read-back reads: a challenge's end, whose second indexed field
/// names the publisher, and each publish call's pieces.
const LOST: &str = "ChallengeLost(uint256,address,bool,uint256,address,uint256)";
const PIECES: &str = "PiecesPublished(uint256,address,uint64,uint32)";

impl AvailabilityChain for WatchReader<VaultRpc> {
    fn vault(&self) -> Address {
        self.vault
    }

    async fn view(&self, at: BlockRef, operation: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        self.quorum.call_as(operation, at, to, data).await
    }

    async fn published_calls(
        &self,
        contract: Address,
        id: u64,
        times: (u64, u64, u64),
    ) -> anyhow::Result<Vec<Vec<Bytes>>> {
        let answers = join_all(self.quorum.providers.iter().map(|(name, reader)| async move {
            (name.as_str(), tokio::time::timeout(SCAN_BUDGET, calls_between(reader, contract, id, times)).await)
        }))
        .await;
        let (answered, failures) = sort_answers(answers);
        if answered.is_empty() {
            bail!("no provider read challenge {id}'s publish calls: {}", failures.join("; "));
        }
        if !failures.is_empty() {
            warn!(challenge = id, "some providers did not read the publish calls: {}", failures.join("; "));
        }
        Ok(answered.into_iter().flat_map(by_publisher).collect())
    }

    async fn estimate(&self, from: Address, to: Address, data: Bytes) -> anyhow::Result<Option<u64>> {
        let answers = join_all(self.quorum.providers.iter().map(|(name, reader)| {
            let data = data.clone();
            async move { (name.as_str(), reader.estimate_from(from, to, data).await) }
        }))
        .await;
        estimate_of(answers)
    }

    async fn nonce(&self, at: BlockRef, account: Address) -> anyhow::Result<u64> {
        self.mined_nonce(at, account).await
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        WatchReader::fees(self).await
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        self.send_raw(raw).await
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<Option<(bool, u64)>> {
        Ok(self.receipt(hash).await?.map(|receipt| {
            let block = receipt.block_number.map_or(0, |number| number.to::<u64>());
            (receipt.succeeded(), block)
        }))
    }
}

/// Challenge `id`'s `PiecesPublished` logs at `contract` with their calls, as `reader` gives them, in chain order: read
/// in windows of `LOG_WINDOW` blocks from the block the challenge opened in, at `opened` in seconds, to the one its
/// deadline, `due`, falls in, both found by their times, and no further than block `to` or `MAX_WINDOWS` windows.
/// Error cases:
/// - a read fails
async fn calls_between(
    reader: &VaultRpc,
    contract: Address,
    id: u64,
    (opened, due, to): (u64, u64, u64),
) -> anyhow::Result<Vec<(alloy::rpc::types::Log, Bytes)>> {
    let time_of = |number: u64| async move {
        let header = reader.headers(number, number).await?;
        header.first().map(|header| header.timestamp).ok_or_else(|| anyhow::anyhow!("no header at block {number}"))
    };
    let first = block_at(opened, to, time_of).await?;
    let last = block_at(due, to, time_of).await?;
    // The publisher the challenge's end names: only its calls are read, so calls of other publishers cost nothing.
    let mut left = MAX_READ_BACK_BYTES;
    let publisher = publisher_of(&windows(reader, lost_filter(contract, id), (first, last), &mut left).await?);
    windows(reader, pieces_filter(contract, id, publisher), (first, last), &mut left).await
}

/// The filter of challenge `id`'s `ChallengeLost` log at `contract`.
fn lost_filter(contract: Address, id: u64) -> Filter {
    Filter::new().address(contract).event_signature(keccak256(LOST)).topic1(B256::from(U256::from(id)))
}

/// The publisher, as a topic, that the first of `lost`, a challenge's `ChallengeLost` logs, names.
fn publisher_of(lost: &[(alloy::rpc::types::Log, Bytes)]) -> Option<B256> {
    lost.first().and_then(|(log, _)| log.topics().get(2).copied())
}

/// The filter of challenge `id`'s `PiecesPublished` logs at `contract`, `publisher`'s alone once it is known.
fn pieces_filter(contract: Address, id: u64, publisher: Option<B256>) -> Filter {
    let pieces = Filter::new().address(contract).event_signature(keccak256(PIECES)).topic1(B256::from(U256::from(id)));
    match publisher {
        Some(publisher) => pieces.topic2(publisher),
        None => pieces,
    }
}

/// The logs `filter` matches from block `first` through `last`, with their calls, read in windows of `LOG_WINDOW`
/// blocks, `MAX_WINDOWS` at most, their inputs spent from `left`.
/// Error cases:
/// - a read fails, or the inputs pass `left`
async fn windows(
    reader: &VaultRpc,
    filter: Filter,
    (first, last): (u64, u64),
    left: &mut usize,
) -> anyhow::Result<Vec<(alloy::rpc::types::Log, Bytes)>> {
    let mut calls = Vec::new();
    let mut low = first;
    for _ in 0..MAX_WINDOWS {
        if low > last {
            break;
        }
        let high = last.min(low.saturating_add(LOG_WINDOW - 1));
        calls.extend(reader.emitting_calls(&filter.clone().from_block(low).to_block(high), left).await?);
        low = high + 1;
    }
    Ok(calls)
}

/// The first block at or below `to` whose time, as `time_of` reads it, is at or past `time`; `to` when none is.
/// Error cases:
/// - a read fails
pub(super) async fn block_at<F, Fut>(time: u64, to: u64, time_of: F) -> anyhow::Result<u64>
where
    F: Fn(u64) -> Fut,
    Fut: Future<Output = anyhow::Result<u64>>,
{
    let (mut low, mut high) = (0, to);
    while low < high {
        let middle = low + (high - low) / 2;
        if time_of(middle).await? >= time {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Ok(low)
}

/// The estimate of `answers`, each provider's by its name, none for a revert: the middle of the estimates once a strict
/// majority of all the providers finds the call succeeds within what a transaction takes; none, a refusal, once a strict
/// majority finds it reverts or needs more gas than a transaction takes. A provider that fails to answer counts for
/// neither, so a refusal is never read from providers that did not answer.
/// Error cases:
/// - neither side has a strict majority of the providers
fn estimate_of(answers: Vec<(&str, anyhow::Result<Option<u64>>)>) -> anyhow::Result<Option<u64>> {
    let total = answers.len();
    let (mut taken, mut refused, mut failures) = (Vec::new(), 0, Vec::new());
    for (provider, answer) in answers {
        match answer {
            Ok(Some(gas)) if gas <= MAX_GAS => taken.push(u128::from(gas)),
            Ok(_) => refused += 1,
            Err(e) => failures.push(format!("provider {provider}: {e:#}")),
        }
    }
    if taken.len() * 2 > total {
        return Ok(middle(taken).map(|gas| gas as u64));
    }
    if refused * 2 > total {
        return Ok(None);
    }
    bail!(
        "no majority of the {total} providers agrees whether the call succeeds: {} succeed, {refused} refuse, {} \
         failed ({})",
        taken.len(),
        failures.len(),
        failures.join("; ")
    )
}

/// The middle of `values`, the lower of the two middle ones for an even count: one provider's answer moves it no
/// further than an honest one's.
fn middle(mut values: Vec<u128>) -> Option<u128> {
    values.sort_unstable();
    values.get(values.len().saturating_sub(1) / 2).copied()
}

/// The answers the providers gave, and each failure named by its provider's configured name: an error, or a scan
/// past `SCAN_BUDGET`.
fn sort_answers<T, E>(answers: Vec<(&str, Result<anyhow::Result<T>, E>)>) -> (Vec<T>, Vec<String>) {
    let (mut answered, mut failures) = (Vec::new(), Vec::new());
    for (provider, answer) in answers {
        match answer {
            Ok(Ok(calls)) => answered.push(calls),
            Ok(Err(e)) => failures.push(format!("provider {provider}: {e:#}")),
            Err(_) => failures.push(format!("provider {provider}: the scan passed {SCAN_BUDGET:?}")),
        }
    }
    (answered, failures)
}

/// `calls`, each a `PiecesPublished` log with its transaction's input, split by the publisher the log names, each
/// publisher's in chain order: each publisher's publication is a track of its own.
fn by_publisher(calls: Vec<(alloy::rpc::types::Log, Bytes)>) -> Vec<Vec<Bytes>> {
    let (mut index, mut publishers) = (std::collections::BTreeMap::new(), Vec::<Vec<Bytes>>::new());
    for (log, input) in calls {
        let at = *index.entry(log.topics().get(2).copied()).or_insert_with(|| {
            publishers.push(Vec::new());
            publishers.len() - 1
        });
        publishers[at].push(input);
    }
    publishers
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{Address, B256, Bytes, LogData, keccak256};
    use alloy::rpc::types::Log;

    use super::{
        MAX_GAS, block_at, by_publisher, estimate_of, lost_filter, middle, pieces_filter, publisher_of, sort_answers,
    };

    /// A `PiecesPublished` log naming `publisher`.
    fn published_by(publisher: u8) -> Log {
        let topics = vec![B256::repeat_byte(0xee), B256::repeat_byte(1), B256::repeat_byte(publisher)];
        Log {
            inner: alloy::primitives::Log {
                address: Address::ZERO,
                data: LogData::new_unchecked(topics, Bytes::new()),
            },
            ..Log::default()
        }
    }

    #[test]
    fn each_publishers_calls_are_a_track_of_their_own_in_chain_order() {
        let call = |byte: u8| Bytes::from(vec![byte]);
        let calls = vec![
            (published_by(0xa), call(1)),
            (published_by(0xb), call(2)),
            (published_by(0xa), call(3)),
            (published_by(0xb), call(4)),
        ];
        assert_eq!(by_publisher(calls), vec![vec![call(1), call(3)], vec![call(2), call(4)]]);
    }

    /// A log at `address` with `topics`, as a provider gives it.
    fn log_at(address: Address, topics: Vec<B256>) -> Log {
        Log {
            inner: alloy::primitives::Log { address, data: LogData::new_unchecked(topics, Bytes::new()) },
            ..Log::default()
        }
    }

    /// The read-back takes the publisher from the challenge's `ChallengeLost` log, as the contract declares it with the
    /// publisher its second indexed field, and reads that publisher's `PiecesPublished` logs alone.
    #[test]
    fn the_read_back_reads_only_the_publisher_the_challenges_end_names() {
        let contract = Address::repeat_byte(0xaa);
        let id = B256::from(alloy::primitives::U256::from(7));
        let (publisher, other) = (Address::repeat_byte(0xb1).into_word(), Address::repeat_byte(0xb2).into_word());
        let lost_topic = keccak256("ChallengeLost(uint256,address,bool,uint256,address,uint256)");
        let lost = log_at(contract, vec![lost_topic, id, publisher]);
        assert!(lost_filter(contract, 7).matches(&lost.inner), "the challenge's end is found");
        assert!(!lost_filter(contract, 8).matches(&lost.inner), "another challenge's is not");
        assert_eq!(publisher_of(&[(lost, Bytes::new())]), Some(publisher));
        assert_eq!(publisher_of(&[]), None, "no end read yet");
        let pieces_topic = keccak256("PiecesPublished(uint256,address,uint64,uint32)");
        let theirs = log_at(contract, vec![pieces_topic, id, publisher]);
        let griefing = log_at(contract, vec![pieces_topic, id, other]);
        let filter = pieces_filter(contract, 7, Some(publisher));
        assert!(filter.matches(&theirs.inner) && !filter.matches(&griefing.inner), "only the publisher's calls");
        let unknown = pieces_filter(contract, 7, None);
        assert!(unknown.matches(&theirs.inner) && unknown.matches(&griefing.inner), "every publisher's until known");
        assert!(!unknown.matches(&log_at(contract, vec![pieces_topic, B256::ZERO, publisher]).inner));
    }

    /// Each provider that did not answer is named with why: its error, as the read's budget gives it, or its scan's
    /// timeout.
    #[test]
    fn each_provider_that_did_not_answer_is_named_with_why() {
        let answers = vec![
            ("alchemy", Ok(Ok(7))),
            ("infura", Ok(Err(anyhow::anyhow!("the calls read pass what one read gathers")))),
            ("quicknode", Err(())),
        ];
        let (answered, failures) = sort_answers(answers);
        assert_eq!(answered, [7]);
        assert_eq!(
            failures,
            ["provider infura: the calls read pass what one read gathers", "provider quicknode: the scan passed 60s"]
        );
    }

    #[tokio::test]
    async fn the_block_at_a_time_is_the_first_whose_time_reaches_it() {
        let times = [10u64, 20, 20, 30, 40];
        let time_of = |number: u64| async move { Ok(times[number as usize]) };
        assert_eq!(block_at(20, 4, time_of).await.unwrap(), 1);
        assert_eq!(block_at(25, 4, time_of).await.unwrap(), 3);
        assert_eq!(block_at(5, 4, time_of).await.unwrap(), 0);
        assert_eq!(block_at(50, 4, time_of).await.unwrap(), 4, "none reaches it: the last");
    }

    /// Each provider's answer, by a name of its own: an estimate, a revert, or a failure to answer.
    fn answers(of: &[Result<Option<u64>, &str>]) -> Vec<(&'static str, anyhow::Result<Option<u64>>)> {
        let names = ["alchemy", "infura", "quicknode", "ankr", "drpc"];
        of.iter().zip(names).map(|(answer, name)| (name, (*answer).map_err(|e| anyhow::anyhow!("{e}")))).collect()
    }

    #[test]
    fn an_estimate_past_what_a_transaction_takes_is_not_taken() {
        let of = |given: &[Result<Option<u64>, &str>]| estimate_of(answers(given));
        assert_eq!(of(&[Ok(Some(u64::MAX)), Ok(Some(100)), Ok(Some(90))]).unwrap(), Some(90), "the middle");
        assert_eq!(of(&[Ok(Some(MAX_GAS + 1))]).unwrap(), None, "only an estimate no transaction can take");
        assert_eq!(of(&[Ok(None), Ok(None)]).unwrap(), None, "every provider finds it reverts");
        assert_eq!(of(&[Ok(Some(100)), Ok(None), Ok(None)]).unwrap(), None, "one provider does not outvote the rest");
        assert_eq!(of(&[Ok(Some(100)), Ok(Some(90)), Ok(None)]).unwrap(), Some(90));
        assert!(of(&[]).is_err());
    }

    #[test]
    fn providers_that_fail_to_answer_make_neither_a_success_nor_a_refusal() {
        let of = |given: &[Result<Option<u64>, &str>]| estimate_of(answers(given));
        let short = of(&[Ok(Some(100)), Err("timed out"), Err("rate limited")]).unwrap_err();
        assert!(format!("{short:#}").contains("provider infura: timed out"), "{short:#}");
        assert!(of(&[Ok(None), Err("timed out"), Err("rate limited")]).is_err(), "one revert is not a refusal");
        assert!(of(&[Ok(None), Ok(Some(100)), Err("timed out")]).is_err(), "a split with a failure decides nothing");
        assert_eq!(of(&[Ok(None), Ok(None), Err("timed out")]).unwrap(), None, "most revert: a refusal");
        assert_eq!(of(&[Ok(Some(100)), Ok(Some(90)), Err("timed out")]).unwrap(), Some(90), "most succeed");
        assert!(of(&[Ok(None), Ok(None), Err("a"), Err("b"), Ok(Some(1))]).is_err(), "two of five refuse: no majority");
    }

    #[test]
    fn the_estimate_is_the_middle_answer_so_one_provider_moves_it_no_further_than_an_honest_one() {
        assert_eq!(middle(vec![9, 1_000_000, 10]), Some(10));
        assert_eq!(middle(vec![10, 1_000_000]), Some(10));
        assert_eq!(middle(vec![]), None);
    }
}
