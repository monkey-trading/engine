//! From `V121`, the input counters at the watcher: `InitInputCounters` (`init`), and each mirrored event of a counted
//! source naming its index, its block's time and the fields its record holds, once each contract's count at the
//! window's end is the log's and the window's.

use std::collections::BTreeMap;

use alloy::primitives::{Address, Bytes};
use alloy::sol_types::SolCall;
use engine_core::command::Command;
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, InputSource};
use engine_core::staking::StakeSlash;

use super::*;
use crate::custody::evm::VaultDeposit;

mod init;
mod sources;

/// The custody tests' staking contract, which the registry records as the one it deployed.
const STAKING: Address = Address::repeat_byte(0x5a);
/// The vault's deposit counter on the fake chain.
const DEPOSITS: Address = Address::repeat_byte(0xd1);

alloy::sol! {
    function inputCount() external view returns (uint256);
}

/// `StubReader`'s events, whose contracts in the map count that many inputs at every block, any other reverting.
struct Counting(StubReader, BTreeMap<Address, u64>);

impl VaultReader for Counting {
    async fn identity(&self) -> anyhow::Result<crate::custody::evm::VaultIdentity> {
        self.0.identity().await
    }
    async fn finality(&self) -> anyhow::Result<Finality> {
        self.0.finality().await
    }
    async fn headers(&self, from: u64, to: u64) -> anyhow::Result<Vec<BlockLink>> {
        self.0.headers(from, to).await
    }
    async fn deposits(&self, from: u64, to: u64) -> anyhow::Result<Vec<VaultDeposit>> {
        self.0.deposits(from, to).await
    }
    async fn deposit_count(&self, at: BlockRef) -> anyhow::Result<u64> {
        self.0.deposit_count(at).await
    }
    async fn staking_events(&self, from: u64, to: BlockRef) -> anyhow::Result<Vec<StakingEvent>> {
        self.0.staking_events(from, to).await
    }
    async fn pinned_staking_events(&self, blocks: &[BlockRef]) -> anyhow::Result<Vec<StakingEvent>> {
        self.0.pinned_staking_events(blocks).await
    }
    async fn contract_call_or_revert(&self, _at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Option<Bytes>> {
        anyhow::ensure!(data == inputCountCall {}.abi_encode(), "only counts are read");
        Ok(self.1.get(&to).map(|count| inputCountCall::abi_encode_returns(&U256::from(*count)).into()))
    }
}

/// Counts the staking contract and the registry from zero, as a log with no staking frontier yet records them.
async fn count_from_zero(node: &Node) {
    let counters = InputCounters {
        staking: Some(InputCounter::default()),
        registry: Some(InputCounter::default()),
        ..Default::default()
    };
    let init = InputCountersInit { block: 0, block_hash: B256::repeat_byte(1), counters };
    assert_eq!(node.submit(Command::Admin(AdminCommand::InitInputCounters(init))).await, [Event::AdminApplied]);
}

/// Mirrors `events` over blocks 1 to 3, the staking contract and the registry counting as `counts` says.
async fn mirror_counted(
    node: &Node,
    events: &[StakingEvent],
    counts: [(Address, u64); 2],
    cursor: &mut StakingCursor,
    dir: &Path,
) -> Result<(), PollError> {
    let reader = Counting(StubReader(events.to_vec()), BTreeMap::from(counts));
    let sources = [(InputSource::Staking, STAKING), (InputSource::Registry, REGISTRY)];
    let mut range = AdaptiveSize::new(1_000);
    let window = (1, end_at(3), None);
    let path = dir.join("staking-cursor.json");
    mirror(&reader, &node.tx, cursor, &path, &mut range, window, (true, true, true, true), (None, false), &sources)
        .await
}

/// The counter after `records`, each a command's event and its block's time, as its contract counts them.
fn chained(records: &[(Command, u64)]) -> InputCounter {
    records.iter().fold(InputCounter::default(), |counter, (cmd, time)| {
        counter
            .chain(&cmd.input_record(*time).expect("a counted event's record").as_record())
            .expect("a count that advances")
    })
}

/// A window's stake, slash and rotation switch, the account they move and the commands the engine counts them as.
fn window() -> (Vec<StakingEvent>, AccountId, [(Command, u64); 3]) {
    let account = AccountId([7; 20]);
    let slash = slashed_kind(account, 200);
    let switch = StakingEventKind::RotationChanged { enabled: true, election_cancelled: false };
    let events = vec![staked(1, 1, account, 500), event(2, 2, slash), event(3, 3, switch)];
    let reference = |tx: u8| format!("{}:0", B256::repeat_byte(tx));
    let stake = Command::Stake { account, amount: TokenUnits(500), block: 1, chain_ref: reference(1), input: None };
    let slashed = Command::Slash(StakeSlash {
        account,
        amount: TokenUnits(200),
        block: 2,
        chain_ref: reference(2),
        slasher: Some(AccountId([0xd5; 20])),
        recipient: Some(AccountId([0xe5; 20])),
        unstaking: Some(TokenUnits(0)),
        bond: Some(TokenUnits(0)),
        input: None,
    });
    let switched = Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: 3,
        chain_ref: reference(3),
        input: None,
    };
    // The stub chain's block n is n * 12 seconds.
    (events, account, [(stake, 12), (slashed, 24), (switched, 36)])
}

#[tokio::test]
async fn a_counted_event_names_its_index_its_blocks_time_and_its_records_fields() {
    let dir = scratch("inputs-mirror");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    count_from_zero(&node).await;
    let (events, account, [stake, slash, switch]) = window();
    let mut cursor = cursor_at(1);
    mirror_counted(&node, &events, [(STAKING, 2), (REGISTRY, 1)], &mut cursor, &dir).await.unwrap();
    assert_eq!(cursor.next_block, 4);
    assert_eq!(node.read(move |engine| engine.staked(account)).await, TokenUnits(300));
    let counters = node.read(|engine| engine.input_counters().cloned()).await.unwrap();
    assert_eq!(counters.staking, Some(chained(&[stake.clone(), slash.clone()])));
    assert_eq!(counters.registry, Some(chained(std::slice::from_ref(&switch))));

    // Read again, as after a restart, the window names nothing the engine has credited, and the counts still hold.
    let mut lagging = cursor_at(1);
    mirror_counted(&node, &events, [(STAKING, 2), (REGISTRY, 1)], &mut lagging, &dir).await.unwrap();
    let again = node.read(|engine| engine.input_counters().cloned()).await.unwrap();
    assert_eq!(again, counters);
    node.stop().await;
}

#[tokio::test]
async fn a_window_its_contract_counts_more_events_in_stalls_before_any_mirror() {
    let dir = scratch("inputs-incomplete");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    count_from_zero(&node).await;
    let (events, account, _) = window();
    let mut cursor = cursor_at(1);
    // The staking contract counts a third event the log read left out.
    let stalled = mirror_counted(&node, &events, [(STAKING, 3), (REGISTRY, 1)], &mut cursor, &dir).await.unwrap_err();
    assert!(matches!(stalled, PollError::Stalled(Stall::Unsettled(_))), "{stalled:?}");
    assert!(format!("{stalled:?}").contains("counts 3 events by block 3"), "{stalled:?}");
    assert_eq!(cursor.next_block, 1);
    assert_eq!(node.read(move |engine| engine.staked(account)).await, TokenUnits(0));
    let counters = node.read(|engine| engine.input_counters().cloned()).await.unwrap();
    assert_eq!(counters.staking, Some(InputCounter::default()), "nothing was consumed");
    // A contract that counts nothing where the log counts its events is a contradiction.
    let reader = Counting(StubReader(events.clone()), BTreeMap::from([(STAKING, 2)]));
    let sources = [(InputSource::Staking, STAKING), (InputSource::Registry, REGISTRY)];
    let (mut range, path) = (AdaptiveSize::new(1_000), dir.join("staking-cursor.json"));
    let bound = (true, true, true, true);
    let refused =
        mirror(&reader, &node.tx, &mut cursor, &path, &mut range, (1, end_at(3), None), bound, (None, false), &sources)
            .await
            .unwrap_err();
    assert!(matches!(refused, PollError::Stalled(Stall::Inconsistent(_))), "{refused:?}");
    node.stop().await;
}

#[tokio::test]
async fn a_counted_event_the_engine_rejects_consumes_its_index_and_stalls_naming_the_rejection() {
    let dir = scratch("inputs-rejected");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    count_from_zero(&node).await;
    let account = AccountId([7; 20]);
    // An unstake the engine refuses on its merits, as nothing is staked: the contract emitted it all the same.
    let events = [unstaked(1, 1, account, 500)];
    let mut cursor = cursor_at(1);
    let stalled = mirror_counted(&node, &events, [(STAKING, 1), (REGISTRY, 0)], &mut cursor, &dir).await.unwrap_err();
    assert!(matches!(stalled, PollError::Stalled(Stall::Rejected(_))), "{stalled:?}");
    assert!(format!("{stalled:?}").contains("a staking event rejected as InsufficientStake"), "{stalled:?}");
    assert_eq!(cursor.next_block, 1, "the cursor holds");
    let staking = node.read(|engine| engine.input_counters().and_then(|counters| counters.staking)).await.unwrap();
    assert_eq!(staking.count, 1, "the rejected event consumed its index");
    // Read again, the event is still uncredited while its index is consumed, so the window does not add up.
    let again = mirror_counted(&node, &events, [(STAKING, 1), (REGISTRY, 0)], &mut cursor, &dir).await.unwrap_err();
    assert!(format!("{again:?}").contains("has consumed 1 and the window holds 1 more"), "{again:?}");
    node.stop().await;
}

#[tokio::test]
async fn a_log_that_counts_nothing_mirrors_its_events_as_before() {
    let dir = scratch("inputs-uncounted");
    let node = Node::start_confirmed(&dir);
    init_staking(&node).await;
    let (events, account, _) = window();
    let mut cursor = cursor_at(1);
    // No count is read: the contracts' answers would not line up with a log that counts nothing.
    mirror_counted(&node, &events, [(STAKING, 9), (REGISTRY, 9)], &mut cursor, &dir).await.unwrap();
    assert_eq!(node.read(move |engine| engine.staked(account)).await, TokenUnits(300));
    assert!(node.read(|engine| engine.input_counters().is_none()).await);
    node.stop().await;
}
