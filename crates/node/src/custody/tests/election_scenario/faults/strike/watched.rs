//! The watcher's proof dev scenario, which `scripts/dev-watch.sh` runs as its last leg (`scripts/dev-watch-proves.sh`),
//! on the strike scenario's stage: A, B and C bond 2,000 MONKEY each, a turn is drawn, and a liveness promotion makes a
//! member's standby key epoch 2's signer, under which the node runs and posts checkpoints. The node's real prefix at
//! its last seq lands on `LogHeads` as the turn's heartbeat, which binds the member's assignment under epoch 2, and the
//! node stops. A watcher configured to prove, over a copy of the node's log and the custody quorum's three proxies:
//! 1. warns `watch_balance_low` while its submitting account holds no ETH, and resolves it once the account is funded;
//! 2. keeps the head `LogHeads` holds in its signed form;
//! 3. when a thief holding epoch 2's key posts a checkpoint at that seq over another history, commits to the proof of
//!    the checkpoint against the head in the next block and strikes from the block after, pages
//!    `watch_proof_submitted` with the strike's transaction, and the vault strikes epoch 2 and pauses. The strike
//!    slashes the member's whole self-bond, holds half of it for the member's appeal and holds the rest for the
//!    watcher's recipient;
//! 4. a second watcher that copies the submitted proof, committing to it for its own recipient once it has seen it, is
//!    paid nothing;
//! 5. once the challenge window has passed, the watcher settles the reward and its recipient holds the half of the
//!    bond that is not held for the appeal.

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::super::super::chain::Chain;
use super::super::super::monkey;
use super::super::super::node::Node;
use super::super::heads::{abi, enclave_head, heads_rpc};
use super::super::{BOUNDARY_OFFSET_SECS, DAY_SECS, SET_CLOSE_SECS, SET_EFFECTIVE_SECS};
use super::super::{postV2Call, signerEpochCall, turnOfCall};
use super::artefacts::{self, EquivocationProven, balanceOfCall, commitmentOfCall, epochStruckCall, lockedBondCall};
use super::artefacts::{PROMOTION_GASCall, strike_call, strikePausedCall};
use super::artefacts::{checkpointEpochAtCall, commitCall, forge, latestRootCall, latestSeqCall, sealed_at};
use super::{WINDOW_SECS, promote_untaken, replay_copy, reward_of, stage};
use crate::custody::WatchReader;
use crate::liveness::Released;
use crate::log::{CheckpointDomain, ReplayWorkers};
use crate::log_heads::Head;
use crate::standby::Follower;
use crate::tee::EnclaveKey;
use crate::test_support::{SEGMENT_COMMANDS, capture_alerts_and_logs, copy_dir, scratch_dir, wait_for};
use crate::watch::{WatchConfig, Watcher};

sol! {
    function commitments(bytes32 commitment) external view returns (uint256);
    function rewards(uint64 epoch) external view returns (
        address recipient, uint64 committedAt, address member, uint64 settlesAt, address token, uint256 amount
    );
}

/// What the forged checkpoint's approval would pay the thief: 50,000 USDC.
const STOLEN_UNITS: u64 = 50_000_000_000;
/// The watcher's polls: often, so a proof's blocks follow the posting's closely.
const POLL_MS: u64 = 100;

/// What the proof scenarios share: the chain, with the member's assignment bound under epoch 2 by its heartbeat head at
/// the node's last seq, and the stopped node's log copied for the watcher.
pub(super) struct Proving {
    pub chain: Chain,
    pub log_heads: Address,
    pub member: Address,
    pub signing: Arc<EnclaveKey>,
    pub key2: Arc<EnclaveKey>,
    /// The node's last seq, the prefix and stamp its seal there names, and the assignment epoch 2 holds.
    pub seq: u64,
    pub sealed: super::artefacts::Sealed,
    pub held: crate::log::Assignment,
    pub store: Address,
    pub data: std::path::PathBuf,
    pub copy: std::path::PathBuf,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-watch-proves.sh runs it"]
async fn dev_scenario_a_watcher_proves_an_equivocating_signer_and_is_paid() {
    let (_guard, mut alerts, logs) = capture_alerts_and_logs();
    let Proving { chain, log_heads, member, signing, key2, seq, sealed, held, store, data, copy } =
        proving("watch-proves").await;
    // 1. The watcher starts unfunded, and warns; funded, the warning resolves.
    let watcher_key = SigningKey::from_slice(&[0x91; 32]).expect("the watcher's key");
    let account = Address::from(engine_core::eip712::address(watcher_key.verifying_key()).0);
    let recipient = named("the watcher's recipient");
    let cfg = watch_config(&chain, &data, (log_heads, &key2), (&watcher_key, recipient), None);
    let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("the custody quorum");
    let mut watcher =
        Watcher::open_over(&cfg, reader, open_copy(&chain, &copy, [&signing, &key2])).await.expect("the watcher opens");
    let low = next_alert(&mut alerts, "watch_balance_low").await;
    assert_eq!(low["account"], format!("{account}"));
    chain.rpc("anvil_setBalance", json!([format!("{account:#x}"), "0xde0b6b3a7640000"])).await;
    watcher.step().await.expect("a poll");
    assert_eq!(logs.count("alert_resolved=\"watch_balance_low\""), 1, "funded, the warning resolves");
    println!("PASS: the watcher warned watch_balance_low for {account} with no ETH, and resolved it once funded");

    // 2. Its evidence holds the head `LogHeads` took, in its signed form.
    let kept = std::fs::read_to_string(data.join("evidence/heads.jsonl")).expect("the kept heads");
    assert!(kept.contains(&format!("{:#x}", sealed.prefix)), "the posted head is kept: {kept}");
    println!("PASS: the watcher keeps the head LogHeads holds at seq {seq}, read from its posting transaction");

    // 3. A thief holding epoch 2's key posts a checkpoint at the seq over another history; the watcher proves it.
    let parent = (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    let (thief, stolen) = (chain.accounts[7], U256::from(STOLEN_UNITS));
    let forged = forge(&chain, (key2.as_ref(), 2), &sealed, parent, held, (thief, stolen)).await;
    let posted = artefacts::post(&chain, thief, &forged).await.block_number.expect("a mined post");
    let bond = chain.view(chain.staking, lockedBondCall { candidate: member }).await;
    assert_eq!(bond, monkey(stage::BOND));
    let submitted = loop {
        watcher.step().await.expect("a poll");
        if let Ok(alert) = alerts.try_recv() {
            if alert["alert"] == "watch_proof_submitted" {
                break alert;
            }
            println!("    alert: {alert:?}");
        }
        tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
    };
    let strike_hash: B256 = submitted["transaction"].parse().expect("the strike's transaction");
    let strike = receipt(&chain, strike_hash).await;
    let input = transaction_input(&chain, strike_hash).await;
    let call = artefacts::strikeCall::abi_decode(&input).expect("a strike");
    assert_eq!((strike.from, call.recipient), (account, recipient), "sent from its account, for its recipient");
    let commitment = chain
        .view(chain.dispute_fault_proof, commitmentOfCall { a: call.a.clone(), b: call.b.clone(), recipient })
        .await;
    let committed = chain.view(chain.dispute_fault_proof, commitmentsCall { commitment }).await.to::<u64>();
    let kept = chain.view(chain.dispute_fault_proof, PROMOTION_GASCall {}).await;
    assert_eq!(kept, U256::from(crate::watch::PROMOTION_GAS), "the watcher keeps the promotion's gas FaultProof keeps");
    let struck = strike.block_number.expect("a mined strike");
    assert_eq!(committed, posted + 1, "the commitment lands in the block after the posting's");
    assert_eq!(struck, committed + 1, "the strike goes from the block after the commitment's");
    let proven = event::<EquivocationProven>(&strike);
    assert!(proven.hybrid && proven.member == member, "the checkpoint and the head name the member");
    assert_eq!((proven.recipient, proven.taken), (recipient, bond), "the strike slashed the member's whole self-bond");
    assert!(chain.view(store, epochStruckCall { epoch: 2 }).await, "epoch 2 is struck");
    assert!(chain.view(store, strikePausedCall {}).await, "payments pause");
    assert!(chain.view(chain.vault, latestSeqCall {}).await < seq, "the forged checkpoint is refused");
    let commit_gas = gas_from(&chain, account, committed).await;
    println!(
        "PASS: posted in block {posted}, the forged checkpoint was committed against in block {committed} and struck in \
         block {struck}, within two blocks: epoch 2 struck and paused, half of the {} MONKEY self-bond held for an \
         appeal and the rest for the watcher's recipient; the commitment took {commit_gas} gas and the strike {}",
        stage::BOND,
        strike.gas_used
    );

    // 4. A copier commits to the submitted proof for its own recipient, then strikes with it: it is paid nothing.
    let (copier, copier_to) = (chain.impersonated("the copier").await, named("the copier's recipient"));
    let copied = chain
        .view(
            chain.dispute_fault_proof,
            commitmentOfCall { a: call.a.clone(), b: call.b.clone(), recipient: copier_to },
        )
        .await;
    artefacts::send(&chain, copier, chain.dispute_fault_proof, commitCall { commitment: copied }.abi_encode()).await;
    let again =
        artefacts::send(&chain, copier, chain.dispute_fault_proof, strike_call(&call.a, &call.b, copier_to)).await;
    let proven = event::<EquivocationProven>(&again);
    assert!(proven.recipient.is_zero() && proven.taken.is_zero(), "a later commitment takes nothing");
    println!("PASS: a copier that committed to the submitted proof for its own recipient was paid nothing");

    // 5. Past the challenge window, the watcher settles the reward to its recipient.
    let reward = chain.view(chain.dispute_fault_proof, rewardsCall { epoch: 2 }).await;
    assert_eq!(reward.recipient, recipient);
    let due = chain.mine_at(reward.settlesAt + 1).await;
    wait_for("the watcher to settle the reward", async {
        while chain.view(chain.monkey, balanceOfCall { account: recipient }).await.is_zero() {
            watcher.step().await.expect("a poll");
            tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
        }
    })
    .await;
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: recipient }).await, reward_of(bond));
    assert!(chain.view(chain.monkey, balanceOfCall { account: copier_to }).await.is_zero());
    if logs.critical("watch_proof_failed") > 0 {
        panic!("no proof failed: {}", logs.text());
    }
    let latest: u64 = chain.provider.request::<_, alloy::primitives::U64>("eth_blockNumber", ()).await.unwrap().to();
    let mut settle_gas = 0;
    for block in due..=latest {
        settle_gas = settle_gas.max(gas_from(&chain, account, block).await);
    }
    println!(
        "PASS: past the challenge window the watcher settled the reward: its recipient holds {} of the {} MONKEY \
         self-bond; the settlement took {settle_gas} gas",
        reward_of(monkey(stage::BOND)) / monkey(1),
        stage::BOND
    );
}

/// The stage of the proof scenarios, its data under `scratch_dir(name)`: A, B and C bond, a turn is drawn, a liveness
/// promotion makes a member's standby key epoch 2's signer, the node posts epoch-2 checkpoints, stops with its log
/// copied, and its real prefix at its last seq lands on `LogHeads` as the turn's heartbeat.
pub(super) async fn proving(name: &str) -> Proving {
    proving_on(name, false).await
}

/// Builds the same stage as `proving`. When `price_vote` is true, the store also records the vault's holds. The vault
/// lists an availability contract and a price vote among its dispute contracts, and both post bonds through one bond
/// escrow (`Chain::start_with_price_vote`).
pub(super) async fn proving_on(name: &str, price_vote: bool) -> Proving {
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = if price_vote {
        Chain::start_with_price_vote(&signing, &deployer, WINDOW_SECS).await
    } else {
        Chain::start_with_window(&signing, &deployer, WINDOW_SECS).await
    };
    chain.hybrid_operator = true;
    let contracts = stage::schedule(&mut chain).await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let members = stage::members(&mut chain, &signing, contracts.schedule).await;
    node.advance_to((SET_CLOSE_SECS as Millis + 60) * 1000).await;
    chain.close_epoch_at(SET_CLOSE_SECS).await;
    node.wait("the rotation set to mirror", |e| e.daily_turns().sets.contains_key(&1)).await;
    let turn = (SET_EFFECTIVE_SECS + DAY_SECS - BOUNDARY_OFFSET_SECS) / DAY_SECS + 1;
    super::super::draw_for(&chain, &mut node, (contracts.receiver, contracts.schedule), turn, members.accounts[1])
        .await;
    let x = promote_untaken(&chain, contracts.schedule, &members).await;
    assert_eq!(chain.view(chain.vault, signerEpochCall {}).await, 2);
    let assignment = chain.view(contracts.schedule, turnOfCall { turn }).await;
    let key2 = members.standbys[x].clone();
    let mut node = node.restart_as(&chain, key2.clone()).await;
    let store = artefacts::store(&chain);
    wait_for("an epoch-2 checkpoint on the vault", async {
        loop {
            let latest = chain.view(chain.vault, latestSeqCall {}).await;
            if chain.view(store, checkpointEpochAtCall { seq: latest }).await == 2 {
                break;
            }
            super::super::tick(&mut node, 1, 100).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    super::super::tick(&mut node, 3, 100).await;
    // The node stops with its log copied: the watcher's copy, and the only transactions after it the scenario's and
    // the watcher's.
    let data = scratch_dir(name);
    let copy = data.join("copy");
    let log = node.dir.clone();
    node.stop().await;
    copy_dir(&log, &copy);
    let replayed = replay_copy(&chain, &copy, &key2).await;
    let seq = replayed.engine.last_seq().expect("the copy holds commands");
    let sealed = sealed_at(&copy, &replayed, seq);
    assert_eq!(sealed.seal.epoch, Some(2), "epoch 2's key sealed seq {seq}");
    println!(
        "PASS: {} holds epoch 2's key; the node's log, sealed through seq {seq}, is copied and it stops",
        ["A", "B", "C"][x]
    );

    // The node's real prefix at the seq, in a v2 head epoch 2's key signs for the member's assignment, lands on
    // `LogHeads` as the turn's heartbeat.
    let heads = heads_rpc(&chain, contracts.log_heads, &data.join("heads"));
    let signed_secs = chain.latest_timestamp().await + 1;
    chain.mine_at(signed_secs).await;
    let released = Released { head: Head { seq, link: sealed.prefix }, stamp: sealed.stamp, past: None };
    let release = members.releases[x];
    let signed_head = enclave_head(
        &heads,
        (release, assignment.generation),
        released,
        signed_secs as Millis * 1000,
        (key2.as_ref(), chain.vault, 2),
    )
    .await;
    let heartbeat =
        postV2Call { head: abi(&signed_head.0), signature: signed_head.1.clone(), pqSignature: signed_head.2.clone() };
    chain.send(chain.accounts[5], contracts.log_heads, heartbeat.abi_encode()).await;
    let held =
        crate::log::Assignment { turn, position: assignment.position, release, generation: assignment.generation };
    let (log_heads, member) = (contracts.log_heads, members.accounts[x]);
    Proving { chain, log_heads, member, signing, key2, seq, sealed, held, store, data, copy }
}

/// The gas the transactions `from` sent in block `number` used, zero for none.
async fn gas_from(chain: &Chain, from: Address, number: u64) -> u64 {
    let block: serde_json::Value =
        chain.provider.request("eth_getBlockByNumber", (format!("{number:#x}"), true)).await.expect("a block read");
    let mut used = 0;
    for tx in block["transactions"].as_array().into_iter().flatten() {
        if tx["from"].as_str().is_some_and(|sender| sender.eq_ignore_ascii_case(&format!("{from:#x}"))) {
            let hash: B256 = tx["hash"].as_str().expect("a hash").parse().expect("hex");
            used += receipt(chain, hash).await.gas_used;
        }
    }
    used
}

/// The watcher's config: `config/watch.toml` for `chain`'s vault and its proxies, with its data in `data`, `LogHeads` at
/// `log_heads`, following no operator under `key`'s ML-DSA key, and proving from `account`'s key for `recipient`.
pub(super) fn watch_config(
    chain: &Chain,
    data: &std::path::Path,
    (log_heads, key): (Address, &EnclaveKey),
    (account, recipient): (&SigningKey, Address),
    client_answers: Option<&std::path::Path>,
) -> WatchConfig {
    std::fs::create_dir_all(data).unwrap();
    let key_file = data.join("watcher.key");
    std::fs::write(&key_file, format!("0x{}", hex::encode(account.to_bytes()))).unwrap();
    let template = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    let mut text = std::fs::read_to_string(template).unwrap();
    let replacements = [
        ("data/watch-alerts".to_owned(), data.join("alerts").display().to_string()),
        ("data/watch".to_owned(), data.display().to_string()),
        ("poll_interval = \"1s\"".to_owned(), format!("poll_interval = \"{POLL_MS}ms\"")),
        ("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9".to_owned(), format!("{log_heads:#x}")),
        ("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512".to_owned(), format!("{:#x}", chain.vault)),
        ("http://127.0.0.1:8545".to_owned(), chain.proxies[0].clone()),
        ("http://127.0.0.1:8546".to_owned(), chain.proxies[1].clone()),
        ("http://127.0.0.1:8547".to_owned(), chain.proxies[2].clone()),
        ("https://127.0.0.1:8080".to_owned(), "https://127.0.0.1:9".to_owned()),
        (format!("0x{}", "0".repeat(64)), format!("{}", B256::from(key.pq_public_key().key_id()))),
    ];
    for (from, to) in replacements {
        assert!(text.contains(&from), "the template has no {from}");
        text = text.replace(&from, &to);
    }
    text.push_str(&format!(
        "\n[prove]\nfault_proof = \"{:#x}\"\nkey_file = \"{}\"\nrecipient = \"{recipient:#x}\"\nmin_balance = \"0.01\"\n",
        chain.dispute_fault_proof,
        key_file.display()
    ));
    if let Some(path) = client_answers {
        text.push_str(&format!("\n[prove.client]\nanswers = \"{}\"\n", path.display()));
    }
    let path = data.join("watch.toml");
    std::fs::write(&path, text).unwrap();
    WatchConfig::load(&path, true).expect("the watcher's config loads")
}

/// The copy of the log in `dir`, opened for `chain`'s vault, sealed and signed by `keys`.
pub(super) fn open_copy(chain: &Chain, dir: &std::path::Path, keys: [&EnclaveKey; 2]) -> Follower {
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let signers = keys.iter().map(|key| AccountId(key.address())).collect();
    let records = (None, None, None, None, Vec::new(), None);
    tokio::task::block_in_place(|| {
        Follower::open_pinned(
            dir,
            SEGMENT_COMMANDS,
            ReplayWorkers::available(),
            domain,
            AccountId(keys[1].address()),
            signers,
            records,
            (None, &[]),
            None,
            |_| Ok(()),
        )
    })
    .expect("the copy opens")
}

/// The next alert named `name`, other alerts passed over.
pub(super) async fn next_alert(
    alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>,
    name: &str,
) -> crate::test_support::Alert {
    wait_for(name, async {
        loop {
            match alerts.recv().await {
                Some(alert) if alert["alert"] == name => break alert,
                Some(_) => {}
                None => panic!("the alerts ended"),
            }
        }
    })
    .await
}

/// The receipt of the mined transaction `hash`.
pub(super) async fn receipt(chain: &Chain, hash: B256) -> TransactionReceipt {
    let found: Option<TransactionReceipt> =
        chain.provider.request("eth_getTransactionReceipt", (hash,)).await.expect("a receipt read");
    found.expect("the transaction is mined")
}

/// The input of the transaction `hash`.
pub(super) async fn transaction_input(chain: &Chain, hash: B256) -> Bytes {
    let found: serde_json::Value = chain.provider.request("eth_getTransactionByHash", (hash,)).await.expect("a read");
    found["input"].as_str().expect("an input").parse().expect("hex")
}

/// The first `E` event `receipt` holds.
pub(super) fn event<E: SolEvent>(receipt: &TransactionReceipt) -> E {
    let found = receipt.inner.logs().iter().find_map(|log| E::decode_log(&log.inner).ok());
    found.map(|log| log.data).unwrap_or_else(|| panic!("no {} in the receipt", E::SIGNATURE))
}

/// An address no key is held for, named by `seed`: a recipient.
pub(super) fn named(seed: &str) -> Address {
    Address::from_slice(&keccak256(seed.as_bytes())[12..])
}
