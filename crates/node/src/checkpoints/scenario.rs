//! Local Anvil scenario over the real sequencer, vault RPC, checkpoint worker, and deposit adapter:
//! posting, credited and held reconciliation, tampering, truncation, surplus booking, shortfall and
//! reorg checks. `scripts/dev-checkpoints.sh` runs it.

use crate::checkpoints::Health;
mod anvil;
pub(crate) use anvil::Anvil;
mod exit_verifier;
pub(crate) use exit_verifier::{assert_placed, blueprint_deployer, blueprint_initcode, exit_verifier_blueprint};
mod pq;
pub(crate) use pq::{deploy_pq, deploy_pq_with_store, store_key};
mod source;
mod tasks;
mod transact;

use std::path::Path;
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use engine_core::Fixed;
use engine_core::access::AccessReject;
use engine_core::command::Command;
use engine_core::types::AccountId;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::sleep;

use crate::checkpoints::scenario::tasks::local_rpc;
pub(crate) use crate::checkpoints::scenario::transact::transact;
use crate::checkpoints::{CheckpointChain, CheckpointRpc, Poster, View};
use crate::config::{CheckpointSection, CustodyProvider, FinalityTag, RpcProviderSection};
use crate::custody::Custody;
use crate::log::{Checkpoint, CheckpointDomain, LogEntry, Manifest};
use crate::sequencer::{Request, Sequencer, replay_path};
use crate::tee::EnclaveKey;
use crate::test_support::{
    NO_DISPUTES, access, capture_alerts, dev_config, log_entries, scratch_dir, sequencer_config, trusted_now,
};

sol! {
    function mint(address to, uint256 amount) external;
    function approve(address spender, uint256 amount) external returns (bool);
    function depositToHouse(uint256 amount) external returns (uint256);
    function depositFor(address account, uint256 amount) external returns (uint256);
    function transfer(address to, uint256 amount) external returns (bool);
    function bookSurplus() external returns (uint256);
}

#[tokio::test]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-checkpoints.sh runs it"]
async fn dev_scenario_posts_replays_refuses_truncation_and_pauses_shortfall() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let _anvil = Anvil(
        Process::new("anvil")
            .args(["--port", &port.to_string(), "--silent"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Anvil installed"),
    );
    let url = format!("http://127.0.0.1:{port}");
    let provider = RpcClient::new_http(url.parse().unwrap());
    crate::test_support::wait_for("Anvil to answer eth_chainId", async {
        while provider.request::<_, U64>("eth_chainId", ()).await.is_err() {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    let accounts: Vec<Address> = provider.request("eth_accounts", ()).await.unwrap();
    let relayer = accounts[0];
    // Checkpoint nonce ownership is independent of deployment, funding, and deposit transactions.
    let checkpoint_relayer = accounts[9];
    let key = Arc::new(EnclaveKey::generate());
    let token = deploy(&provider, relayer, "MockUSDC.sol/MockUSDC.json", &[]).await;
    let governance = deploy(
        &provider,
        relayer,
        "TimelockController.sol/TimelockController.json",
        &(U256::from(1), vec![relayer], vec![Address::ZERO], Address::ZERO).abi_encode_params(),
    )
    .await;
    let (exit_period, claim_window, stale_after) = crate::test_support::DEV_EXIT_SCHEDULE;
    let (signer_pq, pq_verifier) = deploy_pq(&provider, relayer, key.pq_public_key()).await;
    let signer = Address::from(key.address());
    let terms = crate::test_support::checkpoint_terms(crate::test_support::DEV_STAMP_TOLERANCE);
    // The exit timings, a static tuple, encode inline as the flat arguments do; the vault names no dispute contract.
    let exit = (exit_period, claim_window, stale_after);
    let blueprint = exit_verifier_blueprint(&provider).await;
    let args = (token, signer, signer_pq, pq_verifier, blueprint, governance, relayer, exit, terms, NO_DISPUTES)
        .abi_encode_params();
    let vault = deploy(&provider, relayer, "Vault.sol/Vault.json", &args).await;
    assert_placed(&provider, vault).await;
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(vault.into()) };
    let section: CheckpointSection = toml::from_str(&format!(
        "rpc_url = {url:?}\nrelayer = '{checkpoint_relayer:#x}'\nretry_interval = '40ms'\nrpc_timeout = '2s'"
    ))
    .unwrap();
    let dir = scratch_dir("checkpoint-anvil");
    let make_poster = || Poster {
        registry: None,
        chain: CheckpointRpc::new(&section, domain, token, FinalityTag::Latest, 0, &dir, AccountId(key.address()))
            .unwrap(),
        domain,
        signer: AccountId(key.address()),
        retry: section.retry_interval,
        pending_deposits_critical_after: Duration::from_secs(10),
        post_withheld: Default::default(),
        episodes: Default::default(),
        relayer_gas: None,
        struck: Default::default(),
    };
    make_poster().startup(None).await.unwrap();

    let mut cfg = dev_config();
    cfg.custody.provider = CustodyProvider::Evm;
    cfg.custody.vault = format!("{vault:#x}");
    let anvil_cfg: crate::config::NodeConfig =
        toml::from_str(&std::fs::read_to_string(crate::test_support::ANVIL_CONFIG).unwrap()).unwrap();
    cfg.custody.evm = anvil_cfg.custody.evm;
    let evm = cfg.custody.evm.as_mut().unwrap();
    // Three local proxies exercise the production quorum adapter. They deliberately share
    // this isolated Anvil; independent service operation is a production deployment concern.
    let mut proxies = Vec::new();
    evm.providers.clear();
    for index in 0..3 {
        let proxy_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        proxies.push(Anvil(
            Process::new("python3")
                .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/dev-rpc-proxy.py"))
                .args(["--port", &proxy_port.to_string(), "--target", &url])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("Python3 installed"),
        ));
        crate::test_support::wait_for("the RPC proxy to accept connections", async {
            while tokio::net::TcpStream::connect(("127.0.0.1", proxy_port)).await.is_err() {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await;
        evm.providers.push(
            toml::from_str::<RpcProviderSection>(&format!(
                "name = 'scenario-{index}'\nrpc_url = 'http://127.0.0.1:{proxy_port}'"
            ))
            .unwrap(),
        );
    }
    evm.usdc = token;
    evm.finality_tag = FinalityTag::Latest;
    evm.confirmations = 0;
    evm.poll_interval = Duration::from_millis(30);
    evm.cursor_path = dir.join("custody.json");
    cfg.genesis.house_capital = Fixed::ZERO;
    let (access_client, source_task) = source::start(domain).await;
    let (work_tx, work_rx) = mpsc::channel(64);
    let (stream, _) = broadcast::channel(1024);
    let metrics = Arc::new(crate::metrics::Metrics::new());
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let seq_cfg = crate::sequencer::SequencerConfig {
        access_policy: Some(access::policy()),
        checkpoint_parent: Default::default(),
        checkpoints: Some(work_tx),
        vault: domain.vault,
        operator: cfg.operator().unwrap(),
        metrics: metrics.clone(),
        vault_custody: cfg.custody.provider == CustodyProvider::Evm,
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(seq_cfg, key.clone(), stream, withdrawals).unwrap();
    let custody = Custody::connect(&cfg.custody, seq.last_seq()).unwrap().with_access(Some(access_client));
    seq.activate_protocol().unwrap();
    seq.genesis(&cfg.genesis).unwrap();
    seq.trust(trusted_now()).unwrap();
    let (tx, rx) = mpsc::channel(64);
    let mut tasks = tasks::Tasks {
        sequencer: tokio::spawn(seq.run(rx)),
        poster: tokio::spawn(make_poster().run(work_rx, tx.clone())),
        custody: tokio::spawn(custody.run(_signed, tx.clone())),
    };
    send(&provider, relayer, token, mintCall { to: relayer, amount: U256::from(110_000_000) }.abi_encode()).await;
    send(&provider, relayer, token, approveCall { spender: vault, amount: U256::MAX }.abi_encode()).await;
    send(&provider, relayer, vault, depositToHouseCall { amount: U256::from(100_000_000) }.abi_encode()).await;
    crate::test_support::wait_for("the vault deposit to credit house cash", async {
        loop {
            submit(&tx, Command::Tick).await;
            if source::house(&tx).await == Fixed::from_int(100) {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    let (_alert_guard, mut alerts) = capture_alerts();
    send(
        &provider,
        relayer,
        vault,
        depositForCall { account: Address::from(access::account(1).0), amount: U256::from(10_000_000) }.abi_encode(),
    )
    .await;
    source::await_pending(&tx, 1).await;
    // The undeclared account's pending deposit and the credit must reconcile to both real vault deposits.
    for _ in 0..4 {
        submit(&tx, Command::Tick).await;
    }
    tasks
        .wait("the poster to post the latest checkpoint on chain", &mut alerts, async |_| {
            let entries = log_entries(&dir);
            let latest = entries
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    LogEntry::Checkpoint(cp) => Some(cp.seq),
                    _ => None,
                })
                .unwrap();
            let Some(state) = tasks::latest_state(&make_poster()).await else {
                return Err("the vault's latest read missed a posting".into());
            };
            let posted = state.checkpoint.map(|(seq, _)| seq);
            match posted {
                Some(seq) if seq >= latest => Ok(()),
                _ => Err(format!("the vault's latest checkpoint is {posted:?} and the log's is {latest}")),
            }
        })
        .await;
    let replayed = replay_path(&dir).expect("every checkpoint signature verifies");
    source::assert_pending_reconciliation(&replayed);
    let work = crate::checkpoints::Work::capture(
        replayed.last_signed_checkpoint.unwrap(),
        replayed.accounting,
        &replayed.engine,
    );
    assert_eq!(make_poster().reconcile(&work).await.unwrap(), (Some(work.checkpoint.seq), Health::Healthy));

    // USDC sent to the vault outside a deposit raises a Warning but keeps withdrawals running. A
    // surplus booking names no funding address, so screening holds it as unattributable rather
    // than crediting it under whoever books it: house cash stays put and the hold is public.
    let sequenced = || Command::Withdraw { account: AccountId(relayer.into()), amount: Fixed::from_int(1), auth: None };
    send(&provider, relayer, token, mintCall { to: vault, amount: U256::from(10_000_000) }.abi_encode()).await;
    tasks
        .wait("the collateral_surplus warning", &mut alerts, async |raised| {
            if raised.iter().any(|alert| alert["alert"] == "collateral_surplus" && alert["level"] == "WARN") {
                Ok(())
            } else {
                Err("no collateral_surplus warning yet".into())
            }
        })
        .await;
    // A sequenced request, though the engine rejects it for want of cash, means custody is healthy.
    assert!(submit(&tx, sequenced()).await.is_some(), "an unbooked surplus keeps withdrawals running");
    send(&provider, relayer, vault, bookSurplusCall {}.abi_encode()).await;
    tasks
        .wait("the booked surplus to be held and withdrawals to stay sequenced", &mut alerts, async |_| {
            let (house, held) = (source::house(&tx).await, source::held(&tx).await.len());
            if house == Fixed::from_int(100) && held == 1 && submit(&tx, sequenced()).await.is_some() {
                return Ok(());
            }
            submit(&tx, Command::Tick).await;
            Err(format!("house cash is {house:?} with {held} deposits held, or withdrawals are refused"))
        })
        .await;
    assert_eq!(source::held(&tx).await[0].1, AccessReject::PayerMissing, "a surplus is held, never credited");
    while alerts.try_recv().is_ok() {}

    // Anvil impersonation is confined to this local test; no production token has this cheat.
    let client = reqwest::Client::new();
    for (method, params) in [
        ("anvil_impersonateAccount", serde_json::json!([vault])),
        ("anvil_setBalance", serde_json::json!([vault, "0x1000000000000000000"])),
    ] {
        client
            .post(&url)
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    send(&provider, vault, token, transferCall { to: relayer, amount: U256::from(1_000_000) }.abi_encode()).await;
    submit(&tx, Command::Tick).await;
    tasks
        .wait("the collateral_mismatch alert", &mut alerts, async |raised| {
            if raised.iter().any(|alert| alert["alert"] == "collateral_mismatch") {
                Ok(())
            } else {
                Err("no collateral_mismatch alert yet".into())
            }
        })
        .await;
    // The worker raises the alert before its verdict reaches the gate.
    tasks
        .wait("the gate to pause withdrawals", &mut alerts, async |_| match metrics.withdrawals_paused.get() {
            1 => Ok(()),
            _ => Err("the gate has not paused withdrawals yet".into()),
        })
        .await;
    let (reply, request) = oneshot::channel();
    tx.send(Request::Query(Box::new(move |engine| {
        let _ = reply.send(access::withdrawal(engine, 1, Fixed::ONE, true));
    })))
    .await
    .unwrap();
    assert!(
        matches!(
            submit(&tx, request.await.unwrap()).await.unwrap().as_slice(),
            [engine_core::event::Event::WithdrawalRejected {
                reason: engine_core::event::Reject::PayoutUnavailable,
                ..
            }]
        ),
        "signed screened withdrawals pause without an approval"
    );
    assert!(submit(&tx, Command::Tick).await.is_some(), "trading commands continue");
    let tasks::Tasks { sequencer, poster, custody } = tasks;
    custody.abort();
    poster.abort();
    let _ = custody.await;
    let _ = poster.await;
    drop(tx);
    sequencer.await.unwrap().unwrap();
    source_task.abort();
    let _ = source_task.await;

    let entries = log_entries(&dir);
    let state = make_poster().chain.state(View::Latest).await.unwrap();
    let (posted_seq, _) = state.checkpoint.unwrap();
    let anchor = entries
        .iter()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.seq == posted_seq => Some(cp),
            _ => None,
        })
        .unwrap();
    make_poster().startup(Some(anchor)).await.unwrap();
    let wrong_signer = Poster { signer: AccountId(EnclaveKey::generate().address()), ..make_poster() };
    assert!(wrong_signer.startup(Some(anchor)).await.is_err(), "unrecovered keys fail closed");
    let truncated = scratch_dir("checkpoint-truncated");
    std::fs::create_dir_all(&truncated).unwrap();
    let short: Vec<_> = entries
        .iter()
        .filter(|entry| match entry {
            LogEntry::Command(command) => command.sequenced.seq < posted_seq,
            LogEntry::Checkpoint(cp) => cp.seq < posted_seq,
            LogEntry::Pq(seal) => seal.seq < posted_seq,
            LogEntry::Withdrawal(_) | LogEntry::Mac(_) | LogEntry::Signer(_) | LogEntry::Link(_) => true,
        })
        .cloned()
        .collect();
    write_entries(&truncated.join("00000000000000000000.jsonl"), &short);
    let mut found: Option<Checkpoint> = None;
    Sequencer::read_log(&truncated, |entry| {
        if let LogEntry::Checkpoint(cp) = entry
            && cp.seq == posted_seq
        {
            found = Some(cp.clone());
        }
    })
    .unwrap();
    assert!(make_poster().startup(found.as_ref()).await.is_err(), "truncation refuses startup");
    // A canonical latest inclusion is revocable. Confirmation policy alone gates release.
    let delayed = Poster {
        chain: CheckpointRpc::new(&section, domain, token, FinalityTag::Latest, 2, &dir, AccountId(key.address()))
            .unwrap(),
        ..make_poster()
    };
    // Refill the shortfall, so only the confirmation policy gates this release.
    send(&provider, relayer, token, mintCall { to: vault, amount: U256::from(1_000_000) }.abi_encode()).await;
    local_rpc(&url, "anvil_mine", serde_json::json!(["0x3"])).await;
    // A send the aborted poster had in flight can mine after the snapshot: the revert would then
    // strand the durable reservation ahead of the account nonce ("relayer nonce is behind its
    // reservation") and no re-post recovers. Settle the relayer's nonce first, so the snapshot
    // captures a quiescent chain.
    crate::test_support::wait_for("the checkpoint relayer's nonce to settle", async {
        loop {
            let latest: U64 =
                provider.request("eth_getTransactionCount", (checkpoint_relayer, "latest")).await.unwrap();
            let pending: U64 =
                provider.request("eth_getTransactionCount", (checkpoint_relayer, "pending")).await.unwrap();
            if latest == pending {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    tasks::assert_no_post_reverted(&url, checkpoint_relayer).await;
    // A send the stopped poster lost, with a shortfall withholding its retry, leaves a live signed
    // checkpoint the vault never took. The poster refuses anything but its successor, however far
    // the chain advances, so the checkpoint below extends it.
    if let Some(reserved) = delayed.chain.reserved_checkpoint().unwrap() {
        tasks::include_checkpoint(&url, &delayed, &reserved).await;
    }
    let saved = local_rpc(&url, "evm_snapshot", serde_json::json!([])).await;
    let current = delayed.chain.state(View::Latest).await.unwrap();
    let (parent_seq, parent_root) = current.checkpoint.clone().unwrap();
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: parent_seq, root: parent_root.parse().unwrap() };
    let seq = parent_seq + 100;
    let v3 = tasks::v3_after(&provider, vault, parent_seq).await;
    let (signature, pq_signature) = key.sign_checkpoint_v3(domain, seq, &[0x99; 32], parent, &v3).unwrap().fields();
    let checkpoint = Checkpoint {
        parent: Some(parent),
        seq,
        root: format!("0x{}", "99".repeat(32)),
        signature,
        signer: key.address_hex(),
        domain: Some(domain),
        pq_signature,
        deferred_withdrawals: true,
        v3: Some(v3),
    };
    let work = crate::checkpoints::Work {
        checkpoint,
        liabilities: current.deposited,
        deposits: current.deposits,
        authorized: Fixed::ZERO,
        coverage: crate::checkpoints::DepositCoverage::Historical,
        distributed: engine_core::UsdcUnits(0),
    };
    tasks::include_checkpoint(&url, &delayed, &work.checkpoint).await;
    assert_eq!(delayed.reconcile(&work).await.unwrap(), (None, Health::Unvalidated));
    let nonce = provider.request::<_, U64>("eth_getTransactionCount", (checkpoint_relayer, "latest")).await.unwrap();
    assert_eq!(delayed.reconcile(&work).await.unwrap(), (None, Health::Unvalidated));
    assert_eq!(
        provider.request::<_, U64>("eth_getTransactionCount", (checkpoint_relayer, "latest")).await.unwrap(),
        nonce,
        "pending finality must not resubmit"
    );
    assert_ne!(
        delayed.chain.state(View::Finalized).await.unwrap().checkpoint,
        Some((seq, work.checkpoint.root.clone()))
    );
    // The revert drops these blocks: a post reverted in them would leave the reservation made after it behind.
    tasks::assert_no_post_reverted(&url, checkpoint_relayer).await;
    assert_eq!(local_rpc(&url, "evm_revert", serde_json::json!([saved])).await, serde_json::json!(true));
    assert_eq!(
        delayed.chain.state(View::Latest).await.unwrap().checkpoint,
        current.checkpoint,
        "reorg removes provisional inclusion"
    );
    tasks::include_checkpoint(&url, &delayed, &work.checkpoint).await;
    assert_eq!(
        delayed.reconcile(&work).await.unwrap(),
        (None, Health::Unvalidated),
        "re-inclusion still cannot release before finality"
    );
    local_rpc(&url, "anvil_mine", serde_json::json!(["0x2"])).await;
    assert_eq!(
        delayed.reconcile(&work).await.unwrap(),
        (Some(seq), Health::Healthy),
        "release follows confirmation depth"
    );

    let mut forged = entries;
    let cp = forged
        .iter_mut()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) => Some(cp),
            _ => None,
        })
        .unwrap();
    super::tests::tamper_signature(&mut cp.signature);
    let tampered = dir.join("tampered.jsonl");
    write_entries(&tampered, &forged);
    assert!(replay_path(&tampered).is_err(), "edited signature fails replay");
}

pub(crate) async fn deploy(provider: &RpcClient, from: Address, artifact: &str, args: &[u8]) -> Address {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/out");
    let compiled: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join(artifact)).expect("forge build first")).unwrap();
    let mut input = hex::decode(compiled["bytecode"]["object"].as_str().unwrap().trim_start_matches("0x")).unwrap();
    input.extend_from_slice(args);
    let receipt = transact(provider, TransactionRequest::default().from(from).input(input.into())).await;
    assert!(receipt.status(), "{artifact} deployment reverted");
    receipt.contract_address.unwrap()
}

pub(super) async fn send(provider: &RpcClient, from: Address, to: Address, input: Vec<u8>) {
    let receipt = transact(provider, TransactionRequest::default().from(from).to(to).input(input.into())).await;
    assert!(receipt.status());
}

async fn submit(tx: &mpsc::Sender<Request>, cmd: Command) -> Option<Vec<engine_core::event::Event>> {
    let (reply, rx) = oneshot::channel();
    tx.send(Request::Submit { cmd, reply: Some(reply) }).await.unwrap();
    crate::test_support::wait_for("the sequencer to answer a submission", rx).await.ok()
}

fn write_entries(path: &Path, entries: &[LogEntry]) {
    let text: String = entries.iter().map(|entry| format!("{}\n", serde_json::to_string(entry).unwrap())).collect();
    std::fs::write(path, text).unwrap();
}
