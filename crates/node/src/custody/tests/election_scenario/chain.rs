//! The election scenarios' chain: Anvil at a fixed genesis time, three local RPC proxies for the
//! custody quorum, and the vault, MONKEY, operator registry, and the staking contract it deploys.
//! A chain may finalise each block only two blocks after it, for a scenario whose readers wait on
//! finality.

use std::process::{Command as Process, Stdio};
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::{TransactionReceipt, TransactionRequest};
use alloy::sol_types::{SolCall, SolValue};
use serde_json::{Value, json};
use tokio::time::sleep;

use super::{
    CONFIG_HASH, COOLDOWN_SECS, DEPLOYER_DIGEST, DISTRIBUTION_EPOCH_SECS, EMISSIONS_START_SECS, GOVERNANCE_DELAY_SECS,
    T0_SECS, dev_parameters,
};
use crate::checkpoints::scenario::{Anvil, deploy, transact};
use crate::config::FinalityTag;
use crate::tee::EnclaveKey;

mod abi;
pub(super) use abi::*;
pub(super) mod availability;
pub(super) use availability::Deployed as AvailabilityContracts;
mod disputes;
use availability::Disputes;
pub(super) use disputes::{BOND_BURN_BPS, INPUT_LAG_SECS};
pub(super) mod dispute;
pub(super) mod price_vote;
mod proxies;
pub(super) use proxies::proxies;
mod registration;

/// The handover endpoint a candidate registers when its scenario runs no listener.
const UNSERVED_ENDPOINT: &str = "127.0.0.1:9443";

/// The local chain and the contracts the scenario deployed.
pub(super) struct Chain {
    _anvil: Anvil,
    _proxies: Vec<Anvil>,
    pub(super) provider: RpcClient,
    pub(super) url: String,
    /// The URLs of the three proxies the custody quorum reads through.
    pub(super) proxies: Vec<String>,
    pub(super) accounts: Vec<Address>,
    pub(super) usdc: Address,
    pub(super) vault: Address,
    /// The `MonkeyMinter`, MONKEY's only minter.
    pub(super) minter: Address,
    pub(super) monkey: Address,
    pub(super) governance: Address,
    pub(super) registry: Address,
    /// The key store of the vault's ML-DSA-65 verifier, which holds each admin key's blob a registration is checked
    /// under.
    pub(super) key_store: Address,
    pub(super) staking: Address,
    /// The block the registry, and the staking contract with it, deployed in.
    pub(super) staking_deployed: u64,
    /// The `RegistryLens` beside the registry, once a scenario deploys one.
    pub(super) lens: Option<Address>,
    /// The `OperatorSchedule` the registry names, once a scenario deploys one.
    pub(super) schedule: Option<Address>,
    /// The `ParameterVote` over the schedule and the restriction lifetime the node records with it, once
    /// a scenario deploys one.
    pub(super) vote: Option<(Address, engine_core::types::Millis)>,
    /// The `FaultProof` over the vault and the penalty the node records with it, once a scenario deploys
    /// one.
    pub(super) fault_proof: Option<(Address, engine_core::operator_faults::Penalty)>,
    /// The `FaultProof` the vault names as its dispute contract at its deployment, which strikes and slashes.
    pub(super) dispute_fault_proof: Address,
    /// The `InputProof` the vault names beside it, at `INPUT_LAG_SECS`.
    pub(super) input_proof: Address,
    /// The tag the custody watcher's staking mirror and the vault's readers take as final: the head,
    /// or on a chain started with `start_with_trailing_finality`, Anvil's finalized block.
    pub(super) release_tag: FinalityTag,
    /// The tag at which a posting node's checkpoint worker takes a checkpoint as final. It is the head unless a scenario
    /// sets it, as the input scenario sets the release tag.
    pub(super) poster_finality: FinalityTag,
    /// The source vault, carry file and start time of a node whose fresh log carries another's state.
    pub(super) carry: Option<(Address, std::path::PathBuf, engine_core::types::Millis)>,
    /// Whether a node over this chain names the operator's ML-DSA-65 key, so its log runs the latest version, on which
    /// the registry's elections, installations and turns hand over their admin key pairs (`V111`).
    pub(super) hybrid_operator: bool,
    /// The vault's holds, bond escrow, availability contract and log heads, on a chain started with
    /// `start_with_availability`, and its price vote, on one started with `start_with_price_vote`.
    pub(super) availability: Option<AvailabilityContracts>,
    /// Whether a node over this chain writes a long stretch of commands, its segments at a seat's length.
    pub(super) long_log: bool,
    /// The store's interval cap on a chain started with `start_with_interval_cap`, which a node over it reads through
    /// the custody quorum; any other chain's is `MAX_INTERVAL`, past every scenario's log, and a node takes none.
    pub(super) interval_cap: Option<u64>,
    salts: u64,
}

impl Chain {
    /// Starts Anvil with its genesis at `T0_SECS` and the quorum's proxies, and deploys a mock USDC,
    /// the timelock, the vault with its MONKEY, and the registry, with `deployer_key`'s pair, its address and its
    /// ML-DSA-65 twin (`PqKey::twin`), the operator in effect.
    pub(super) async fn start(enclave: &EnclaveKey, deployer_key: &k256::ecdsa::SigningKey) -> Self {
        Self::launch(enclave, deployer_key, (DEPLOYER_DIGEST, FinalityTag::Latest), (1, Disputes::FaultProof, None))
            .await
    }

    /// `start`, with a vault whose checkpoint store's challenge window is `window` seconds, for a scenario that
    /// strikes checkpoints inside it.
    pub(super) async fn start_with_window(
        enclave: &EnclaveKey,
        deployer_key: &k256::ecdsa::SigningKey,
        window: u64,
    ) -> Self {
        let store = (window, Disputes::FaultProof, None);
        Self::launch(enclave, deployer_key, (DEPLOYER_DIGEST, FinalityTag::Latest), store).await
    }

    /// `start_with_window`, with a vault that names its holds and an availability contract over a bond escrow among
    /// its dispute contracts (`availability`).
    pub(super) async fn start_with_availability(
        enclave: &EnclaveKey,
        deployer_key: &k256::ecdsa::SigningKey,
        window: u64,
    ) -> Self {
        let store = (window, Disputes::Availability, None);
        Self::launch(enclave, deployer_key, (DEPLOYER_DIGEST, FinalityTag::Latest), store).await
    }

    /// `start_with_availability`, with a price vote over the same bond escrow among the vault's dispute contracts too
    /// (`chain::price_vote`).
    pub(super) async fn start_with_price_vote(
        enclave: &EnclaveKey,
        deployer_key: &k256::ecdsa::SigningKey,
        window: u64,
    ) -> Self {
        Self::launch(enclave, deployer_key, (DEPLOYER_DIGEST, FinalityTag::Latest), (window, Disputes::PriceVote, None))
            .await
    }

    /// `start`, with `operator_key` the operator in effect running the release `digest`, and Anvil
    /// finalising each block once two more follow it (`finalize`), which the staking mirror and the
    /// vault's readers wait for.
    pub(super) async fn start_with_trailing_finality(
        enclave: &EnclaveKey,
        operator_key: &k256::ecdsa::SigningKey,
        digest: [u8; 48],
    ) -> Self {
        Self::launch(enclave, operator_key, (digest, FinalityTag::Finalized), (1, Disputes::FaultProof, None)).await
    }

    async fn launch(
        enclave: &EnclaveKey,
        deployer_key: &k256::ecdsa::SigningKey,
        (digest, release_tag): ([u8; 48], FinalityTag),
        (window, disputes, interval_cap): (u64, Disputes, Option<u64>),
    ) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // One slot per epoch: Anvil's finalized block is two below its head.
        let trailing: &[&str] = if release_tag == FinalityTag::Finalized { &["--slots-in-an-epoch", "1"] } else { &[] };
        let anvil = Anvil(
            Process::new("anvil")
                .args(["--port", &port.to_string(), "--silent", "--timestamp", &T0_SECS.to_string()])
                .args(trailing)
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
        let (proxies, urls) = proxies(&url).await;
        let accounts: Vec<Address> = provider.request("eth_accounts", ()).await.unwrap();
        let from = accounts[0];
        let usdc = deploy(&provider, from, "MockUSDC.sol/MockUSDC.json", &[]).await;
        let delay = U256::from(GOVERNANCE_DELAY_SECS);
        let timelock = (delay, vec![from], vec![from], Address::ZERO).abi_encode_params();
        let governance = deploy(&provider, from, "TimelockController.sol/TimelockController.json", &timelock).await;
        let exit = crate::test_support::DEV_EXIT_SCHEDULE;
        let (signer_pq, pq_verifier, key_store) =
            crate::checkpoints::scenario::deploy_pq_with_store(&provider, from, enclave.pq_public_key()).await;
        let signer = Address::from(enclave.address());
        let (tolerance, _, cap, young, _, max_interval) = dispute::checkpoint_terms(interval_cap);
        // The dispute contracts name the vault the deployment after them makes, which names them: the fault proof and
        // the input proof take the two nonces before the vault's, and the availability plan follows the vault.
        let nonce: U64 = provider.request("eth_getTransactionCount", (from, "pending")).await.unwrap();
        let plan = availability::Plan::at(disputes, from, nonce.to::<u64>() + 1);
        let terms = (tolerance, window, cap, young, plan.holds, interval_cap.unwrap_or(max_interval));
        let (vault_at, fault_proof, input_proof) = disputes::deploy_disputes(&provider, from).await;
        let verifiers = (pq_verifier, crate::checkpoints::scenario::exit_verifier_blueprint(&provider).await);
        let mut disputes = plan.disputes(fault_proof);
        disputes.push(input_proof);
        // The verifiers and the exit's timings, static tuples, encode as their members in a row.
        let args = (usdc, signer, signer_pq, verifiers, governance, from, exit, terms, disputes);
        let vault = deploy(&provider, from, "Vault.sol/Vault.json", &args.abi_encode_params()).await;
        assert_eq!(vault, vault_at, "the vault the fault proof names");
        let availability = plan.deploy(&provider, from, (vault, usdc)).await;
        // The MONKEY period budget, 10 MONKEY, is a development value, not an approved production
        // parameter; it caps MONKEY at 525,600, above the scenario's stakes.
        let schedule = (governance, U256::from(10).pow(U256::from(19)), U256::from(EMISSIONS_START_SECS)).abi_encode();
        let minter = deploy(&provider, from, "MonkeyMinter.sol/MonkeyMinter.json", &schedule).await;
        let mut chain = Chain {
            _anvil: anvil,
            _proxies: proxies,
            provider,
            url,
            proxies: urls,
            accounts,
            usdc,
            vault,
            minter,
            monkey: Address::ZERO,
            governance,
            registry: Address::ZERO,
            key_store,
            staking: Address::ZERO,
            staking_deployed: 0,
            lens: None,
            schedule: None,
            vote: None,
            fault_proof: None,
            dispute_fault_proof: fault_proof,
            input_proof,
            release_tag,
            poster_finality: FinalityTag::Latest,
            carry: None,
            hybrid_operator: false,
            availability,
            long_log: false,
            interval_cap,
            salts: 0,
        };
        chain.monkey = chain.view(minter, monkeyCall {}).await;
        let initial = InitialOperator {
            adminKey: Address::from(engine_core::eip712::address(deployer_key.verifying_key()).0),
            adminPqKeyId: crate::admin::PqKey::twin(deployer_key).public_key().key_id(),
            launchDigest: Bytes::from(digest.to_vec()),
            configHash: CONFIG_HASH.into(),
        };
        let (parameters, minimums, maximums) = dev_parameters();
        let args = (
            chain.monkey,
            U256::from(COOLDOWN_SECS),
            U256::from(DISTRIBUTION_EPOCH_SECS),
            governance,
            initial,
            parameters,
            minimums,
            maximums,
        )
            .abi_encode_params();
        chain.registry = deploy(&chain.provider, from, "OperatorRegistry.sol/OperatorRegistry.json", &args).await;
        chain.staking_deployed = chain.provider.request::<_, U64>("eth_blockNumber", ()).await.unwrap().to();
        chain.staking = chain.view(chain.registry, stakingCall {}).await;
        chain
    }

    /// Deploys the registry lens beside the registry.
    pub(super) async fn deploy_lens(&mut self) {
        let args = self.registry.abi_encode();
        self.lens = Some(deploy(&self.provider, self.accounts[0], "RegistryLens.sol/RegistryLens.json", &args).await);
    }

    /// A fresh account no key is held for: Anvil signs for it, and it holds gas.
    pub(super) async fn impersonated(&self, seed: &str) -> Address {
        let account = Address::from_slice(&alloy::primitives::keccak256(seed.as_bytes())[12..]);
        self.impersonate(account).await;
        account
    }

    /// Has Anvil sign for `account`, which it funds with gas.
    pub(super) async fn impersonate(&self, account: Address) {
        self.rpc("anvil_setBalance", json!([account, "0xde0b6b3a7640000"])).await;
        self.rpc("anvil_impersonateAccount", json!([account])).await;
    }

    /// Mints `amount` MONKEY to `account` as `MonkeyMinter`, its only minter, in place of a proven
    /// emission claim, then stakes it all.
    pub(super) async fn stake(&self, account: Address, amount: U256) -> TransactionReceipt {
        self.rpc("anvil_impersonateAccount", json!([self.minter])).await;
        self.rpc("anvil_setBalance", json!([self.minter, "0xde0b6b3a7640000"])).await;
        self.send(self.minter, self.monkey, mintCall { to: account, amount }.abi_encode()).await;
        self.rpc("anvil_stopImpersonatingAccount", json!([self.minter])).await;
        self.send(account, self.monkey, approveCall { spender: self.staking, amount }.abi_encode()).await;
        self.send(account, self.staking, stakeCall { amount }.abi_encode()).await
    }

    /// Deposits `amount` USDC base units into the vault for the house, or for `account`, minting them
    /// to the funder first; the custody watcher credits the deposit from its event.
    pub(super) async fn fund(&self, account: Option<Address>, amount: U256) {
        let funder = self.accounts[0];
        self.send(funder, self.usdc, mintCall { to: funder, amount }.abi_encode()).await;
        self.send(funder, self.usdc, approveCall { spender: self.vault, amount }.abi_encode()).await;
        let deposit = match account {
            Some(account) => depositForCall { account, amount }.abi_encode(),
            None => depositToHouseCall { amount }.abi_encode(),
        };
        self.send(funder, self.vault, deposit).await;
    }

    /// Registers `candidate` with `admin_key`'s pair, its address and its ML-DSA-65 twin (`PqKey::twin`), whose blob it
    /// deploys into the key store first — both halves authorize the registration over the digest naming the pair, as
    /// `register` checks — a self-bond of `bond`, and the release `digest`.
    pub(super) async fn register(
        &self,
        candidate: Address,
        admin_key: &k256::ecdsa::SigningKey,
        bond: U256,
        digest: [u8; 48],
    ) {
        self.register_serving(candidate, admin_key, bond, digest, UNSERVED_ENDPOINT).await;
    }

    /// `register`, with the handover listener at `endpoint` that a successor takes the keys from.
    pub(super) async fn register_serving(
        &self,
        candidate: Address,
        admin_key: &k256::ecdsa::SigningKey,
        bond: U256,
        digest: [u8; 48],
        endpoint: &str,
    ) {
        self.register_serving_at(candidate, admin_key, bond, digest, endpoint, "api.candidate.local").await;
    }

    /// `register_serving`, with the API hostname `api_hostname`, where the candidate's node serves.
    pub(super) async fn register_serving_at(
        &self,
        candidate: Address,
        admin_key: &k256::ecdsa::SigningKey,
        bond: U256,
        digest: [u8; 48],
        endpoint: &str,
        api_hostname: &str,
    ) {
        self.register_release_at(candidate, admin_key, bond, (digest, CONFIG_HASH), endpoint, api_hostname).await;
    }

    /// `register_serving_at`, running the release of `digest` and a config file hashing to
    /// `config_hash`.
    pub(super) async fn register_release_at(
        &self,
        candidate: Address,
        admin_key: &k256::ecdsa::SigningKey,
        bond: U256,
        (digest, config_hash): ([u8; 48], [u8; 32]),
        endpoint: &str,
        api_hostname: &str,
    ) {
        let admin = Address::from(engine_core::eip712::address(admin_key.verifying_key()).0);
        let authorization = self.authorize_registration(candidate, admin_key).await;
        let registration = Registration {
            adminKey: admin,
            adminPqKey: authorization.pq_key.clone(),
            enclave: admin,
            bond,
            launchDigest: Bytes::from(digest.to_vec()),
            configHash: config_hash.into(),
            apiHostname: api_hostname.into(),
            handoverEndpoint: endpoint.into(),
        };
        self.send(candidate, self.registry, authorization.register(registration)).await;
    }

    /// Has the timelock approve `candidate` running the release `digest`.
    pub(super) fn approval(&self, candidate: Address, digest: [u8; 48]) -> Vec<u8> {
        self.approval_of(candidate, digest, CONFIG_HASH)
    }

    /// `approval`, of the release whose config file hashes to `config_hash`.
    pub(super) fn approval_of(&self, candidate: Address, digest: [u8; 48], config_hash: [u8; 32]) -> Vec<u8> {
        let digest = Bytes::from(digest.to_vec());
        setReleaseApprovalCall { candidate, launchDigest: digest, configHash: config_hash.into(), approved: true }
            .abi_encode()
    }

    /// Has the timelock make each call to the registry: schedules them, moves the next block past the
    /// delay, and executes them.
    pub(super) async fn govern(&mut self, calls: Vec<Vec<u8>>) {
        let registry = self.registry;
        self.govern_each(calls.into_iter().map(|call| (registry, call)).collect()).await;
    }

    /// `govern`, each call to its own target.
    pub(super) async fn govern_each(&mut self, calls: Vec<(Address, Vec<u8>)>) {
        let from = self.accounts[0];
        let mut salts = Vec::new();
        for (target, data) in &calls {
            self.salts += 1;
            let salt = B256::from(U256::from(self.salts));
            let schedule = scheduleCall {
                target: *target,
                value: U256::ZERO,
                data: data.clone().into(),
                predecessor: B256::ZERO,
                salt,
                delay: U256::from(GOVERNANCE_DELAY_SECS),
            };
            self.send(from, self.governance, schedule.abi_encode()).await;
            salts.push(salt);
        }
        self.next_block_at(self.latest_timestamp().await + GOVERNANCE_DELAY_SECS).await;
        for ((target, data), salt) in calls.into_iter().zip(salts) {
            let execute =
                executeCall { target, value: U256::ZERO, payload: data.into(), predecessor: B256::ZERO, salt };
            self.send(from, self.governance, execute.abi_encode()).await;
        }
    }

    /// Closes the open election epoch in a block stamped `at`, returning its receipt.
    pub(super) async fn close_epoch_at(&self, at: u64) -> TransactionReceipt {
        self.next_block_at(at).await;
        self.send(self.accounts[1], self.registry, closeEpochCall {}.abi_encode()).await
    }

    /// Mines one block stamped `at`, returning its number.
    pub(super) async fn mine_at(&self, at: u64) -> u64 {
        self.next_block_at(at).await;
        self.rpc("anvil_mine", json!(["0x1"])).await;
        self.provider.request::<_, U64>("eth_blockNumber", ()).await.unwrap().to()
    }

    /// Turns Anvil's mining of each transaction as it arrives off, or back on with a block for those
    /// that waited: while it is off the chain mines only the blocks the scenario asks for.
    pub(super) async fn automine(&self, on: bool) {
        self.rpc("evm_setAutomine", json!([on])).await;
        if on {
            self.rpc("anvil_mine", json!(["0x1"])).await;
        }
    }

    /// Mines the two blocks after the head, which Anvil's finalized block then reaches on a chain
    /// started with `start_with_trailing_finality`.
    pub(super) async fn finalize(&self) {
        self.rpc("anvil_mine", json!(["0x2"])).await;
    }

    /// The revert data of a call from `from` that must revert.
    pub(super) async fn reverted(&self, from: Address, to: Address, input: Vec<u8>) -> Bytes {
        let request = TransactionRequest::default().from(from).to(to).input(input.into());
        let error = self.provider.request::<_, Bytes>("eth_call", (request, "latest")).await.unwrap_err();
        error.as_error_resp().and_then(|e| e.as_revert_data()).expect("the call reverts with data")
    }

    /// A view call at the latest block.
    pub(super) async fn view<C: SolCall>(&self, to: Address, call: C) -> C::Return {
        self.view_at(to, call, "latest").await
    }

    /// A view call at the block `tag` names.
    pub(super) async fn view_at<C: SolCall>(&self, to: Address, call: C, tag: &str) -> C::Return {
        let request = TransactionRequest::default().to(to).input(call.abi_encode().into());
        let out: Bytes = self.provider.request("eth_call", (request, tag)).await.unwrap();
        C::abi_decode_returns(&out).unwrap()
    }

    /// The timestamp of the block `tag` names.
    pub(super) async fn timestamp_at(&self, tag: &str) -> u64 {
        let block: Value = self.provider.request("eth_getBlockByNumber", (tag, false)).await.unwrap();
        u64::from_str_radix(block["timestamp"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
    }

    /// Sends a transaction from an unlocked or impersonated account, asserting it succeeds.
    pub(super) async fn send(&self, from: Address, to: Address, input: Vec<u8>) -> TransactionReceipt {
        let receipt =
            transact(&self.provider, TransactionRequest::default().from(from).to(to).input(input.into())).await;
        assert!(receipt.status(), "transaction to {to} reverted");
        receipt
    }

    pub(super) async fn next_block_at(&self, at: u64) {
        self.rpc("evm_setNextBlockTimestamp", json!([at])).await;
    }

    pub(super) async fn latest_timestamp(&self) -> u64 {
        self.timestamp_at("latest").await
    }

    /// One Anvil control RPC, asserted to succeed.
    pub(super) async fn rpc(&self, method: &str, params: Value) {
        self.rpc_result(method, params).await;
    }

    /// One Anvil control RPC, asserted to succeed, and its result.
    pub(super) async fn rpc_result(&self, method: &str, params: Value) -> Value {
        let response: Value = reqwest::Client::new()
            .post(&self.url)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }
}
