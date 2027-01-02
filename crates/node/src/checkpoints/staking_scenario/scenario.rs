//! The chain, the deployed vault, token, and staking contract, and the node the staking scenario
//! drives, which it can stop and restart.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use axum::extract::ConnectInfo;
use axum::{Extension, Router};
use engine_core::Fixed;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::staking::StakingConfig;
use engine_core::types::AccountId;
use governor::Quota;
use governor::clock::DefaultClock;
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::{
    CHECKPOINT_EVERY, COOLDOWN_MS, COOLDOWN_SECS, DEV_PERIOD_BUDGET, EPOCH_MS, FLOOR, NOW, TIMELOCK_DELAY_SECS,
    monkeyCall,
};
use crate::api::{ApiState, MAX_BACKFILLS, router};
use crate::checkpoints::scenario::{Anvil, deploy, send};
use crate::checkpoints::{CheckpointChain, CheckpointRpc, Poster, View};
use crate::clock::test_clock::TestClock;
use crate::config::{CheckpointSection, FinalityTag, Genesis, RateLimit};
use crate::history::{INDEX_FILE, Reader};
use crate::limits::ApiLimits;
use crate::log::{CheckpointDomain, CheckpointParent, Manifest};
use crate::sequencer::{Sequencer, SequencerConfig, genesis_commands};
use crate::tee::{AttestationBundle, EnclaveKey, MockAttestor, attest_bundle};
use crate::test_support::{dev_config, sample_around, scratch_dir, sequencer_config};

sol! {
    function setVault(address next) external;
    function schedule(address target, uint256 value, bytes data, bytes32 predecessor, bytes32 salt, uint256 delay) external;
    function execute(address target, uint256 value, bytes payload, bytes32 predecessor, bytes32 salt) external payable;
}

/// The chain, the deployed vault, token, and staking contract, and the node, which the scenario
/// can stop and restart.
pub(super) struct Scenario {
    pub(super) _anvil: Anvil,
    pub(super) url: String,
    pub(super) funder: Address,
    pub(super) provider: RpcClient,
    pub(super) relayer: Address,
    pub(super) usdc: Address,
    pub(super) vault: Address,
    pub(super) minter: Address,
    pub(super) monkey: Address,
    pub(super) staking: Address,
    pub(super) stakers: [AccountId; 2],
    pub(super) key: Arc<EnclaveKey>,
    pub(super) clock: Arc<TestClock>,
    pub(super) dir: PathBuf,
    section: CheckpointSection,
    domain: CheckpointDomain,
    pub(super) genesis: Genesis,
    pub(super) operator: Operator,
    /// Canonical house and trader deposits credited so far, backed by the Vault.
    pub(super) deposits: Fixed,
    pub(super) node: Option<Node>,
    pub(super) access: super::access::Source,
}

/// A running sequencer, its checkpoint worker, and the API over it.
pub(super) struct Node {
    pub(super) app: Router,
    pub(super) state: ApiState,
    sequencer: JoinHandle<anyhow::Result<()>>,
    poster: JoinHandle<anyhow::Result<()>>,
    status: JoinHandle<()>,
    pub(super) reconciled: watch::Receiver<bool>,
}

impl Scenario {
    /// Starts Anvil, deploys a mock USDC, the vault with its MONKEY token, and the staking
    /// contract, and starts the node with the staking config in its genesis, on the chain's clock once the
    /// timelock's delay has passed.
    pub(super) async fn start() -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let genesis = (NOW / 1000) as u64 - TIMELOCK_DELAY_SECS;
        let anvil = Anvil(
            Process::new("anvil")
                .args(["--port", &port.to_string(), "--silent", "--timestamp", &genesis.to_string()])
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
        let key = Arc::new(EnclaveKey::generate());
        let usdc = deploy(&provider, accounts[0], "MockUSDC.sol/MockUSDC.json", &[]).await;
        // Constructor arguments: `abi_encode` on a tuple with dynamic members prefixes an offset,
        // so the timelock's arrays are assembled as the head and tails it expects.
        let mut governance_args = U256::from(TIMELOCK_DELAY_SECS).to_be_bytes::<32>().to_vec();
        governance_args.extend_from_slice(&U256::from(0x80).to_be_bytes::<32>());
        governance_args.extend_from_slice(&U256::from(0xC0).to_be_bytes::<32>());
        governance_args.extend_from_slice(Address::ZERO.into_word().as_slice());
        for _ in 0..2 {
            governance_args.extend_from_slice(&U256::from(1).to_be_bytes::<32>());
            governance_args.extend_from_slice(accounts[0].into_word().as_slice());
        }
        let governance =
            deploy(&provider, accounts[0], "TimelockController.sol/TimelockController.json", &governance_args).await;
        let exit = crate::test_support::DEV_EXIT_SCHEDULE;
        let (tolerance, _, cap, young, holds, max_interval) =
            crate::test_support::checkpoint_terms(crate::test_support::DEV_STAMP_TOLERANCE);
        let terms = (tolerance, crate::test_support::CLAIM_SCENARIO_WINDOW, cap, young, holds, max_interval);
        let (signer_pq, pq_verifier) =
            crate::checkpoints::scenario::deploy_pq(&provider, accounts[0], key.pq_public_key()).await;
        let signer = Address::from(key.address());
        let disputes: Vec<Address> = Vec::new();
        let verifiers = (pq_verifier, crate::checkpoints::scenario::exit_verifier_blueprint(&provider).await);
        // The verifiers and the exit's timings, static tuples, encode as their members in a row.
        let args = (usdc, signer, signer_pq, verifiers, governance, accounts[0], exit, terms, disputes);

        let vault = deploy(&provider, accounts[0], "Vault.sol/Vault.json", &args.abi_encode_params()).await;
        // The minter's emission schedule is the one the scenario initialises the engine with.
        let schedule = (governance, U256::from(DEV_PERIOD_BUDGET), U256::from(NOW / 1000)).abi_encode();
        let minter = deploy(&provider, accounts[0], "MonkeyMinter.sol/MonkeyMinter.json", &schedule).await;
        // The timelock names the vault for the minter, past its two-day delay, before anything is staked.
        let set_vault = setVaultCall { next: vault }.abi_encode();
        let (delay, salt) = (U256::from(TIMELOCK_DELAY_SECS), B256::ZERO);
        let schedule = scheduleCall {
            target: minter,
            value: U256::ZERO,
            data: set_vault.clone().into(),
            predecessor: salt,
            salt,
            delay,
        };
        send(&provider, accounts[0], governance, schedule.abi_encode()).await;
        let _: serde_json::Value = provider.request("evm_increaseTime", serde_json::json!([delay])).await.unwrap();
        let execute =
            executeCall { target: minter, value: U256::ZERO, payload: set_vault.into(), predecessor: salt, salt };
        send(&provider, accounts[0], governance, execute.abi_encode()).await;
        let monkey = {
            let request = TransactionRequest::default().to(minter).input(monkeyCall {}.abi_encode().into());
            let out: Bytes = provider.request("eth_call", (request, "latest")).await.unwrap();
            monkeyCall::abi_decode_returns(&out).unwrap()
        };
        let staking = deploy(
            &provider,
            accounts[0],
            "Staking.sol/Staking.json",
            &(monkey, U256::from(COOLDOWN_SECS), U256::from(EPOCH_MS / 1000)).abi_encode(),
        )
        .await;
        let mut genesis = dev_config().genesis;
        genesis.house_capital = Fixed::ZERO;
        // The epochs' sums charge the flat 10% profit fee; the holding-time fee has a scenario of its own.
        genesis.params.profit_fee_curve.clear();
        genesis.staking =
            Some(StakingConfig { liquidity_floor: FLOOR, epoch_ms: EPOCH_MS, start_ms: NOW, cooldown_ms: COOLDOWN_MS });
        let section: CheckpointSection = toml::from_str(&format!(
            "rpc_url = {url:?}\nrelayer = '{:#x}'\nretry_interval = '40ms'\nrpc_timeout = '2s'",
            accounts[9]
        ))
        .unwrap();
        let clock = Arc::new(TestClock::at(NOW));
        let operator = {
            let mut cfg = dev_config();
            cfg.custody.vault = format!("{vault:#x}");
            cfg.operator().unwrap()
        };
        let access = super::access::Source::start(clock.clone(), operator).await;
        let mut s = Scenario {
            _anvil: anvil,
            url,
            funder: accounts[0],
            provider,
            relayer: accounts[1],
            usdc,
            vault,
            minter,
            monkey,
            staking,
            stakers: [AccountId(accounts[2].into()), AccountId(accounts[3].into())],
            key,
            clock,
            access,
            dir: scratch_dir("staking-anvil"),
            section,
            domain: CheckpointDomain { chain_id: 31337, vault: AccountId(vault.into()) },
            genesis,
            operator,
            deposits: Fixed::ZERO,
            node: None,
        };
        s.start_node().await;
        s.init_input_counters().await;
        let house = s.fund(None, FLOOR).await;
        s.finalize_funding(&house).await;
        assert_eq!(s.query(|engine| engine.house_cash()).await, FLOOR);
        s
    }

    /// Recovers the sequencer from the log, as a node boot does: from the vault's posted checkpoint,
    /// with the genesis that stakes on a fresh log, and the unposted checkpoints queued.
    pub(super) async fn start_node(&mut self) {
        let poster = Poster {
            chain: CheckpointRpc::new(
                &self.section,
                self.domain,
                self.usdc,
                FinalityTag::Latest,
                0,
                &self.dir,
                AccountId(self.key.address()),
            )
            .unwrap(),
            registry: None,
            domain: self.domain,
            signer: AccountId(self.key.address()),
            retry: self.section.retry_interval,
            pending_deposits_critical_after: Duration::from_secs(1),
            post_withheld: Default::default(),
            episodes: Default::default(),
            relayer_gas: None,
            struck: Default::default(),
        };
        let parent = match poster.chain.state(View::Finalized).await.unwrap().checkpoint {
            Some((seq, root)) => CheckpointParent { has_checkpoint: true, seq, root: root.parse().unwrap() },
            None => CheckpointParent::default(),
        };
        let (work_tx, work_rx) = mpsc::channel(64);
        let (stream, _) = broadcast::channel(1024);
        let (withdrawals, _) = mpsc::unbounded_channel();
        let (manifest_tx, manifest) = watch::channel(Manifest::default());
        let cfg = SequencerConfig {
            segment_commands: 1_000,
            checkpoint_every: CHECKPOINT_EVERY,
            checkpoint_parent: parent,
            checkpoints: Some(work_tx),
            vault: self.domain.vault,
            operator: self.operator,
            client_auth: ClientAuth::Eip712 { chain_id: self.domain.chain_id, vault: self.domain.vault },
            access_policy: Some(self.access.policy.clone()),
            clock: self.clock.clone(),
            genesis: genesis_commands(&self.genesis),
            close_spread_ceilings: self.genesis.close_spread_ceilings.clone(),
            ..sequencer_config(&self.dir, manifest_tx)
        };
        let mut seq = Sequencer::recover(cfg, self.key.clone(), stream.clone(), withdrawals).unwrap();
        seq.activate_protocol().unwrap();
        if seq.needs_genesis() {
            seq.genesis(&self.genesis).unwrap();
        }
        seq.trust(sample_around(self.clock.as_ref())).unwrap();
        let recovery = seq.take_recovery_checkpoints();
        let (tx, rx) = mpsc::channel(1024);
        let sequencer = tokio::spawn(seq.run(rx));
        let (status_tx, mut status_rx) = mpsc::channel(64);
        let (observed, reconciled) = watch::channel(false);
        let sequencer_tx = tx.clone();
        let status = tokio::spawn(async move {
            while let Some(message) = status_rx.recv().await {
                let checked = matches!(&message, crate::sequencer::Request::CheckpointStatus { health: Some(_), .. });
                if sequencer_tx.send(message).await.is_err() {
                    break;
                }
                if checked {
                    observed.send_replace(true);
                }
            }
        });
        let poster = tokio::spawn(poster.run_with_recovery(work_rx, status_tx, recovery));
        let unlimited = |_: RateLimit| Quota::per_second(NonZeroU32::MAX);
        let bundle = AttestationBundle {
            enclave_address: self.key.address(),
            config_sha256: [0; 32],
            tls_public_key_sha256: [0; 32],
            encryption_key: None,
            pq_public_key: None,
        };
        let state = ApiState {
            tx,
            stream,
            attestation: Arc::new(attest_bundle(&MockAttestor, &bundle).unwrap()),
            auth: ClientAuth::Eip712 { chain_id: self.domain.chain_id, vault: self.domain.vault },
            protocol: engine_core::protocol::ProtocolVersion::LATEST,
            access: Some(self.access.client.clone()),
            operator: self.operator,
            mock_custody: false,
            // The sequencer's clock, as the node gives both: kept screening decisions age with it.
            clock: self.clock.clone(),
            log_dir: self.dir.clone(),
            daily_snapshots: None,
            manifest,
            backfills: Arc::new(Semaphore::new(MAX_BACKFILLS)),
            limits: Arc::new(ApiLimits::with_quota(&dev_config().api, unlimited, DefaultClock::default())),
            history: Reader::new(self.dir.join(INDEX_FILE), watch::channel(true).1),
            marks: crate::test_support::marks_reader(),
            stats: crate::test_support::stats(),
            minter_schedule: Some(EmissionSchedule { start_ms: NOW, period_budget: TokenUnits(DEV_PERIOD_BUDGET) }),
            staking_terms: None,
            status: Default::default(),
            payouts_enabled: true,
            collateral: None,
            listing: Default::default(),
            archive_objects: None,
            operators: None,
            operator_hostname: None,
            signing: crate::test_support::signing(),
        };
        let app = router(state.clone()).layer(Extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9)))));
        self.node = Some(Node { app, state, sequencer, poster, status, reconciled });
    }

    /// Stops the checkpoint worker and the sequencer, which drains and writes a final checkpoint.
    pub(super) async fn stop(&mut self) {
        let Node { app, state, sequencer, poster, status, reconciled } = self.node.take().expect("the node is running");
        poster.abort();
        let _ = poster.await;
        status.abort();
        let _ = status.await;
        drop((app, state, reconciled));
        sequencer.await.unwrap().unwrap();
    }

    pub(super) fn node(&self) -> &Node {
        self.node.as_ref().expect("the node is running")
    }
}
