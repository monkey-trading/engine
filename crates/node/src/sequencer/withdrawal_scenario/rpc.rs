//! Local unlocked Anvil transactions and the same Vault ABI used by real clients.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::{Context, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use tokio::time::{interval, sleep, timeout};

mod claims;
mod pq;
pub(super) mod registry;
mod window;
use crate::sequencer::withdrawal_scenario::node::{ChildProcess, free_port};
use crate::tee::EnclaveKey;
use crate::test_support::LOADED_WAIT;
use crate::test_support::dev_config;
use crate::test_support::pq_stack::{PqStack, deploy_pq_stack};
pub(crate) use pq::pq_bytes;
pub(super) use window::{ChallengeWindowOpen, YoungCheckpointCapReached};

sol! {
    struct Withdrawal {
        address account;
        uint256 amount;
        uint64 nonce;
        uint64 approvedSeq;
        uint64 signerEpoch;
        uint64 issuedAt;
        uint64 expiresAt;
    }
    struct InitialOperator { address adminKey; bytes32 adminPqKeyId; bytes launchDigest; bytes32 configHash; }
    struct RegistryParameters {
        uint64 epochLength;
        uint64 finalityMargin;
        uint16 eligibilityBps;
        uint16 quorumBps;
        uint16 maxCandidates;
        uint256 minSelfBond;
        uint64 livenessTimeout;
    }
    struct CandidateRegistration {
        address adminKey;
        bytes adminPqKey;
        address enclave;
        uint256 bond;
        bytes launchDigest;
        bytes32 configHash;
        string apiHostname;
        string handoverEndpoint;
    }
    function withdraw(Withdrawal withdrawal, uint64 checkpointSeq, bytes32[] siblings, bytes signature, bytes pqSignature) external;
    function mint(address to, uint256 amount) external;
    function approve(address spender, uint256 amount) external returns (bool);
    function deposit(uint256 amount) external returns (uint256);
    function depositToHouse(uint256 amount) external returns (uint256);
    function balanceOf(address owner) external view returns (uint256);
    function totalWithdrawn() external view returns (uint256);
    function latestSeq() external view returns (uint64);
    function latestRoot() external view returns (bytes32);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
    function usedNonces(address account, uint64 nonce) external view returns (bool);
    function withdrawalsPaused() external view returns (bool);
    function pauseWithdrawals() external;
    function retireSigner() external;
    function signerEpoch() external view returns (uint64);
    function setSigner(address signer, bytes32 signerPq) external;
    function checkpointSignerPq() external view returns (bytes32);
    function setPauses(bool depositsPaused, bool withdrawalsPaused) external;
    function setCurrentRelease(bytes launchDigest, bytes32 configHash) external;
    function currentRelease() external view returns (bytes32);
    function releaseGeneration() external view returns (uint64);
    function syncRelease() external;
    function monkey() external view returns (address);
    function stake(uint256 amount) external;
    function setRegistry(address registry_) external;
    function authorizationNonce(address adminKey) external view returns (uint256);
    function register(CandidateRegistration registration, bytes signature, bytes pqSignature) external;
    function setEnclave(address enclave) external;
    function setReleaseApproval(address candidate, bytes launchDigest, bytes32 configHash, bool approved) external;
    function setRelease(bytes launchDigest, bytes32 configHash) external;
    function setRotation(bool enabled) external;
    function promote() external returns (uint64);
    function setCustody(address vault_, address schedule_) external;
    function staking() external view returns (address);
    function delegate(address candidate, uint256 amount) external;
    function redelegate(address from, address to, uint256 amount) external;
    function operatorInEffect() external view returns (address candidate, address adminKey, bytes32 adminPqKeyId, bytes32 release, uint64 since);
    function closeEpoch() external returns (uint64);
    function openEpochStart() external view returns (uint64);
    function rotationEnabled() external view returns (bool);
    function pendingElection()
        external
        view
        returns (uint64 epoch, address candidate, address adminKey, bytes32 adminPqKeyId, bytes32 release, uint64 effectiveAt);
    function schedule(address target, uint256 value, bytes data, bytes32 predecessor, bytes32 salt, uint256 delay) external;
    function execute(address target, uint256 value, bytes payload, bytes32 predecessor, bytes32 salt) external payable;
    event WithdrawalPaid(address indexed account, uint256 amount, uint64 indexed nonce, uint64 approvedSeq);
}

pub(super) struct Chain {
    pub url: String,
    pub token: Address,
    pub vault: Address,
    /// The `MonkeyMinter` the node reads the emission period budget from.
    pub minter: Address,
    /// The vault's timelock, whose only proposer is `deployer` and whose delay is one second.
    pub timelock: Address,
    pub relayer: Address,
    pub payer: Address,
    pub funder: Address,
    pub signer: engine_core::types::AccountId,
    /// The ML-DSA-65 key of `signer`, whose id the vault's signer epoch holds.
    pub signer_pq: engine_wire::PqPublicKey,
    /// The ML-DSA-65 stack the vault reads `signer_pq`'s blob through.
    pub pq: PqStack,
    /// The operator registry the standby scenario deploys and the vault follows.
    pub registry: Address,
    /// The log-head contract and the funded relayer account a rotating node posts through.
    pub log_heads: (Address, Address),
    /// Held for writing while a block is mined; node RPC proxies hold it for reading.
    pub mining: Arc<RwLock<()>>,
    client: reqwest::Client,
    /// Deploys, proposes to the timelock, and is the Vault's guardian, as the deployment's
    /// multisig is.
    pub deployer: Address,
    miner: JoinHandle<anyhow::Result<()>>,
    _anvil: ChildProcess,
}

impl Drop for Chain {
    /// Stops block production with the chain it mines.
    fn drop(&mut self) {
        self.miner.abort();
    }
}

impl Chain {
    /// Starts an isolated chain mined once a second and deploys token, actual OZ timelock and Vault, whose checkpoint
    /// store holds stamps to the development tolerance of block time.
    /// Error cases:
    /// - Anvil, compiled artifacts, RPC, or a deployment is unavailable
    pub async fn start(dir: &Path) -> anyhow::Result<Self> {
        Self::start_with(dir, crate::test_support::checkpoint_terms(crate::test_support::DEV_STAMP_TOLERANCE)).await
    }

    /// `start`, the vault's checkpoint store taking `terms`: a scenario that warps the chain's clock days past its
    /// nodes' gives a stamp tolerance as long as its warps.
    /// Error cases:
    /// - as `start`
    pub async fn start_with(dir: &Path, terms: crate::test_support::CheckpointTerms) -> anyhow::Result<Self> {
        let port = free_port()?;
        let mut anvil = ChildProcess::spawn(
            "anvil",
            &[
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--chain-id",
                "31337",
                "--no-mining",
                "--slots-in-an-epoch",
                "1",
                "--silent",
            ],
            &dir.join("anvil.log"),
            &[],
            None,
        )?;
        let mut cfg = dev_config();
        cfg.tee.use_published_mock_key = true;
        let key = EnclaveKey::for_config(&cfg.tee)?;
        let (url, client) =
            (format!("http://127.0.0.1:{port}"), reqwest::Client::builder().timeout(LOADED_WAIT).build()?);
        timeout(LOADED_WAIT, async {
            while rpc::<String>(&client, &url, "eth_chainId", json!([])).await.is_err() {
                anvil.check()?;
                sleep(Duration::from_millis(40)).await;
            }
            anyhow::Ok(())
        })
        .await
        .context("local Anvil startup")??;
        let mining = Arc::new(RwLock::new(()));
        let mut chain = Self {
            miner: tokio::spawn(mine(client.clone(), url.clone(), mining.clone())),
            url,
            token: Address::ZERO,
            vault: Address::ZERO,
            minter: Address::ZERO,
            timelock: Address::ZERO,
            relayer: Address::ZERO,
            payer: Address::ZERO,
            funder: Address::ZERO,
            deployer: Address::ZERO,
            registry: Address::ZERO,
            log_heads: (Address::ZERO, Address::ZERO),
            signer: engine_core::types::AccountId(key.address()),
            signer_pq: key.pq_public_key().clone(),
            pq: PqStack { key_store: Address::ZERO, verifier: Address::ZERO },
            mining,
            client,
            _anvil: anvil,
        };
        let accounts: Vec<Address> = chain.request("eth_accounts", json!([])).await?;
        let deployer = accounts[0];
        chain.deployer = deployer;
        chain.payer = accounts[7];
        chain.funder = accounts[8];
        chain.relayer = accounts[9];
        chain.token = chain.deploy(deployer, "MockUSDC.sol/MockUSDC.json", &[]).await?;
        chain.timelock = chain
            .deploy(
                deployer,
                "TimelockController.sol/TimelockController.json",
                &(U256::from(1), vec![deployer], vec![Address::ZERO], Address::ZERO).abi_encode_params(),
            )
            .await?;
        chain.pq = deploy_pq_stack(async |code| chain.create(deployer, code).await).await?;
        let signer_pq = chain.store_key(key.pq_public_key()).await?;
        let exit = crate::test_support::DEV_EXIT_SCHEDULE;
        let (signer, verifier) = (Address::from(key.address()), chain.pq.verifier);
        let disputes: Vec<Address> = Vec::new();
        let vault = (
            chain.token,
            signer,
            signer_pq,
            verifier,
            chain.timelock,
            deployer,
            exit.0,
            exit.1,
            exit.2,
            terms,
            disputes,
        );
        chain.vault = chain.deploy(deployer, "Vault.sol/Vault.json", &vault.abi_encode_params()).await?;
        chain.deploy_minter(Duration::ZERO).await?;
        // The node's start reads the vault at the withdrawal finality tag, which trails `safe`, and the minter,
        // deployed after it, at the credit tag.
        timeout(LOADED_WAIT, async {
            while chain.request::<String>("eth_getCode", json!([chain.minter, "finalized"])).await? == "0x" {
                sleep(Duration::from_millis(100)).await;
            }
            anyhow::Ok(())
        })
        .await
        .context("the Vault and minter deployments reaching the finalized block")??;
        Ok(chain)
    }

    /// Calls only the freshly started loopback chain under a per-request deadline.
    /// Error cases:
    /// - transport, HTTP, JSON-RPC, or response decoding fails
    pub async fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> anyhow::Result<T> {
        rpc(&self.client, &self.url, method, params).await
    }

    /// Fails if Anvil exited or block production stopped.
    /// Error cases:
    /// - the Anvil process or the miner task has finished
    pub fn check(&mut self) -> anyhow::Result<()> {
        self._anvil.check()?;
        ensure!(!self.miner.is_finished(), "local block production stopped");
        Ok(())
    }

    /// Sends a real local transaction and waits for its mined receipt.
    /// Error cases:
    /// - submission, receipt polling, or the inclusion deadline fails
    async fn transact(&self, from: Address, to: Option<Address>, data: Vec<u8>) -> anyhow::Result<TransactionReceipt> {
        self.transact_with_gas(from, to, data, 12_000_000).await
    }

    /// `transact` with a gas limit of `gas`.
    /// Error cases:
    /// - see `transact`
    pub(super) async fn transact_with_gas(
        &self,
        from: Address,
        to: Option<Address>,
        data: Vec<u8>,
        gas: u64,
    ) -> anyhow::Result<TransactionReceipt> {
        let data = format!("0x{}", hex::encode(data));
        let mut transaction = json!({"from":from,"data":data,"gas":format!("{gas:#x}")});
        if let Some(to) = to {
            transaction["to"] = json!(to);
        }
        let hash: B256 = self.request("eth_sendTransaction", json!([transaction])).await?;
        timeout(LOADED_WAIT, async {
            loop {
                if let Some(receipt) =
                    self.request::<Option<TransactionReceipt>>("eth_getTransactionReceipt", json!([hash])).await?
                {
                    return Ok(receipt);
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .context("local transaction inclusion")?
    }

    /// Deploys a `MonkeyMinter` under the timelock as the chain's minter, its emission schedule starting `lead`
    /// after the chain's latest block: the start a scenario that initialises the engine's emissions gives it. The
    /// MONKEY period budget, 1 MONKEY, is a development value.
    /// Error cases:
    /// - a read or the deployment fails
    pub(super) async fn deploy_minter(&mut self, lead: Duration) -> anyhow::Result<()> {
        let latest: Value = self.request("eth_getBlockByNumber", json!(["latest", false])).await?;
        let now: U256 = serde_json::from_value(latest["timestamp"].clone()).context("a block timestamp")?;
        let start = now + U256::from(lead.as_secs());
        let schedule = (self.timelock, U256::from(10).pow(U256::from(18)), start).abi_encode();
        self.minter = self.deploy(self.deployer, "MonkeyMinter.sol/MonkeyMinter.json", &schedule).await?;
        Ok(())
    }

    /// Deploys compiled creation bytecode with actual ABI constructor arguments.
    /// Error cases:
    /// - the artifact is absent/malformed or contract creation reverts
    pub(super) async fn deploy(&self, from: Address, artifact: &str, args: &[u8]) -> anyhow::Result<Address> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/out").join(artifact);
        let value: Value = serde_json::from_slice(
            &std::fs::read(&path).with_context(|| format!("forge build first: {}", path.display()))?,
        )?;
        let mut code =
            hex::decode(value["bytecode"]["object"].as_str().context("creation bytecode")?.trim_start_matches("0x"))?;
        code.extend_from_slice(args);
        self.create(from, code).await.with_context(|| format!("deploying {artifact}"))
    }

    /// Deploys `code`, creation bytecode with its constructor's arguments.
    /// Error cases:
    /// - the creation reverts
    async fn create(&self, from: Address, code: Vec<u8>) -> anyhow::Result<Address> {
        let receipt = self.transact(from, None, code).await?;
        ensure!(receipt.status(), "local deployment reverted");
        receipt.contract_address.context("creation receipt omitted its address")
    }

    /// Executes a token or Vault call and requires successful EVM execution.
    /// Error cases:
    /// - transaction submission or execution fails
    pub async fn send(&self, from: Address, to: Address, data: Vec<u8>) -> anyhow::Result<TransactionReceipt> {
        let selector = hex::encode(data.get(..4.min(data.len())).unwrap_or_default());
        let receipt = self.transact(from, Some(to), data.clone()).await?;
        let reason = if receipt.status() {
            String::new()
        } else {
            self.revert_reason(to, &data).await.map(|reason| format!(": {reason}")).unwrap_or_default()
        };
        ensure!(
            receipt.status(),
            "local contract transaction to {to} reverted (selector 0x{selector}, from {from}){reason}"
        );
        Ok(receipt)
    }

    /// The Vault's guardian.
    pub fn guardian(&self) -> Address {
        self.deployer
    }

    /// Reads a typed ABI value at latest; production canonical-finality reads run inside the node.
    /// Error cases:
    /// - RPC or ABI decoding fails
    pub async fn read<C: SolCall>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        let value: String = self
            .request("eth_call", json!([{"to":to,"data":format!("0x{}",hex::encode(call.abi_encode()))},"latest"]))
            .await?;
        Ok(C::abi_decode_returns(&hex::decode(value.trim_start_matches("0x"))?)?)
    }

    /// Has the timelock call the Vault with `data`: the deployer schedules it, and once its delay has
    /// passed in a mined block anyone executes it.
    /// Error cases:
    /// - scheduling fails, or execution keeps reverting past the deadline
    pub async fn govern(&self, data: Vec<u8>) -> anyhow::Result<()> {
        self.govern_target(self.vault, data).await
    }

    /// Has the timelock make `launch_digest` running the config whose SHA-256 is `config_sha256`
    /// the Vault's current release, in a new generation, and waits until the finalized block, where
    /// nodes read it, does; returns that generation.
    /// Error cases:
    /// - governance fails, the release is not finalized in time, or a read fails
    pub async fn set_current_release(&self, launch_digest: &[u8; 48], config_sha256: [u8; 32]) -> anyhow::Result<u64> {
        let generation = self.read(self.vault, releaseGenerationCall {}).await? + 1;
        let call =
            setCurrentReleaseCall { launchDigest: launch_digest.to_vec().into(), configHash: config_sha256.into() };
        self.govern(call.abi_encode()).await?;
        let release = alloy::primitives::keccak256([launch_digest.as_slice(), &config_sha256].concat());
        timeout(LOADED_WAIT, async {
            loop {
                if self.read_finalized(releaseGenerationCall {}).await? == generation {
                    ensure!(self.read_finalized(currentReleaseCall {}).await? == release, "another release was set");
                    return anyhow::Ok(generation);
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("the current release never reached the finalized block")?
    }

    /// Waits until the vault's current release at the finalized block is `release`, which nodes
    /// read at startup; a just-mined promotion names it at `latest` first.
    /// Error cases:
    /// - the release never reaches the finalized block
    pub(crate) async fn wait_finalized_release(&self, release: B256) -> anyhow::Result<()> {
        timeout(LOADED_WAIT, async {
            loop {
                if self.read_finalized(currentReleaseCall {}).await? == release {
                    return anyhow::Ok(());
                }
                sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .context("the release never reached the finalized block")?
    }

    /// The Vault's answer to `call` at the finalized block.
    /// Error cases:
    /// - the RPC or decoding fails
    async fn read_finalized<C: SolCall>(&self, call: C) -> anyhow::Result<C::Return> {
        let data = format!("0x{}", hex::encode(call.abi_encode()));
        let value: String = self.request("eth_call", json!([{"to":self.vault,"data":data},"finalized"])).await?;
        Ok(C::abi_decode_returns(&hex::decode(value.trim_start_matches("0x"))?)?)
    }

    /// Funds a controlled test user and deposits through actual Vault transactions.
    /// Error cases:
    /// - local funding, token allowance, or a real deposit fails
    pub async fn deposit(&self, account: Address, units: u64, house: bool) -> anyhow::Result<()> {
        let _: Value = self.request("anvil_impersonateAccount", json!([account])).await?;
        let _: Value = self.request("anvil_setBalance", json!([account, "0xde0b6b3a7640000"])).await?;
        let amount = U256::from(units) * U256::from(1_000_000);
        self.send(self.deployer, self.token, mintCall { to: account, amount }.abi_encode()).await?;
        self.send(account, self.token, approveCall { spender: self.vault, amount }.abi_encode()).await?;
        let input =
            if house { depositToHouseCall { amount }.abi_encode() } else { depositCall { amount }.abi_encode() };
        self.send(account, self.vault, input).await?;
        Ok(())
    }

    /// Checks that malformed or replayed claims revert without sending any transaction.
    /// Error cases:
    /// - an invalid call unexpectedly succeeds
    pub async fn refuses(&self, input: Vec<u8>) -> anyhow::Result<()> {
        self.refuses_call(self.vault, input).await
    }

    /// Submits the duplicate claim on-chain and requires its mined receipt to revert.
    /// Error cases:
    /// - submission fails or the replay unexpectedly executes successfully
    pub async fn duplicate_reverts(&self, input: Vec<u8>) -> anyhow::Result<()> {
        let receipt = self.transact(self.payer, Some(self.vault), input).await?;
        ensure!(
            !receipt.status() && receipt.logs().is_empty(),
            "duplicate payment transaction did not revert atomically"
        );
        Ok(())
    }
}

/// Sends one JSON-RPC request to the loopback chain.
/// Error cases:
/// - transport, HTTP, JSON-RPC, or response decoding fails
async fn rpc<T: DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    method: &str,
    params: Value,
) -> anyhow::Result<T> {
    let response: Value = client
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(response.get("error").is_none(), "local RPC {method}: {}", response["error"]);
    Ok(serde_json::from_value(response.get("result").context("RPC result missing")?.clone())?)
}

/// Mines one block a second while no proxied node request is in flight. While Anvil mines, two
/// reads pinned to the latest block hash can see different states, which the node would take as a
/// conflicting checkpoint or collateral read.
/// Error cases:
/// - Anvil refuses or stops answering a mining request
async fn mine(client: reqwest::Client, url: String, mining: Arc<RwLock<()>>) -> anyhow::Result<()> {
    let mut tick = interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let _mining = mining.write().await;
        rpc::<Value>(&client, &url, "evm_mine", json!([])).await.context("mining a local block")?;
    }
}
