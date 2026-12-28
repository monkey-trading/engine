//! The input proof's sources at the watcher: each contract the proof resolves, read at the withdrawal-finality tag
//! against the configured ones, published to the input hold, and paged where the configuration does not name it.

use std::time::Duration;

use alloy::sol;

use super::init::{advance, watcher_from_block_2};
use super::*;
use crate::alerts::resolution::ends_episode;
use crate::custody::Provable;
use crate::sequencer::InputHold;
use crate::test_support::capture_alerts_and_resolutions;

/// The vote contract the governance record names, which the configuration leaves out.
const VOTE: Address = Address::repeat_byte(0x70);
const SCHEDULE: Address = Address::repeat_byte(0x5c);
const HEADS: Address = Address::repeat_byte(0x48);
const RECORD: Address = Address::repeat_byte(0x9e);

sol! {
    function registry() external view returns (address);
    function staking() external view returns (address);
    function schedule() external view returns (address);
    function logHeads() external view returns (address);
    function vault() external view returns (address);
    function governanceRecord() external view returns (address);
    function vote() external view returns (address);
    function faultProof() external view returns (address);
}

/// Chains whose vault's registry deploys the configured staking contract and names a schedule over log heads that
/// follow the vault, its governance record naming `vote` and no fault proof; the staking contract, the registry, the
/// vault's deposit counter and `VOTE` count their inputs, the schedule none.
fn resolving(vote: Address) -> [FakeChain; 3] {
    let chains = poll_chains(10);
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        for contract in [STAKING, REGISTRY, DEPOSITS, VOTE] {
            state.inputs.counted.insert(contract, Vec::new());
        }
        state.inputs.deposits = Some(DEPOSITS);
        let answers = [
            (VAULT, registryCall::SELECTOR, REGISTRY),
            (REGISTRY, stakingCall::SELECTOR, STAKING),
            (REGISTRY, scheduleCall::SELECTOR, SCHEDULE),
            (SCHEDULE, logHeadsCall::SELECTOR, HEADS),
            (HEADS, vaultCall::SELECTOR, VAULT),
            (SCHEDULE, governanceRecordCall::SELECTOR, RECORD),
            (RECORD, voteCall::SELECTOR, vote),
            (RECORD, faultProofCall::SELECTOR, Address::ZERO),
        ];
        state.inputs.addresses.extend(answers.map(|(to, selector, address)| ((to, selector), address)));
    }
    chains
}

#[tokio::test]
async fn a_counting_vote_contract_the_record_names_after_the_start_and_the_config_leaves_out_pages_once() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = scratch("inputs-sources");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = resolving(Address::ZERO);
    let mut watcher = watcher_from_block_2(&chains, &dir);
    watcher.inputs.hold = InputHold::new(Some(Duration::from_secs(12 * 60 * 60)));
    watcher.poll(&node.tx).await.unwrap();
    let (sources, _) = watcher.inputs.hold.provable.read().expect("the sources read");
    let expected = [
        Provable::Configured(DEPOSITS),
        Provable::Configured(STAKING),
        Provable::Configured(REGISTRY),
        Provable::None,
        Provable::None,
        Provable::None,
    ];
    assert_eq!(sources.map(|(_, provable)| provable), expected, "the record names no vote contract yet");
    assert!(alerts.try_recv().is_err());
    while resolved.try_recv().is_ok() {}

    // The timelock fills the record after the start.
    for chain in &chains {
        chain.0.lock().unwrap().inputs.addresses.insert((RECORD, voteCall::SELECTOR), VOTE);
    }
    watcher.poll(&node.tx).await.unwrap();
    assert_eq!(watcher.inputs.hold.provable.read().unwrap().0[4].1, Provable::None, "read again only once due");
    watcher.inputs.sources_read = None;
    watcher.poll(&node.tx).await.unwrap();
    let (source, provable) = watcher.inputs.hold.provable.read().unwrap().0[4];
    assert_eq!((source, provable), (InputSource::Vote, Provable::Unconfigured(VOTE)));
    let paged = alerts.try_recv().expect("the omission pages");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("input_source_unconfigured", "ERROR"));
    assert_eq!(paged["source"], "vote contract");
    watcher.inputs.sources_read = None;
    watcher.poll(&node.tx).await.unwrap();
    assert!(alerts.try_recv().is_err(), "one page an episode");
    assert!(resolved.try_recv().is_err());
    node.stop().await;
}

/// A watcher over `chains` with an input proof's lag configured, as a start makes it.
fn proving(chains: &[FakeChain; 3], dir: &Path) -> DepositWatcher<Quorum<FakeChain>> {
    let mut watcher = watcher_from_block_2(chains, dir);
    watcher.inputs.hold = InputHold::new(Some(Duration::from_secs(12 * 60 * 60)));
    watcher
}

#[tokio::test]
async fn a_start_whose_first_read_finds_each_source_counted_ends_any_episode_an_earlier_process_left_open() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = scratch("inputs-sources-start");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = resolving(Address::ZERO);
    let mut watcher = proving(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    assert!(alerts.try_recv().is_err());
    let mut ended = Vec::new();
    while let Ok(resolution) = resolved.try_recv() {
        if let Some(source) = resolution.get("source") {
            ended.push((resolution["alert_resolved"].clone(), source.clone()));
        }
    }
    for source in InputSource::ALL {
        for alert in ["input_source_unconfigured", "input_source_uncounted"] {
            assert!(ended.contains(&(alert.to_owned(), source.to_string())), "{alert} for the {source}: {ended:?}");
        }
    }
    watcher.inputs.sources_read = None;
    watcher.poll(&node.tx).await.unwrap();
    assert!(resolved.try_recv().is_err(), "only the first read after a start ends what it did not open");
    node.stop().await;
}

#[tokio::test]
async fn a_configured_contract_the_counters_left_out_that_starts_counting_pages_as_uncounted() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let dir = scratch("inputs-sources-uncounted");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = resolving(Address::ZERO);
    // The registry answers no count when the counters are recorded, so the log leaves it out.
    for chain in &chains {
        chain.0.lock().unwrap().inputs.counted.remove(&REGISTRY);
    }
    let mut watcher = proving(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    let counters = node.read(|engine| engine.input_counters().cloned()).await.expect("counters recorded");
    assert_eq!(counters.registry, None);
    assert!(alerts.try_recv().is_err());
    for chain in &chains {
        chain.0.lock().unwrap().inputs.counted.insert(REGISTRY, Vec::new());
    }
    watcher.inputs.sources_read = None;
    watcher.poll(&node.tx).await.unwrap();
    let (sources, _) = watcher.inputs.hold.provable.read().unwrap();
    assert_eq!(sources[2], (InputSource::Registry, Provable::Configured(REGISTRY)));
    let paged = alerts.try_recv().expect("the uncounted registry pages");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("input_source_uncounted", "ERROR"));
    assert_eq!(paged["source"], "operator registry");
    node.stop().await;
}

#[tokio::test]
async fn a_read_of_the_sources_that_fails_pages_once_and_keeps_their_read_time_while_the_scans_advance() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = scratch("inputs-sources-unread");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = resolving(VOTE);
    let mut watcher = proving(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    let first = std::time::Instant::now();
    let (sources, _) = watcher.inputs.hold.provable.read().unwrap();
    assert_eq!(sources[4], (InputSource::Vote, Provable::Unconfigured(VOTE)));
    while alerts.try_recv().is_ok() {}
    while resolved.try_recv().is_ok() {}
    for chain in &chains {
        chain.0.lock().unwrap().inputs.addresses_fail = true;
    }
    for head in [14, 18] {
        advance(&chains, head);
        watcher.inputs.sources_read = None;
        watcher.poll(&node.tx).await.unwrap();
        let completed = node.read(|engine| engine.staking().and_then(|s| s.completed_through).map(|c| c.block)).await;
        assert_eq!(completed, Some(head), "the staking scan advances");
    }
    // Each provider that fails pages too; the read pages once.
    let mut unread = Vec::new();
    while let Ok(paged) = alerts.try_recv() {
        if paged["alert"] == "input_sources_unread" {
            unread.push(paged["level"].clone());
        }
    }
    assert_eq!(unread, ["WARN"], "the failed reads page once");
    let since_first = first.elapsed();
    let (kept, older) = watcher.inputs.hold.provable.read().unwrap();
    assert_eq!(kept, sources, "the last read sources stand");
    assert!(older >= since_first, "with the time of the first poll's read, before it ended");
    for chain in &chains {
        chain.0.lock().unwrap().inputs.addresses_fail = false;
    }
    watcher.inputs.sources_read = None;
    watcher.poll(&node.tx).await.unwrap();
    let mut ended = Vec::new();
    while let Ok(resolution) = resolved.try_recv() {
        ended.push(resolution["alert_resolved"].clone());
    }
    assert!(ended.iter().any(|alert| alert == "input_sources_unread"), "the read resolves: {ended:?}");
    node.stop().await;
}

#[tokio::test]
async fn a_start_whose_first_read_succeeds_ends_the_failed_read_an_earlier_process_left_open() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = scratch("inputs-sources-unread-restart");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = resolving(Address::ZERO);
    let failing = |fails: bool| {
        for chain in &chains {
            chain.0.lock().unwrap().inputs.addresses_fail = fails;
        }
    };
    failing(true);
    let mut earlier = proving(&chains, &dir);
    earlier.poll(&node.tx).await.unwrap();
    let raised = std::iter::from_fn(|| alerts.try_recv().ok())
        .find(|paged| paged["alert"] == "input_sources_unread")
        .expect("the earlier process's failed read pages");
    drop(earlier);
    failing(false);
    let own = dir.join("started");
    std::fs::create_dir_all(&own).unwrap();
    let mut started = proving(&chains, &own);
    started.poll(&node.tx).await.unwrap();
    let ended: Vec<_> = std::iter::from_fn(|| resolved.try_recv().ok()).collect();
    assert!(ended.iter().any(|resolution| ends_episode(&raised, resolution)), "{raised:?} and {ended:?}");
    node.stop().await;
}
