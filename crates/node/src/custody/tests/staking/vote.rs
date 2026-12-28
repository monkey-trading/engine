//! The vote contract's passed proposals mirror only from a vote contract configured over the schedule
//! the registry names, once it is read to record that schedule, and, once the schedule's governance
//! record names a vote contract, only from that one; from `V65` the registry's turn state, read at the
//! frontier once the registry is bound, reaches the engine with it.

use alloy::primitives::Address;
use alloy::sol_types::SolCall;
use engine_core::governance::{GovernanceConfig, command_hash};
use engine_core::protocol::ProtocolVersion;

use super::*;
use crate::custody::evm::GovernanceRecord;
use crate::seed_relay::schedule::TURN_SECS;

const SCHEDULE: Address = Address::repeat_byte(0x5c);
const VOTE: Address = Address::repeat_byte(0x5f);
/// The vote contract the schedule's record names where the configured one is a lookalike.
const RECORDED: Address = Address::repeat_byte(0x6e);

#[tokio::test]
async fn a_vote_contract_recording_another_schedule_stalls_the_poll_before_any_mirror() {
    let dir = scratch("vote-records-schedule");
    let node = governed_node(&dir).await;
    let other = Address::repeat_byte(0x6d);
    let error = vote_watcher(&vote_chains(Some(other)), &dir).poll(&node.tx).await.unwrap_err();
    let PollError::Stalled(Stall::Inconsistent(cause)) = error else { panic!("{error:?}") };
    assert!(cause.to_string().contains(&format!("the vote contract {VOTE} records schedule {other}")), "{cause}");
    assert!(!node.read(|e| e.is_staking_credited(&passed_ref())).await, "a proposal mirrored");
    node.stop().await;
}

#[tokio::test]
async fn a_vote_contract_the_schedules_record_does_not_name_stalls_the_poll_before_any_mirror() {
    let dir = scratch("vote-not-recorded");
    let node = governed_node(&dir).await;
    // The configured contract answers that it votes over the schedule, as a lookalike would, but the
    // schedule's record names the timelock's vote contract.
    let chains = vote_chains(Some(SCHEDULE));
    record(&chains, 0, GovernanceRecord::Set { vote: RECORDED, fault_proof: Address::repeat_byte(0x5e) });
    let error = vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap_err();
    let PollError::Stalled(Stall::Inconsistent(cause)) = error else { panic!("{error:?}") };
    let expected =
        format!("the schedule's governance record names vote contract {RECORDED}, not the configured {VOTE}");
    assert!(cause.to_string().contains(&expected), "{cause}");
    assert!(!node.read(|e| e.is_staking_credited(&passed_ref())).await, "a proposal mirrored");
    node.stop().await;
}

#[tokio::test]
async fn a_catch_up_before_the_record_is_held_to_it_once_it_is_final() {
    let dir = scratch("vote-catch-up-recorded");
    let node = governed_node(&dir).await;
    // The timelock recorded another vote contract at block 8, after the proposal's block 3, and the
    // first window ends at block 3: the record at the release tag's block 10 still holds it.
    let chains = vote_chains(Some(SCHEDULE));
    record(&chains, 8, GovernanceRecord::Set { vote: RECORDED, fault_proof: Address::repeat_byte(0x5e) });
    let error = vote_watcher_ranged(&chains, &dir, 4).poll(&node.tx).await.unwrap_err();
    let PollError::Stalled(Stall::Inconsistent(cause)) = error else { panic!("{error:?}") };
    assert!(cause.to_string().contains(&format!("names vote contract {RECORDED}")), "{cause}");
    assert!(!node.read(|e| e.is_staking_credited(&passed_ref())).await, "a proposal mirrored");
    node.stop().await;
}

#[tokio::test]
async fn the_vote_contract_the_schedules_record_names_mirrors_its_passed_proposals() {
    let dir = scratch("vote-recorded");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    record(&chains, 0, GovernanceRecord::Set { vote: VOTE, fault_proof: Address::repeat_byte(0x5e) });
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert!(node.read(|e| e.is_staking_credited(&passed_ref())).await);
    node.stop().await;
}

#[tokio::test]
async fn a_record_naming_nothing_yet_binds_by_the_contracts_answer_and_is_read_again_until_it_names_one() {
    let dir = scratch("vote-record-unset");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    record(&chains, 11, GovernanceRecord::Set { vote: RECORDED, fault_proof: Address::repeat_byte(0x5e) });
    let mut watcher = vote_watcher(&chains, &dir);
    // At block 10 the record names nothing: the contract's own answer binds it.
    watcher.poll(&node.tx).await.unwrap();
    assert!(node.read(|e| e.is_staking_credited(&passed_ref())).await);
    // A later window's release tag is past the timelock's record of another contract.
    advance(&chains, 12);
    let error = watcher.poll(&node.tx).await.unwrap_err();
    let PollError::Stalled(Stall::Inconsistent(cause)) = error else { panic!("{error:?}") };
    assert!(cause.to_string().contains(&format!("names vote contract {RECORDED}")), "{cause}");
    node.stop().await;
}

#[tokio::test]
async fn the_record_of_a_schedule_the_registry_does_not_name_is_not_read_until_it_does() {
    let dir = scratch("vote-record-unnamed");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    record(&chains, 0, GovernanceRecord::Set { vote: RECORDED, fault_proof: Address::repeat_byte(0x5e) });
    // The registry names no schedule yet, so nothing vouches for the configured one's record.
    for chain in &chains {
        chain.0.lock().unwrap().schedule.named = Address::ZERO;
    }
    let mut watcher = vote_watcher(&chains, &dir);
    watcher.poll(&node.tx).await.unwrap();
    // The timelock names the schedule: its record holds from the next window.
    for chain in &chains {
        chain.0.lock().unwrap().schedule.named = SCHEDULE;
    }
    advance(&chains, 12);
    let error = watcher.poll(&node.tx).await.unwrap_err();
    let PollError::Stalled(Stall::Inconsistent(cause)) = error else { panic!("{error:?}") };
    assert!(cause.to_string().contains(&format!("names vote contract {RECORDED}")), "{cause}");
    node.stop().await;
}

#[tokio::test]
async fn a_vote_event_before_the_vote_contract_is_read_to_name_the_schedule_stalls_the_poll() {
    let dir = scratch("vote-unbound-event");
    let node = governed_node(&dir).await;
    // The vote contract has no code at the window's end, so no read has bound it, yet the window
    // names its passed proposal: a contradiction, not an event to mirror.
    let error = vote_watcher(&vote_chains(None), &dir).poll(&node.tx).await.unwrap_err();
    let PollError::Stalled(Stall::Inconsistent(cause)) = error else { panic!("{error:?}") };
    assert!(cause.to_string().contains("the vote contract has not been read to name the schedule"), "{cause}");
    assert!(!node.read(|e| e.is_staking_credited(&passed_ref())).await, "a proposal mirrored");
    node.stop().await;
}

#[tokio::test]
async fn the_vote_contract_over_the_configured_schedule_mirrors_its_passed_proposals() {
    let dir = scratch("vote-bound");
    let node = governed_node(&dir).await;
    vote_watcher(&vote_chains(Some(SCHEDULE)), &dir).poll(&node.tx).await.unwrap();
    // Credited once; with rotation off the engine refuses what it carries.
    assert!(node.read(|e| e.is_staking_credited(&passed_ref())).await);
    assert!(node.read(|e| e.governance().restrictions.is_empty()).await);
    // The frontier carries the registry's state: no turn names the operator.
    assert_eq!(progress_turns(&dir), [Some(None)]);
    node.stop().await;
}

#[tokio::test]
async fn the_turn_the_registry_names_the_operator_by_reaches_the_engine_with_the_frontier() {
    let dir = scratch("vote-named-turn");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    // Blocks are twelve seconds apart: the turn started with block 1, before the window's end.
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.schedule.named_turn_until = Some(TURN_SECS + 12);
        // A later turn the schedule has drawn is not the one that names the operator now.
        state.schedule.turns_run_until = 2 * TURN_SECS + 600;
    }
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert_eq!(node.read(|e| e.governance().turns_from).await, Some(12_000));
    assert_eq!(progress_turns(&dir), [Some(Some(12_000))]);
    // Read at the frontier the engine records, and only there.
    let frontier = node.read(|e| e.staking().and_then(|staking| staking.completed_through)).await.expect("progress");
    let reads = chains[0].0.lock().unwrap().schedule.turn_reads.clone();
    assert_eq!(reads, [BlockRef { number: frontier.block, hash: frontier.block_hash }]);
    node.stop().await;
}

#[tokio::test]
async fn a_drawn_turn_yet_to_start_reaches_the_engine_when_none_names_the_operator() {
    // Blocks are twelve seconds apart and the window ends at block 10, at 120 s.
    let boundary_s = 300;
    let dir = scratch("vote-upcoming-turn");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    chains.iter().for_each(|chain| chain.0.lock().unwrap().schedule.turns_run_until = TURN_SECS + boundary_s);
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert_eq!(progress_turns(&dir), [Some(Some(300_000))]);
    assert_eq!(node.read(|e| e.governance().turns_from).await, Some(300_000));
    node.stop().await;
    // A last drawn turn that began before the block is not upcoming: the registry would name it.
    let dir = scratch("vote-started-turn");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    chains.iter().for_each(|chain| chain.0.lock().unwrap().schedule.turns_run_until = TURN_SECS + 12);
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert_eq!(progress_turns(&dir), [Some(None)]);
    node.stop().await;
    // The registry names a schedule, or none: a registry with none draws no turn from the schedule.
    let dir = scratch("vote-upcoming-turn-unnamed");
    let node = governed_node(&dir).await;
    let chains = vote_chains(Some(SCHEDULE));
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.schedule.turns_run_until = TURN_SECS + boundary_s;
        state.schedule.named = Address::ZERO;
    }
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert_eq!(progress_turns(&dir), [Some(None)]);
    node.stop().await;
}

#[tokio::test]
async fn before_v67_no_frontier_carries_a_drawn_turn_yet_to_start() {
    let dir = scratch("vote-upcoming-turn-v65");
    let node = governed_node_at(&dir, ProtocolVersion::V65).await;
    let chains = vote_chains(Some(SCHEDULE));
    chains.iter().for_each(|chain| chain.0.lock().unwrap().schedule.turns_run_until = TURN_SECS + 300);
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert_eq!(progress_turns(&dir), [Some(None)]);
    node.stop().await;
}

#[tokio::test]
async fn before_v65_or_without_the_registry_bound_no_frontier_carries_the_registrys_turn() {
    // A node at `V56`: the frontier advances, with no read and no turn.
    let dir = scratch("vote-named-turn-v56");
    let node = governed_node_at(&dir, ProtocolVersion::V56).await;
    let chains = vote_chains(Some(SCHEDULE));
    chains.iter().for_each(|chain| chain.0.lock().unwrap().schedule.named_turn_until = Some(TURN_SECS + 12));
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert!(node.read(|e| e.staking().and_then(|staking| staking.completed_through)).await.is_some());
    assert!(chains[0].0.lock().unwrap().schedule.turn_reads.is_empty());
    assert_eq!(progress_turns(&dir), [None]);
    node.stop().await;
    // A window ending before the staking contract's deployment binds no registry: no read either.
    let dir = scratch("vote-named-turn-unbound");
    let node = governed_node(&dir).await;
    let chains = poll_chains(10);
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.staking_deployed_at = Some(1_000);
        state.schedule.vote = Some((VOTE, None));
        state.schedule.named_turn_until = Some(TURN_SECS + 12);
    }
    vote_watcher(&chains, &dir).poll(&node.tx).await.unwrap();
    assert!(chains[0].0.lock().unwrap().schedule.turn_reads.is_empty());
    assert_eq!(progress_turns(&dir), [None]);
    node.stop().await;
}

#[test]
fn the_registrys_rotation_state_decodes_as_the_named_turns_boundary() {
    use crate::custody::registry::{decode_named_turn, rotationStateCall, rotationStateReturn};
    let answer = |generation, until| -> alloy::primitives::Bytes {
        let state = rotationStateReturn { enabled: true, release: B256::ZERO, generation, until };
        rotationStateCall::abi_encode_returns(&state).into()
    };
    assert_eq!(decode_named_turn(&answer(0, TURN_SECS + 60)).unwrap(), None, "no turn names the operator");
    assert_eq!(decode_named_turn(&answer(3, TURN_SECS + 60)).unwrap(), Some(60_000));
    assert!(decode_named_turn(&answer(3, 60)).is_err(), "a turn that ends within its first turn");
    assert!(decode_named_turn(&alloy::primitives::Bytes::from_static(b"no")).is_err());
}

#[tokio::test]
async fn a_failing_upcoming_turn_read_stalls_the_poll_with_no_frontier_until_it_succeeds() {
    use super::super::fakes::schedule::TurnsRunUntilFault::{Refused, Undecodable};
    // The upcoming turn's end: a turn plus five minutes, so its boundary is 300 s, after the window and
    // within a draw lead of it.
    type Fault = fn(&mut ChainState);
    let cases: [(&str, Fault); 4] = [
        // The poll's binding check reads the schedule first and its governance record check second; the
        // turn lookup's read is the third.
        ("schedule", |state| state.schedule.named_reads_answered = Some(2)),
        ("refused", |state| state.schedule.turns_run_until_fault = Some(Refused)),
        ("undecodable", |state| state.schedule.turns_run_until_fault = Some(Undecodable)),
        ("under-a-day", |state| state.schedule.turns_run_until = 60),
    ];
    for (name, fail) in cases {
        let dir = scratch(&format!("vote-upcoming-fails-{name}"));
        let node = governed_node(&dir).await;
        let chains = vote_chains(Some(SCHEDULE));
        for chain in &chains {
            let mut state = chain.0.lock().unwrap();
            state.schedule.turns_run_until = TURN_SECS + 300;
            fail(&mut state);
        }
        let mut watcher = vote_watcher(&chains, &dir);
        let error = watcher.poll(&node.tx).await.unwrap_err();
        assert!(matches!(error, PollError::Stalled(Stall::Rpc(_))), "{name}: {error:?}");
        assert!(progress_turns(&dir).is_empty(), "{name}: a frontier reached the log");
        assert!(node.read(|e| e.staking().and_then(|staking| staking.completed_through)).await.is_none(), "{name}");
        assert!(!dir.join("staking-cursor.json").exists(), "{name}: the cursor moved");
        // The read recovers: the retry reaches the engine with the upcoming boundary.
        for chain in &chains {
            let mut state = chain.0.lock().unwrap();
            state.schedule.named_reads_answered = None;
            state.schedule.turns_run_until_fault = None;
            state.schedule.turns_run_until = TURN_SECS + 300;
        }
        watcher.poll(&node.tx).await.unwrap();
        assert_eq!(progress_turns(&dir), [Some(Some(300_000))], "{name}");
        assert_eq!(node.read(|e| e.governance().turns_from).await, Some(300_000), "{name}");
        node.stop().await;
    }
}

#[test]
fn the_schedules_last_drawn_turn_decodes_as_its_boundary() {
    use crate::custody::registry::{decode_last_drawn_turn, turnsRunUntilCall};
    let answer = |until: u64| -> alloy::primitives::Bytes { turnsRunUntilCall::abi_encode_returns(&until).into() };
    assert_eq!(decode_last_drawn_turn(&answer(0)).unwrap(), None, "no turn drawn");
    assert_eq!(decode_last_drawn_turn(&answer(TURN_SECS + 60)).unwrap(), Some(60_000));
    assert!(decode_last_drawn_turn(&answer(60)).is_err(), "a turn that ends within its first turn");
    assert!(decode_last_drawn_turn(&answer(u64::MAX)).is_err(), "an end past i64 milliseconds");
    assert!(decode_last_drawn_turn(&alloy::primitives::Bytes::from_static(b"no")).is_err());
}

/// The registry turn state each staking frontier in the log in `dir` carried, in order.
fn progress_turns(dir: &Path) -> Vec<Option<Option<engine_core::types::Millis>>> {
    crate::test_support::log_entries(&dir.join("log"))
        .into_iter()
        .filter_map(|entry| match entry {
            crate::log::LogEntry::Command(entry) => match entry.sequenced.cmd {
                Command::StakingProgress { named_turn, .. } => Some(named_turn),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// A node with staking initialised and the vote contract recorded.
async fn governed_node(dir: &Path) -> Node {
    let node = Node::start_confirmed(dir);
    init_staking(&node).await;
    let config = GovernanceConfig { vote: AccountId(VOTE.0.0), restriction_ttl_ms: 86_400_000 };
    assert_eq!(node.submit(Command::Admin(AdminCommand::SetGovernance(config))).await, [Event::AdminApplied]);
    node
}

/// `governed_node` under `version` rather than the latest.
async fn governed_node_at(dir: &Path, version: ProtocolVersion) -> Node {
    let node = Node::start_confirmed(dir);
    let activation = Command::Admin(AdminCommand::ActivateProtocol { version });
    assert_eq!(node.submit(activation).await, [Event::AdminApplied]);
    let start = crate::test_support::trusted_now().latest_ms + 60_000;
    let config =
        StakingConfig { liquidity_floor: Fixed::ONE, epoch_ms: 30 * 60_000, start_ms: start, cooldown_ms: 86_400_000 };
    assert_eq!(node.submit(Command::Admin(AdminCommand::InitStaking(config))).await, [Event::AdminApplied]);
    let config = GovernanceConfig { vote: AccountId(VOTE.0.0), restriction_ttl_ms: 86_400_000 };
    assert_eq!(node.submit(Command::Admin(AdminCommand::SetGovernance(config))).await, [Event::AdminApplied]);
    node
}

/// The passed proposal's event: a fast-path reduce-only restriction.
fn passed() -> StakingEvent {
    let command = AdminCommand::SetReduceOnly { market: None, reduce_only: true };
    let bytes = serde_json::to_vec(&command).unwrap().into();
    let kind = StakingEventKind::ProposalPassed {
        proposal: 1,
        set: 1,
        fast: true,
        yes_weight: 70,
        total_weight: 100,
        command_hash: command_hash(&command),
        command: Some(Box::new(command)),
        bytes,
    };
    event(3, 2, kind)
}

fn passed_ref() -> String {
    passed().chain_ref()
}

/// Chains whose registry names the schedule, which records the registry, and whose vote contract
/// records `schedule`, with a window holding the passed proposal.
fn vote_chains(schedule: Option<Address>) -> [FakeChain; 3] {
    let chains = poll_chains(10);
    for chain in &chains {
        let mut state = chain.0.lock().unwrap();
        state.schedule.named = SCHEDULE;
        state.schedule.registry = Some(REGISTRY);
        state.schedule.vote = Some((VOTE, schedule));
        state.staking.push(passed());
    }
    chains
}

/// Sets what the schedule's governance record names from block `from` on, on every chain.
fn record(chains: &[FakeChain; 3], from: u64, record: GovernanceRecord) {
    for chain in chains {
        chain.0.lock().unwrap().schedule.record = Some((from, record));
    }
}

/// Moves every chain's head and tags to `head`, for a later window.
fn advance(chains: &[FakeChain; 3], head: u64) {
    for chain in chains {
        let mut state = chain.0.lock().unwrap();
        state.head = head;
        state.final_block = Some(head);
        state.withdrawal_block = Some(head);
    }
}

/// The confirmed watcher over `chains`, configured with the fake chain's registry, the schedule and
/// the vote contract.
fn vote_watcher(chains: &[FakeChain; 3], dir: &Path) -> DepositWatcher<Quorum<FakeChain>> {
    vote_watcher_ranged(chains, dir, 100)
}

/// `vote_watcher`, reading at most `range` blocks a window.
fn vote_watcher_ranged(chains: &[FakeChain; 3], dir: &Path, range: u64) -> DepositWatcher<Quorum<FakeChain>> {
    let toml = format!(
        r#"{}
        staking = {{ contract = "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a", cursor_path = "{}", registry = {{ contract = "{REGISTRY}", schedule = "{SCHEDULE}", vote = {{ contract = "{VOTE}", restriction_ttl = "1d" }} }} }}
        "#,
        evm_toml(dir, range),
        dir.join("staking-cursor.json").display()
    );
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    let quorum =
        Quorum::new(chains.iter().enumerate().map(|(i, chain)| (format!("p{i}"), chain.clone())).collect()).unwrap();
    DepositWatcher::start(quorum, &cfg, CHAIN_ID, VAULT, None).unwrap()
}
