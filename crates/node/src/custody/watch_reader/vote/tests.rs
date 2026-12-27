//! The scan of a challenge's `Committed` events over stub providers: the union of those that answer, with a warning
//! naming the rest, complete only once a strict majority answered; an error when none answers; a provider past the read
//! budget left out; a log at another address or under other topics dropped; and a commit window past the windows one
//! read spans refused.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, LogData, U256, keccak256};
use alloy::rpc::types::{Filter, Log};

use super::{COMMITTED, CommitLogs, LOG_WINDOW, MAX_WINDOWS, SCAN_BUDGET, committers_from};
use crate::test_support::capture_field;

const CONTRACT: Address = Address::repeat_byte(0xc0);
const ID: u64 = 7;
/// The commit window the tests scan: from block 1 to block 20,000, two windows of blocks, whose time is 200,000.
const BLOCKS: (u64, u64, u64) = (1, 200_000, 30_000);

/// A provider whose block `n` is at time `10 * n`, giving each window the logs of `logs` in its blocks whatever else
/// the filter names, as a provider that does not honour it would; or failing every read. Each block time takes `delay`.
#[derive(Default)]
struct Provider {
    logs: Vec<Log>,
    fails: bool,
    delay: Duration,
    /// The windows of blocks it was asked for.
    windows: Mutex<Vec<(u64, u64)>>,
}

impl CommitLogs for Provider {
    async fn time_of(&self, number: u64) -> anyhow::Result<u64> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        anyhow::ensure!(!self.fails, "the provider does not answer");
        Ok(10 * number)
    }

    async fn logs_of(&self, filter: &Filter) -> anyhow::Result<Vec<Log>> {
        anyhow::ensure!(!self.fails, "the provider does not answer");
        let (from, to) = (filter.get_from_block().unwrap(), filter.get_to_block().unwrap());
        self.windows.lock().unwrap().push((from, to));
        let held = |log: &&Log| log.block_number.is_some_and(|number| (from..=to).contains(&number));
        Ok(self.logs.iter().filter(held).cloned().collect())
    }
}

/// A log at `address` under `topics` in block `block`.
fn log(address: Address, topics: Vec<B256>, block: u64) -> Log {
    let inner = alloy::primitives::Log { address, data: LogData::new_unchecked(topics, Bytes::new()) };
    Log { inner, block_number: Some(block), ..Log::default() }
}

/// `voter`'s `Committed` in challenge `id`, in block `block`.
fn committed(id: u64, voter: Address, block: u64) -> Log {
    log(CONTRACT, vec![keccak256(COMMITTED), B256::from(U256::from(id)), voter.into_word()], block)
}

fn voter(byte: u8) -> Address {
    Address::repeat_byte(byte)
}

fn named(providers: Vec<Provider>) -> Vec<(String, Provider)> {
    providers.into_iter().enumerate().map(|(at, provider)| (format!("p{at}"), provider)).collect()
}

#[tokio::test]
async fn the_voters_are_the_union_of_the_providers_that_answer_with_a_warning_naming_the_rest() {
    let (_guard, mut warnings) = capture_field("challenge");
    let first = Provider { logs: vec![committed(ID, voter(0xa1), 5)], ..Provider::default() };
    let second = Provider { logs: vec![committed(ID, voter(0xb1), 15_000)], ..Provider::default() };
    let providers = named(vec![first, second, Provider { fails: true, ..Provider::default() }]);
    let found = committers_from(&providers, CONTRACT, ID, BLOCKS).await.unwrap();
    assert_eq!(found.voters, BTreeSet::from([voter(0xa1), voter(0xb1)]), "one provider's voter is enough");
    assert!(found.complete, "two of three providers read the window whole");
    let windows = providers[1].1.windows.lock().unwrap().clone();
    assert_eq!(windows, [(1, LOG_WINDOW), (LOG_WINDOW + 1, 20_000)], "to the block that ends the commit window");
    let warning = warnings.try_recv().expect("the failing provider is named");
    assert_eq!(warning["challenge"], ID.to_string());
    assert!(warning["message"].contains("p2: the provider does not answer"), "{warning:?}");
    assert!(!warning["message"].contains("p0") && !warning["message"].contains("p1"), "{warning:?}");
    assert!(warnings.try_recv().is_err(), "one warning");
}

#[tokio::test]
async fn a_scan_is_complete_only_once_a_strict_majority_of_the_providers_read_the_window_whole() {
    let failing = || Provider { fails: true, ..Provider::default() };
    let one = named(vec![failing(), failing(), Provider::default()]);
    let found = committers_from(&one, CONTRACT, ID, BLOCKS).await.unwrap();
    assert!(found.voters.is_empty() && !found.complete, "one provider's empty list is not every commitment");
    let two = named(vec![failing(), Provider::default(), Provider::default()]);
    assert!(committers_from(&two, CONTRACT, ID, BLOCKS).await.unwrap().complete, "two of three read it whole");
}

#[tokio::test]
async fn no_provider_answering_is_an_error_naming_each() {
    let failing = || Provider { fails: true, ..Provider::default() };
    let e = committers_from(&named(vec![failing(), failing()]), CONTRACT, ID, BLOCKS).await.unwrap_err();
    let message = format!("{e:#}");
    assert!(message.contains("p0: the provider does not answer") && message.contains("p1:"), "{message}");
}

#[tokio::test(start_paused = true)]
async fn a_provider_past_the_read_budget_is_not_waited_for() {
    let (_guard, mut warnings) = capture_field("challenge");
    let slow = || Provider {
        logs: vec![committed(ID, voter(0xc1), 5)],
        delay: SCAN_BUDGET + Duration::from_secs(1),
        ..Provider::default()
    };
    let quick = Provider { logs: vec![committed(ID, voter(0xa1), 5)], ..Provider::default() };
    let started = tokio::time::Instant::now();
    let found = committers_from(&named(vec![quick, slow()]), CONTRACT, ID, BLOCKS).await.unwrap();
    assert_eq!(found.voters, BTreeSet::from([voter(0xa1)]), "the slow provider's answer is not waited for");
    assert!(!found.complete, "one of two is no strict majority");
    assert!(started.elapsed() <= SCAN_BUDGET + Duration::from_secs(1), "the scan ends at the budget");
    let warning = warnings.try_recv().expect("the slow provider is named");
    assert!(warning["message"].contains("p1: the read passed"), "{warning:?}");
    let e = committers_from(&named(vec![slow(), slow()]), CONTRACT, ID, BLOCKS).await.unwrap_err();
    assert!(format!("{e:#}").contains("no provider read"), "none within the budget is none at all: {e:#}");
}

#[tokio::test]
async fn a_log_at_another_address_or_under_other_topics_names_no_voter() {
    let (signature, challenge) = (keccak256(COMMITTED), B256::from(U256::from(ID)));
    let logs = vec![
        committed(ID, voter(0xa1), 5),
        log(Address::repeat_byte(0xbb), vec![signature, challenge, voter(0xb1).into_word()], 6),
        log(CONTRACT, vec![keccak256("Revealed(uint256,address,uint8)"), challenge, voter(0xb2).into_word()], 7),
        committed(ID + 1, voter(0xb3), 8),
        log(CONTRACT, vec![signature, challenge], 9),
        log(CONTRACT, vec![signature, challenge, voter(0xb4).into_word(), B256::ZERO], 10),
    ];
    let providers = named(vec![Provider { logs, ..Provider::default() }]);
    let found = committers_from(&providers, CONTRACT, ID, BLOCKS).await.unwrap();
    assert_eq!(found.voters, BTreeSet::from([voter(0xa1)]), "only the vote's own Committed in this challenge");
}

#[tokio::test]
async fn a_commit_window_past_the_windows_one_read_spans_is_refused() {
    let widest = MAX_WINDOWS * LOG_WINDOW;
    let blocks = |last: u64| (1, 10 * last, last);
    let providers = named(vec![Provider { logs: vec![committed(ID, voter(0xa1), widest)], ..Provider::default() }]);
    let found = committers_from(&providers, CONTRACT, ID, blocks(widest)).await.unwrap();
    assert_eq!(found.voters, BTreeSet::from([voter(0xa1)]), "the widest span is read whole");
    assert_eq!(providers[0].1.windows.lock().unwrap().len() as u64, MAX_WINDOWS);
    let e = committers_from(&providers, CONTRACT, ID, blocks(widest + 1)).await.unwrap_err();
    assert!(format!("{e:#}").contains("spans more than"), "{e:#}");
}
