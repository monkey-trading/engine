//! The watcher's input proof dev scenario (`scripts/dev-input-proofs.sh`), on Anvil, each leg a chain of its own with
//! `InputProof` among the vault's dispute contracts. In each of three legs, a node whose mock enclave signs counts its
//! inputs and posts checkpoints. With the custody quorum's proxies paused, so its own custody watcher reads nothing,
//! the scenario feeds its sequencer a lying log:
//! 1. a deposit the vault never took, credited and finalised, so the deposit counter counts one past the vault's (a
//!    vault mismatch);
//! 2. a later `Staked` event counted in the place of the one before it, which the log skips (a staking mismatch);
//! 3. the vault's deposits counted as they were while the node's clock passes a deposit by the allowed lag (stale);
//!    the node's configuration names no input proof, so it holds no checkpoint for the lag.
//!
//! The checkpoints the node signs over the lie are relayed to the vault from its log, as anyone may relay them, since
//! its checkpoint worker posts none over collateral it finds diverged; where its checkpoint gates sign none, one is
//! signed with its key. A watcher over a copy of the node's log, configured to prove and naming the input proof,
//! keeps the vault's checkpoints with it, pages `watch_inputs_false` for each checkpoint over the lie, naming the seq,
//! epoch, source and kind, and proves the first; the vault strikes the epoch and refuses the checkpoint, and the
//! commitment the watcher computes is the input proof's own. In the fourth leg, the chain finalises two blocks behind
//! its head. A deposit the node credited is undone by a reorganisation before it is final, and lands again. So does the
//! checkpoint the node posted in the deposit's block, which the node posts again. The watcher judges the checkpoints at
//! a final block, and proves and pages nothing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::DEPLOYER_DIGEST;
use super::chain::Chain;
use super::node::Node;
use crate::checkpoints::scenario::deploy;
use crate::checkpoints::store::checkpointAtCall;
use crate::clock::Clock;
use crate::tee::EnclaveKey;
use crate::test_support::{Alert, capture_alerts_and_field_everywhere, wait_for};

mod lies;
mod watching;

use watching::Watching;

sol! {
    function setRegistry(address registry_) external;
    function mint(address to, uint256 amount) external;
    function approve(address spender, uint256 amount) external returns (bool);
    function depositFor(address account, uint256 amount) external returns (uint256);
    function latestSeq() external view returns (uint64);
    function hasCheckpoint() external view returns (bool);
    function epochStruck(uint64 epoch) external view returns (bool);
    function checkpointEpochAt(uint64 seq) external view returns (uint64);
}

/// The challenge window of a vault whose strikes the legs read: long enough that the false checkpoint is inside it.
const WINDOW_SECS: u64 = 3 * 3_600;
/// What each deposit and stake moves: 1,000 USDC and 100 MONKEY.
const DEPOSIT_UNITS: u64 = 1_000_000_000;
const STAKE_UNITS: u64 = 100;

/// A leg's chain, the node over it and its signing key, and the `LogHeads` contract the watcher reads.
struct Stage {
    chain: Chain,
    node: Node,
    key: Arc<EnclaveKey>,
    log_heads: Address,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-input-proofs.sh runs it"]
async fn dev_scenario_a_watcher_proves_false_input_counters_and_an_honest_reorganisation_strikes_nothing() {
    // The node's tasks run on the runtime's workers: their alerts are captured too, and printed while a leg waits.
    // Each judgment of a checkpoint's counters is logged with its seq, whether its block was final and its vault count.
    let (mut alerts, mut judged) = capture_alerts_and_field_everywhere("inputs_judged");
    let started = Instant::now();

    // 1. A deposit the vault never took.
    let mut stage = Stage::start(false, &mut alerts).await;
    let trader = stage.chain.accounts[3];
    stage.deposit(trader, &mut alerts).await;
    stage.post_through(&mut alerts).await;
    stage.chain.hold_custody_reads(true);
    let id = lies::credit_invented_deposit(&stage.chain, &stage.node, trader, DEPOSIT_UNITS).await;
    println!("PASS: the node's log credits deposit {id}, which the vault never took, past the vault's count");
    let lie = stage.sign_past(&mut alerts).await;
    let watching = Watching::over(stage, &mut alerts, "vault").await;
    let posted = watching.post_lie(lie).await;
    watching.proven(posted, ("vault", "mismatch")).await;

    // 2. A `Staked` event counted in place of the one before it.
    let mut stage = Stage::start(false, &mut alerts).await;
    let named = setRegistryCall { registry_: stage.chain.registry }.abi_encode();
    stage.chain.govern_each(vec![(stage.chain.vault, named)]).await;
    let (first, second, third) = (stage.chain.accounts[4], stage.chain.accounts[5], stage.chain.accounts[6]);
    stage.chain.stake(first, super::monkey(STAKE_UNITS)).await;
    stage.until(("the first stake to mirror", false), |e| staking_count(e) >= 1, &mut alerts).await;
    stage.chain.hold_custody_reads(true);
    let skipped = stage.chain.stake(second, super::monkey(STAKE_UNITS)).await;
    let counted = stage.chain.stake(third, super::monkey(STAKE_UNITS)).await;
    lies::count_in_place_of(&stage.chain, &stage.node, &skipped, &counted).await;
    println!("PASS: the node's log counts the third stake's event in place of the second's, which it skips");
    let lie = stage.sign_past(&mut alerts).await;
    let watching = Watching::over(stage, &mut alerts, "staking").await;
    let posted = watching.post_lie(lie).await;
    watching.proven(posted, ("staking", "mismatch")).await;

    // 3. A deposit left out past the allowed lag. The node names no input proof, so it holds no checkpoint for the lag.
    let mut stage = Stage::start(false, &mut alerts).await;
    stage.deposit(trader, &mut alerts).await;
    stage.chain.hold_custody_reads(true);
    stage.chain.fund(Some(trader), U256::from(DEPOSIT_UNITS)).await;
    let made = stage.chain.latest_timestamp().await;
    let lag = super::chain::INPUT_LAG_SECS;
    stage.node.advance_to(((made + lag + 300) as Millis) * 1000).await;
    // The first command past the lag, from which every checkpoint is stale.
    stage.node.submit(engine_core::command::Command::Tick).await;
    println!("PASS: deposit 2 was made at {made} s, and the node's clock is past it by the allowed lag of {lag} s");
    let lie = stage.sign_past(&mut alerts).await;
    let watching = Watching::over(stage, &mut alerts, "stale").await;
    let posted = watching.post_lie(lie).await;
    watching.proven(posted, ("vault", "stale")).await;

    // 4. An honest reorganisation of a pending deposit, and of a checkpoint the node posted in its block.
    let mut stage = Stage::start(true, &mut alerts).await;
    stage.deposit(trader, &mut alerts).await;
    stage.post_through(&mut alerts).await;
    // With blocks mined only when the scenario asks, no post the node makes finalises the deposit before the
    // reorganisation undoes it.
    stage.chain.automine(false).await;
    stage.until_post_waits(&mut alerts).await;
    let before = stage.chain.rpc_result("evm_snapshot", json!([])).await;
    let kept = stage.chain.view(stage.chain.vault, latestSeqCall {}).await;
    deposit_in_one_block(&stage.chain, trader).await;
    let undone = stage.chain.view(stage.chain.vault, latestSeqCall {}).await;
    assert!(undone > kept, "the node's checkpoint is in the deposit's block");
    let store = crate::checkpoints::store::address(AccountId(stage.chain.vault.into()));
    let root = stage.chain.view(store, checkpointAtCall { seq: undone }).await.root;
    let credited = |e: &engine_core::Engine| vault_count(e) == 1 && pending(e);
    stage.until(("the deposit to credit, pending", false), credited, &mut alerts).await;
    stage.chain.rpc("evm_revert", json!([before])).await;
    assert_eq!(stage.chain.view(stage.chain.vault, latestSeqCall {}).await, kept, "the reorganisation undid it");
    stage.chain.automine(true).await;
    stage.until(("the reorganisation to reverse the credit", false), |e| !pending(e), &mut alerts).await;
    stage.chain.fund(Some(trader), U256::from(DEPOSIT_UNITS)).await;
    stage.chain.finalize().await;
    stage.until(("the deposit to land again and finalise", true), |e| vault_count(e) == 2, &mut alerts).await;
    println!("PASS: a deposit credited while pending was undone by a reorganisation, and counted once it landed again");
    let posted = stage.post_through(&mut alerts).await;
    stage.chain.finalize().await;
    let reposted = stage.chain.view(store, checkpointAtCall { seq: undone }).await.root;
    assert_eq!(reposted, root, "the node posts the checkpoint the reorganisation undid again");
    println!("PASS: checkpoint {undone}, posted in the deposit's block and undone with it, was posted again");
    // The judgments of the legs before, on chains of their own, are let go.
    while judged.try_recv().is_ok() {}
    let watching = Watching::over(stage, &mut alerts, "honest").await;
    watching.nothing_proven(posted, 2, &mut judged).await;

    println!("PASS: the input proof dev scenario ran in {:?}", started.elapsed());
}

impl Stage {
    /// A chain with `InputProof` among its vault's dispute contracts, finalising two blocks behind its head when
    /// `trailing`, a `LogHeads` over its vault, and a node on it posting checkpoints, which counts every source it
    /// mirrors.
    async fn start(trailing: bool, alerts: &mut UnboundedReceiver<Alert>) -> Self {
        let key = Arc::new(EnclaveKey::generate());
        let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
        let mut chain = match trailing {
            true => Chain::start_with_trailing_finality(&key, &deployer, DEPLOYER_DIGEST).await,
            false => Chain::start_with_window(&key, &deployer, WINDOW_SECS).await,
        };
        chain.hybrid_operator = true;
        // The node's checkpoint worker takes a checkpoint as final at the chain's release tag, as a node's worker reads its
        // withdrawal finality tag. A reorganisation can then undo a checkpoint it posted, but never one it took as final.
        chain.poster_finality = chain.release_tag;
        let args = (chain.vault,).abi_encode_params();
        let log_heads = deploy(&chain.provider, chain.accounts[0], "LogHeads.sol/LogHeads.json", &args).await;
        let node = Node::start_posting_checkpoints(&chain, key.clone()).await;
        let mut stage = Stage { chain, node, key, log_heads };
        let counted =
            |e: &engine_core::Engine| e.input_counters().is_some_and(|c| c.vault.is_some() && c.staking.is_some());
        stage.until(("the input counters", trailing), counted, alerts).await;
        stage
    }

    /// Polls the engine until `done` holds, keeping the node's clock at the chain's: a staking frontier whose block
    /// time is after its command's stamp is refused.
    async fn until(
        &mut self,
        (what, finalize): (&str, bool),
        done: impl Fn(&engine_core::Engine) -> bool + Clone + Send + 'static,
        alerts: &mut UnboundedReceiver<Alert>,
    ) {
        let (chain, node) = (&self.chain, &mut self.node);
        wait_for(what, async {
            for poll in 0u64.. {
                print_alerts(alerts);
                // On a chain that finalises behind its head, what waits on finality waits on blocks being mined.
                if finalize {
                    chain.finalize().await;
                }
                keep_pace(chain, node).await;
                let check = done.clone();
                if node.query(move |e| check(e)).await {
                    return;
                }
                // What the engine shows of the inputs and deposits every few seconds, for a wait that does not end.
                if poll % 60 == 59 {
                    let shown =
                        node.query(|e| (e.last_seq(), e.custody_checkpoint(), e.oldest_uncounted_deposit())).await;
                    println!("    still waiting for {what}: last seq, custody frontier, oldest uncounted {shown:?}");
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
    }

    /// Deposits for `account`, and waits until the engine counts it.
    async fn deposit(&mut self, account: Address, alerts: &mut UnboundedReceiver<Alert>) {
        let before = self.node.query(vault_count).await;
        self.chain.fund(Some(account), U256::from(DEPOSIT_UNITS)).await;
        let trailing = self.chain.release_tag == crate::config::FinalityTag::Finalized;
        self.until(("the deposit to count", trailing), move |e| vault_count(e) > before, alerts).await;
    }

    /// Ticks the node past the next checkpoint boundary after its log as it stands, the lie's last command its last
    /// now, so it signs a checkpoint over the lie where its checkpoint gates let it: the lie's seq.
    async fn sign_past(&mut self, alerts: &mut UnboundedReceiver<Alert>) -> u64 {
        let lie = self.node.query(|e| e.last_seq().unwrap_or_default()).await;
        for _ in 0..2 * super::node::POSTED_CHECKPOINT_EVERY {
            print_alerts(alerts);
            keep_pace(&self.chain, &mut self.node).await;
            let next = self.node.clock.now_ms() + 100;
            self.node.advance_to(next).await;
            self.node.submit(engine_core::command::Command::Tick).await;
        }
        lie
    }

    /// Ticks the node until the vault accepts a checkpoint at or past its last seq now, and returns that checkpoint's
    /// seq.
    async fn post_through(&mut self, alerts: &mut UnboundedReceiver<Alert>) -> u64 {
        let seq = self.node.query(|e| e.last_seq().unwrap_or_default()).await;
        let chain = &self.chain;
        let node = &mut self.node;
        // The checkpoint worker posts the next checkpoint once the last is final, which on a chain that finalises
        // behind its head takes blocks no transaction of its own mines.
        let trailing = chain.release_tag == crate::config::FinalityTag::Finalized;
        wait_for("the vault to accept a checkpoint over the log", async {
            loop {
                print_alerts(alerts);
                if trailing {
                    chain.finalize().await;
                }
                if chain.view(chain.vault, hasCheckpointCall {}).await {
                    let latest = chain.view(chain.vault, latestSeqCall {}).await;
                    if latest >= seq {
                        return latest;
                    }
                }
                keep_pace(chain, node).await;
                let next = node.clock.now_ms() + 100;
                node.advance_to(next).await;
                node.submit(engine_core::command::Command::Tick).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
    }

    /// On a chain that mines only when asked, ticks the node and mines a block at a time until a checkpoint it posted
    /// waits in Anvil's pool for the next block. That shows as its relayer's pending count past its mined one. The worker
    /// posts a checkpoint once the last it posted is final, two blocks on. The relayer is the one `Node::launch` gives a
    /// node with no seat.
    async fn until_post_waits(&mut self, alerts: &mut UnboundedReceiver<Alert>) {
        let relayer = self.chain.accounts[9];
        wait_for("the node's checkpoint to wait for a block", async {
            loop {
                self.sign_past(alerts).await;
                for _ in 0..20 {
                    let count = |tag: &'static str| {
                        self.chain
                            .provider
                            .request::<_, alloy::primitives::U64>("eth_getTransactionCount", (relayer, tag))
                    };
                    if count("pending").await.expect("a count read") > count("latest").await.expect("a count read") {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                self.chain.rpc("anvil_mine", json!(["0x1"])).await;
            }
        })
        .await;
    }
}

/// Deposits for `account` on a chain that mines only when asked: the funder's mint, approval and deposit sent, then
/// mined in one block.
async fn deposit_in_one_block(chain: &Chain, account: Address) {
    let (funder, amount) = (chain.accounts[0], U256::from(DEPOSIT_UNITS));
    let calls = [
        (chain.usdc, mintCall { to: funder, amount }.abi_encode()),
        (chain.usdc, approveCall { spender: chain.vault, amount }.abi_encode()),
        (chain.vault, depositForCall { account, amount }.abi_encode()),
    ];
    let mut sent = Vec::new();
    for (to, input) in calls {
        // A limit of its own: an estimate made before the mint and approval are mined would fail.
        let request = TransactionRequest::default().from(funder).to(to).input(input.into()).gas_limit(1_000_000);
        let hash: B256 =
            chain.provider.request("eth_sendTransaction", (request,)).await.expect("the transaction is sent");
        sent.push(hash);
    }
    chain.rpc("anvil_mine", json!(["0x1"])).await;
    for hash in sent {
        let receipt: Option<serde_json::Value> =
            chain.provider.request("eth_getTransactionReceipt", (hash,)).await.expect("a receipt read");
        let status = receipt.as_ref().and_then(|receipt| receipt["status"].as_str().map(str::to_owned));
        assert_eq!(status.as_deref(), Some("0x1"), "transaction {hash} lands in the block mined: {receipt:?}");
    }
}

/// Prints the alerts raised since the last call, so a leg that waits shows what holds it.
fn print_alerts(alerts: &mut UnboundedReceiver<Alert>) {
    while let Ok(alert) = alerts.try_recv() {
        println!("    alert: {alert:?}");
    }
}

/// Moves the node's clock to a second past the chain's latest block, where it is behind.
async fn keep_pace(chain: &Chain, node: &mut Node) {
    let chain_ms = (chain.latest_timestamp().await as Millis + 1) * 1000;
    if node.clock.now_ms() < chain_ms {
        node.advance_to(chain_ms).await;
    }
}

/// The vault's deposits the engine counts.
fn vault_count(engine: &engine_core::Engine) -> u64 {
    engine.input_counters().and_then(|counters| counters.vault).map_or(0, |vault| vault.count)
}

/// The staking contract's events the engine counts.
fn staking_count(engine: &engine_core::Engine) -> u64 {
    engine.input_counters().and_then(|counters| counters.staking).map_or(0, |staking| staking.count)
}

/// Whether the engine holds a receipt the vault's counter has yet to consume: a deposit seen and not yet final.
fn pending(engine: &engine_core::Engine) -> bool {
    engine.oldest_uncounted_deposit().is_some()
}
