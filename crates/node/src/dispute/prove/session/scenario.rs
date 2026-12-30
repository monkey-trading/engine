//! A verification session on the deployed `Sp1StepVerifier`, which `scripts/dev-replay-dispute.sh` runs. On an Anvil
//! whose blocks hold Arbitrum's 32 million gas, the verifier's stand-in game opens a session of the verifier's fixture
//! proof, and the side's session code feeds the proof's parts to it from the committed fixture, one transaction a
//! call, until it verifies and decides. The proof is SP1's, so the test shows the node's feed against the real
//! verifier without proving anything. `deploy_verifier` also serves the replay dispute scenario's proved leg.

use std::process::{Command as Process, Stdio};
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U64, U256};
use alloy::rpc::client::RpcClient;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use tokio::time::sleep;

use super::Run;
use crate::checkpoints::scenario::Anvil;
use crate::checkpoints::scenario::deploy;
use crate::dispute::chain::{Endpoint, Reads, Sends, WHENEVER};
use crate::dispute::contract::sp1::sessionsCall;
use crate::dispute::play::Played;
use crate::dispute::prove::parts::Proof;
use crate::dispute::prove::parts::tests::fixture_dir;

sol! {
    function record(bytes32 release, bytes32 program) external;
    function openSession(bytes statement) external returns (uint256 session);
    function decide(uint256 session) external;
    function decidedBy() external view returns (uint256);
}

/// The most gas that a block holds, 32 million as on Arbitrum. No transaction to the verifier may use more.
const BLOCK_GAS: u64 = 32_000_000;

/// The side's reads at one block of a chain reached directly, with no quorum.
pub(crate) struct AtBlock<'a> {
    pub client: &'a RpcClient,
    pub number: u64,
    pub time: u64,
}

impl<'a> AtBlock<'a> {
    /// Returns the reads at the chain's latest block.
    pub(crate) async fn latest(client: &'a RpcClient) -> Self {
        let block: serde_json::Value = client.request("eth_getBlockByNumber", ("latest", false)).await.unwrap();
        let word = |key: &str| u64::from_str_radix(block[key].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
        Self { client, number: word("number"), time: word("timestamp") }
    }
}

impl Reads for AtBlock<'_> {
    fn time(&self) -> u64 {
        self.time
    }

    fn number(&self) -> u64 {
        self.number
    }

    async fn view<C: SolCall + Send>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        let request = TransactionRequest::default().to(to).input(call.abi_encode().into());
        let out: Bytes = self.client.request("eth_call", (request, U64::from(self.number))).await?;
        Ok(C::abi_decode_returns(&out)?)
    }
}

/// Deploys `Sp1StepVerifier` from `from`, with its stages and its hasher, over the release record `programs`, and
/// returns its address.
pub(crate) async fn deploy_verifier(provider: &RpcClient, from: Address, programs: Address) -> Address {
    let hasher = deploy(provider, from, "Poseidon2KoalaBear.sol/Poseidon2KoalaBear.json", &[]).await;
    let mut evaluators = Vec::new();
    for name in ["CompressConstraints0", "CompressConstraints1"] {
        evaluators.push(deploy(provider, from, &format!("CompressConstraints.sol/{name}.json"), &[]).await);
    }
    let stage =
        async |name: &str, args: Vec<u8>| deploy(provider, from, &format!("Sp1Stages.sol/{name}.json"), &args).await;
    let only_hasher = hasher.abi_encode();
    let stages = [
        stage("Sp1HeaderStage", only_hasher.clone()).await,
        stage("Sp1GkrStage", only_hasher.clone()).await,
        stage("Sp1ZerocheckStage", (hasher, evaluators).abi_encode_params()).await,
        stage("Sp1JaggedStage", only_hasher.clone()).await,
        stage("Sp1BasefoldStage", only_hasher.clone()).await,
    ];
    let queries = stage("Sp1QueryStage", only_hasher).await;
    let args = (programs, stages, queries).abi_encode_params();
    deploy(provider, from, "Sp1StepVerifier.sol/Sp1StepVerifier.json", &args).await
}

/// Returns the fixture proof's program hash, which `meta.json` holds.
fn fixture_program() -> B256 {
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture_dir().join("meta.json")).unwrap()).unwrap();
    meta["program"].as_str().unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-replay-dispute.sh runs it"]
async fn dev_scenario_the_side_feeds_the_fixture_proof_to_the_deployed_verifier_until_it_decides() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let _anvil = Anvil(
        Process::new("anvil")
            .args(["--port", &port.to_string(), "--silent", "--gas-limit", &BLOCK_GAS.to_string(), "--base-fee", "0"])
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
    let from = accounts[0];
    let proof = Proof::read(&fixture_dir()).unwrap();
    let program = fixture_program();
    let release = B256::from_slice(&proof.statement[96..128]);
    let programs = deploy(&provider, from, "ReleaseProgramsStandIn.sol/ReleaseProgramsStandIn.json", &[]).await;
    let feeder = Endpoint::new(RpcClient::new_http(url.parse().unwrap()), accounts[1], 31_337, Duration::from_secs(30));
    feeder.send(programs, recordCall { release, program }.abi_encode(), WHENEVER).await.unwrap();
    let verifier = deploy_verifier(&provider, from, programs).await;
    let game = deploy(
        &provider,
        from,
        "FirstVerifiedDecides.sol/FirstVerifiedDecides.json",
        &(verifier, program).abi_encode_params(),
    )
    .await;
    feeder
        .send(game, openSessionCall { statement: proof.statement.clone().into() }.abi_encode(), WHENEVER)
        .await
        .unwrap();
    let session = U256::from(1);

    println!("==> the side computes the proof's run through the stages, then feeds the session a transaction a call");
    let run = Run::compute(&AtBlock::latest(&provider).await, verifier, program, &proof).await.unwrap();
    let (mut moves, mut most_gas, mut total_gas) = (0, 0, 0);
    loop {
        let reads = AtBlock::latest(&provider).await;
        match run.feed((&reads, &feeder), (verifier, session, WHENEVER), &proof).await.unwrap() {
            Played::Moved(_, block) => {
                let landed: serde_json::Value =
                    provider.request("eth_getBlockByNumber", (U64::from(block), false)).await.unwrap();
                let gas =
                    u64::from_str_radix(landed["gasUsed"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
                (most_gas, total_gas, moves) = (most_gas.max(gas), total_gas + gas, moves + 1);
            }
            Played::Waiting => break,
            other => panic!("an unexpected move: {other:?}"),
        }
    }
    let reads = AtBlock::latest(&provider).await;
    assert!(reads.view(verifier, sessionsCall { session }).await.unwrap().verified, "the session verified");
    assert_eq!(moves, proof.transcript.len() + proof.queries.len(), "one transaction a part and a query group");
    assert!(most_gas <= BLOCK_GAS, "no transaction passes {BLOCK_GAS} gas: {most_gas}");
    println!("    {moves} transactions, the most {most_gas} gas, {total_gas} in all");
    assert!(
        run.feed((&reads, &feeder), (verifier, session, WHENEVER), &proof).await.unwrap() == Played::Waiting,
        "nothing more"
    );
    feeder.send(game, decideCall { session }.abi_encode(), WHENEVER).await.unwrap();
    assert_eq!(AtBlock::latest(&provider).await.view(game, decidedByCall {}).await.unwrap(), session);
    println!("PASS: the side fed the fixture proof to the deployed verifier in {moves} transactions, and it decided");
}
