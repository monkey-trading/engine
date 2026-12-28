//! From `V121`, the watcher's `InitInputCounters`: on a fresh log before the first window, from zero; on a carried
//! genesis before its stakes are mirrored again, at the source's frontier; and where the log consumed events before it
//! counted them, at the next frontier that lines up, the staking mirror going on meanwhile, as it does past an init
//! that stalls, which pages once; a fresh log's mirror waits for its counters. The vault is counted once it has code
//! at the withdrawal-finality tag.

use super::*;
use crate::sequencer::Request;

/// The watcher's chains at `head`, the staking contract counting a stake at block 2 and the registry nothing, and the
/// vault keeping a counter.
fn counting_chains(head: u64) -> [FakeChain; 3] {
    let chains = poll_chains(head);
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.inputs.counted.insert(STAKING, vec![(2, B256::repeat_byte(0x21))]);
        state.inputs.counted.insert(REGISTRY, Vec::new());
        state.inputs.deposits = Some(DEPOSITS);
        state.inputs.counted.insert(DEPOSITS, Vec::new());
    }
    chains
}

/// Moves every chain's head, final and withdrawal tags to `head`.
pub(super) fn advance(chains: &[FakeChain; 3], head: u64) {
    for chain in chains {
        let mut state = chain.0.lock().unwrap();
        (state.head, state.final_block, state.withdrawal_block) = (head, Some(head), Some(head));
    }
}

/// A staking watcher over `chains` whose scans start at block 2, so the block before is not the fake chain's block 0,
/// whose hash is zero.
pub(super) fn watcher_from_block_2(chains: &[FakeChain; 3], dir: &Path) -> DepositWatcher<Quorum<FakeChain>> {
    let toml = format!(
        r#"{}
        staking = {{ contract = "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a", cursor_path = "{}", registry = {{ contract = "{REGISTRY}" }} }}
        "#,
        evm_toml(dir, 100).replace("start_block = 0", "start_block = 2"),
        dir.join("staking-cursor.json").display()
    );
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    let quorum =
        Quorum::new(chains.iter().enumerate().map(|(i, chain)| (format!("p{i}"), chain.clone())).collect()).unwrap();
    DepositWatcher::start(quorum, &cfg, CHAIN_ID, VAULT, None).unwrap()
}

async fn counters(node: &Node) -> Option<InputCounters> {
    node.read(|engine| engine.input_counters().cloned()).await
}

async fn completed(node: &Node) -> Option<u64> {
    node.read(|engine| engine.staking().and_then(|staking| staking.completed_through).map(|through| through.block))
        .await
}

#[tokio::test]
async fn a_fresh_log_counts_from_zero_before_the_first_window_and_a_later_stake_names_its_index() {
    let dir = scratch("inputs-fresh");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let account = AccountId([3; 20]);
    let chains = counting_chains(10);
    for chain in &chains {
        chain.0.lock().unwrap().staking.push(staked(2, 1, account, 500));
    }
    let mut watcher = watcher_from_block_2(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    let counters = counters(&node).await.expect("counters recorded");
    // Recorded from zero before the first window, whose stake at block 2 is then the staking contract's first input.
    assert_eq!(counters.staking.map(|staking| staking.count), Some(1));
    assert_eq!(counters.registry, Some(InputCounter::default()));
    assert_eq!(counters.vault, Some(InputCounter::default()));
    assert_eq!((counters.schedule, counters.vote, counters.fault_proof), (None, None, None));

    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.staking.push(staked(13, 2, account, 250));
        state.inputs.counted.get_mut(&STAKING).unwrap().push((13, B256::repeat_byte(0x22)));
    }
    advance(&chains, 14);
    watcher.poll(&node.tx).await.unwrap();
    let staking = node.read(|engine| engine.input_counters().and_then(|counters| counters.staking)).await.unwrap();
    assert_eq!(staking.count, 2, "the stake at block 13 is the staking contract's second input");
    assert_eq!(node.read(move |engine| engine.staked(account)).await, TokenUnits(750));
    node.stop().await;
}

#[tokio::test]
async fn events_mirrored_past_the_completed_frontier_wait_for_the_next_frontier_as_the_mirror_goes_on() {
    let dir = scratch("inputs-mirrored-ahead");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    // A stake mirrored before the log counted anything, with no frontier after it, as after a crash mid-window.
    let account = AccountId([3; 20]);
    let stake = Command::Stake { account, amount: TokenUnits(500), block: 2, chain_ref: "0xa:0".into(), input: None };
    assert!(matches!(node.submit(stake).await.last(), Some(Event::Staked { .. })));
    let chains = counting_chains(10);
    let mut watcher = staking_watcher(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    assert_eq!(counters(&node).await, None, "the counters wait");
    assert_eq!(completed(&node).await, Some(10), "the mirror completed its window");
    watcher.poll(&node.tx).await.unwrap();
    let counters = counters(&node).await.expect("counters recorded at the frontier");
    assert_eq!(counters.staking, Some(InputCounter { count: 1, hash: B256::repeat_byte(0x21) }));
    node.stop().await;
}

#[tokio::test]
async fn a_carried_log_with_stakes_mirrored_again_waits_for_the_re_mirror_as_it_goes_on() {
    let dir = scratch("inputs-carried-ahead");
    let node = Node::start_confirmed(&dir);
    let through = super::super::remirror::carried_node(&node).await;
    // A stake mirrored again before the log counted anything, as on a log carried before the counters.
    let account = AccountId([3; 20]);
    let stake = Command::Stake { account, amount: TokenUnits(500), block: 1, chain_ref: "0xa:0".into(), input: None };
    assert!(matches!(node.submit(stake).await.last(), Some(Event::Staked { .. })));
    let chains = poll_chains(through + 10);
    let toml = format!(
        r#"{}
        staking = {{ contract = "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a", cursor_path = "{}", deployment_block = 0, registry = {{ contract = "{REGISTRY}" }} }}
        "#,
        evm_toml(&dir, through / 4).replace("start_block = 0", &format!("start_block = {}", through + 10)),
        dir.join("staking-cursor.json").display()
    );
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    let quorum =
        Quorum::new(chains.iter().enumerate().map(|(i, chain)| (format!("p{i}"), chain.clone())).collect()).unwrap();
    let mut watcher = DepositWatcher::start(quorum, &cfg, CHAIN_ID, VAULT, None).unwrap();
    watcher.poll(&node.tx).await.unwrap();
    assert_eq!(counters(&node).await, None, "the counters wait for the re-mirror");
    let read = completed(&node).await.expect("the re-mirror read its next window");
    assert!(read < through && read >= 1, "a window below the source's frontier at {through}: {read}");
    node.stop().await;
}

#[tokio::test]
async fn a_refused_init_pages_once_as_the_mirror_goes_on_and_resolves_once_the_counters_are_recorded() {
    let (_guard, mut alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let dir = scratch("inputs-refused");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = counting_chains(10);
    // An input before the scan's start, so the counters wait for its first frontier, with a hash the engine refuses.
    let counted = |hash: B256| {
        for chain in &chains {
            chain.0.lock().unwrap().inputs.counted.insert(STAKING, vec![(1, hash)]);
        }
    };
    counted(B256::ZERO);
    let mut watcher = watcher_from_block_2(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    watcher.poll(&node.tx).await.unwrap();
    let paged = alerts.try_recv().expect("the refusal pages");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("custody_chain_inconsistent", "ERROR"));
    assert_eq!(paged["stage"], "input_counters");
    advance(&chains, 14);
    watcher.poll(&node.tx).await.unwrap();
    assert!(alerts.try_recv().is_err(), "one page an episode");
    assert_eq!(completed(&node).await, Some(14), "the mirror goes on");
    assert_eq!(counters(&node).await, None);

    counted(B256::repeat_byte(0x21));
    watcher.poll(&node.tx).await.unwrap();
    assert!(counters(&node).await.is_some());
    let ended: Vec<_> = std::iter::from_fn(|| resolved.try_recv().ok())
        .filter(|ended| ended["alert_resolved"] == "custody_chain_inconsistent")
        .collect();
    assert_eq!(ended.len(), 1, "the episode ends once: {ended:?}");
    assert_eq!(ended[0]["stage"], "input_counters");
    node.stop().await;
}

#[tokio::test]
async fn an_init_refused_at_the_horizon_stalls_the_poll_and_records_no_counters() {
    let (_guard, mut alerts, _resolved) = crate::test_support::capture_alerts_and_resolutions();
    let dir = scratch("inputs-horizon");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = counting_chains(10);
    for chain in &chains {
        chain.0.lock().unwrap().staking.push(staked(2, 1, AccountId([3; 20]), 500));
    }
    let mut watcher = watcher_from_block_2(&chains, &dir);
    // A sequencer in front of the node's that refuses the init, and only it, at the dispute's horizon.
    let (front, mut requests) = mpsc::channel::<Request>(8);
    let behind = node.tx.clone();
    let sequencer = tokio::spawn(async move {
        let mut inits = 0;
        while let Some(request) = requests.recv().await {
            match request {
                Request::Submit { cmd: Command::Admin(AdminCommand::InitInputCounters(_)), reply } => {
                    inits += 1;
                    if let Some(reply) = reply {
                        let _ = reply.send(vec![Event::TraceHorizonRefused { horizon: 256, boundary: None }]);
                    }
                }
                other => behind.send(other).await.expect("the node's sequencer runs"),
            }
        }
        inits
    });
    watcher.poll(&front).await.unwrap();
    watcher.poll(&front).await.unwrap();
    let paged = alerts.try_recv().expect("the refusal pages");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("custody_chain_inconsistent", "ERROR"));
    assert_eq!(paged["stage"], "input_counters");
    assert!(paged["message"].contains("horizon"), "{paged:?}");
    assert_eq!(counters(&node).await, None, "no counters are recorded");
    assert_eq!(completed(&node).await, None, "and a fresh log's staking mirror still waits for them");
    drop(front);
    assert_eq!(sequencer.await.unwrap(), 2, "the init was sent at each poll and refused");

    // Past the horizon the same watcher records them.
    watcher.poll(&node.tx).await.unwrap();
    assert!(counters(&node).await.is_some());
    node.stop().await;
}

#[tokio::test]
async fn a_fresh_log_mirrors_nothing_until_its_counters_are_recorded_and_counts_the_vault_once_it_has_code() {
    let dir = scratch("inputs-vault-code");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let account = AccountId([3; 20]);
    let chains = counting_chains(10);
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.inputs.vault_from = 20;
        state.staking.push(staked(2, 1, account, 500));
    }
    let mut watcher = watcher_from_block_2(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    assert_eq!(counters(&node).await, None, "the counters wait for the vault's code at the withdrawal-finality tag");
    assert_eq!(completed(&node).await, None, "and the staking mirror waits for them");
    assert_eq!(node.read(move |engine| engine.staked(account)).await, TokenUnits(0));
    advance(&chains, 25);
    watcher.poll(&node.tx).await.unwrap();
    let counters = counters(&node).await.expect("counters recorded");
    assert_eq!(counters.vault, Some(InputCounter::default()), "the vault counted, its absence before not kept");
    assert_eq!(counters.staking.map(|staking| staking.count), Some(1), "the first window checked complete");
    assert_eq!(node.read(move |engine| engine.staked(account)).await, TokenUnits(500));
    node.stop().await;
}

#[tokio::test]
async fn a_carried_genesis_counts_its_stakes_mirrored_again_from_zero_and_the_registry_at_the_sources_frontier() {
    let dir = scratch("inputs-carried");
    let node = Node::start_confirmed(&dir);
    let through = super::super::remirror::carried_node(&node).await;
    let chains = poll_chains(through + 10);
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        // The source log consumed two stakes and a rotation switch by its frontier; a later switch is the new log's.
        state.inputs.counted.insert(STAKING, vec![(1, B256::repeat_byte(0x31)), (2, B256::repeat_byte(0x32))]);
        state
            .inputs
            .counted
            .insert(REGISTRY, vec![(1, B256::repeat_byte(0x41)), (through + 5, B256::repeat_byte(0x42))]);
    }
    let toml = format!(
        r#"{}
        staking = {{ contract = "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a", cursor_path = "{}", deployment_block = 0, registry = {{ contract = "{REGISTRY}" }} }}
        "#,
        evm_toml(&dir, through / 4).replace("start_block = 0", &format!("start_block = {}", through + 10)),
        dir.join("staking-cursor.json").display()
    );
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    let quorum =
        Quorum::new(chains.iter().enumerate().map(|(i, chain)| (format!("p{i}"), chain.clone())).collect()).unwrap();
    let mut watcher = DepositWatcher::start(quorum, &cfg, CHAIN_ID, VAULT, None).unwrap();
    // Recorded before the first window mirrors a stake again, at the source's frontier.
    let _ = watcher.poll(&node.tx).await;
    let counters = node.read(|engine| engine.input_counters().cloned()).await.expect("counters recorded");
    assert_eq!(counters.staking, Some(InputCounter::default()), "the stakes are mirrored again from the deployment");
    assert_eq!(counters.registry, Some(InputCounter { count: 1, hash: B256::repeat_byte(0x41) }));
    assert_eq!(counters.vault, None, "the vault keeps no deposit counter");
    node.stop().await;
}

#[tokio::test]
async fn a_start_that_finds_the_counters_recorded_ends_the_init_stall_an_earlier_process_left_open() {
    let (_guard, mut alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let dir = scratch("inputs-refused-restart");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let chains = counting_chains(10);
    let counted = |hash: B256| {
        for chain in &chains {
            chain.0.lock().unwrap().inputs.counted.insert(STAKING, vec![(1, hash)]);
        }
    };
    counted(B256::ZERO);
    let mut earlier = watcher_from_block_2(&chains, &dir);
    earlier.poll(&node.tx).await.unwrap();
    earlier.poll(&node.tx).await.unwrap();
    let raised = std::iter::from_fn(|| alerts.try_recv().ok())
        .find(|paged| paged["alert"] == "custody_chain_inconsistent")
        .expect("the earlier process's refused init pages");
    assert_eq!(raised["stage"], "input_counters");
    drop(earlier);
    counted(B256::repeat_byte(0x21));
    // A new process records the counters, and one after it finds them recorded: each ends the episode it never raised.
    for process in ["recording", "recorded"] {
        // Each process keeps its own cursors, which a start of the same log takes as far as the log.
        let own = dir.join(process);
        std::fs::create_dir_all(&own).unwrap();
        let mut started = watcher_from_block_2(&chains, &own);
        started.poll(&node.tx).await.unwrap();
        assert!(counters(&node).await.is_some());
        let ended: Vec<_> = std::iter::from_fn(|| resolved.try_recv().ok()).collect();
        let ends = ended.iter().any(|resolution| crate::alerts::resolution::ends_episode(&raised, resolution));
        assert!(ends, "{raised:?} and {ended:?}");
    }
    node.stop().await;
}
