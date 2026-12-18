//! The scenario's on-chain claims: proofs read from the API, claimed against the checkpoint they
//! name, and the signer changes that end them; and a minter older than the claims' cap, refused by name through the
//! custody quorum.

use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use axum::http::StatusCode;
use engine_core::command::Command;
use engine_core::merkle::EntitlementProof;
use engine_core::types::AccountId;
use serde_json::json;
use tokio::time::sleep;

use crate::checkpoints::emissions_scenario::{Scenario, claimEmissionsCall, latestRootCall, latestSeqCall, monkeyCall};
use crate::checkpoints::minter_schedule::MinterPredatesCap;
use crate::checkpoints::scenario::{deploy, send};
use crate::checkpoints::store::payableFromCall;
use crate::config::{CustodySection, FinalityTag, NodeConfig};
use crate::test_support::ANVIL_CONFIG;

sol! {
    function retireSigner() external;
    function setSigner(address signer, bytes32 signerPq) external;
    function schedule(address target, uint256 value, bytes data, bytes32 predecessor, bytes32 salt, uint256 delay) external;
    function execute(address target, uint256 value, bytes payload, bytes32 predecessor, bytes32 salt) external payable;
}

impl Scenario {
    /// EVM custody over three providers, each the scenario's Anvil, holding its vault, token and minter, as a node
    /// reads the minter's emission schedule through.
    pub(super) fn custody(&self) -> CustodySection {
        let mut cfg: NodeConfig = toml::from_str(&std::fs::read_to_string(ANVIL_CONFIG).unwrap()).unwrap();
        let url = self.section.rpc_url.expose().unwrap();
        let evm = cfg.custody.evm.as_mut().expect("anvil.toml's custody is EVM");
        evm.providers =
            (0..3).map(|i| toml::from_str(&format!("name = 'anvil-{i}'\nrpc_url = '{url}'")).unwrap()).collect();
        (evm.usdc, evm.minter, evm.finality_tag) = (self.usdc, self.minter, FinalityTag::Latest);
        cfg.custody.vault = format!("{:#x}", self.vault);
        cfg.custody
    }

    /// Deploys a minter as deployed before the cap on released emissions, answering the scenario's MONKEY token and
    /// no emissions start, and checks that the custody quorum refuses to read its schedule, naming it.
    pub(super) async fn outdated_minter_refused(&self, custody: &CustodySection) {
        let token = self.view(self.minter, monkeyCall {}).await.abi_encode();
        let legacy =
            deploy(&self.provider, self.funder, "LegacyMinterStandIn.sol/LegacyMinterStandIn.json", &token).await;
        let refused = crate::custody::minter::read(custody, legacy).await.unwrap_err();
        assert_eq!(refused.downcast_ref::<MinterPredatesCap>(), Some(&MinterPredatesCap(legacy)), "{refused:#}");
    }

    /// Sequences one more command and waits for the checkpoint after it to post.
    pub(super) async fn later_checkpoint(&self) {
        self.submit(Command::Tick).await;
        self.checkpoint_posted().await;
    }

    /// Sequences commands until the vault posts a checkpoint past `after`, which the node withholds
    /// until it has read the installed signer.
    pub(super) async fn first_checkpoint_after(&self, after: u64) {
        crate::test_support::wait_for("the installed signer's first checkpoint to post", async {
            while self.view(self.vault, latestSeqCall {}).await <= after {
                self.submit(Command::Tick).await;
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await;
    }

    /// Fetches `account`'s entitlement proof from the API once the vault has posted its checkpoint,
    /// and has the relayer claim it; returns the MONKEY minted.
    pub(super) async fn claim(&self, account: AccountId) -> U256 {
        let proof = self.posted_proof(account).await;
        self.claim_proof(&proof).await
    }

    /// Has the relayer claim `proof`; returns the MONKEY minted.
    pub(super) async fn claim_proof(&self, proof: &EntitlementProof) -> U256 {
        let before = self.balance(proof.account).await;
        send(&self.provider, self.relayer, self.minter, claim_call(proof)).await;
        assert_eq!(self.balance(AccountId(self.relayer.0.0)).await, U256::ZERO, "the relayer receives nothing");
        self.balance(proof.account).await - before
    }

    /// The selector the minter reverts with when the relayer claims `account`'s current proof.
    pub(super) async fn refused_claim(&self, account: AccountId) -> [u8; 4] {
        let proof = self.posted_proof(account).await;
        self.refused_proof(&proof).await
    }

    /// The selector the minter reverts with, its own or the vault's, when the relayer claims `proof`.
    pub(super) async fn refused_proof(&self, proof: &EntitlementProof) -> [u8; 4] {
        let call = TransactionRequest::default().from(self.relayer).to(self.minter).input(claim_call(proof).into());
        let error = self.provider.request::<_, Bytes>("eth_call", (call, "latest")).await.unwrap_err();
        let data = error.as_error_resp().and_then(|payload| payload.as_revert_data()).expect("a revert");
        data[..4].try_into().unwrap()
    }

    /// `account`'s proof from the API against the root the vault holds, once the worker's next read
    /// of the vault has told the node it holds it and its challenge window has passed.
    pub(super) async fn posted_proof(&self, account: AccountId) -> EntitlementProof {
        self.checkpoint_posted().await;
        let proof = self.proof_at_latest(account).await;
        self.past_window(proof.seq).await;
        proof
    }

    /// Waits until the challenge window of the vault's checkpoint `seq` has passed.
    pub(super) async fn past_window(&self, seq: u64) {
        crate::test_support::past_window(&self.provider, AccountId(self.vault.into()), seq).await;
    }

    /// `account`'s proof at a checkpoint posted for it now, as soon as the node holds it, so inside the checkpoint's
    /// challenge window: an earlier checkpoint's may have passed.
    pub(super) async fn just_posted_proof(&self, account: AccountId) -> EntitlementProof {
        self.later_checkpoint().await;
        self.proof_at_latest(account).await
    }

    /// `account`'s proof from the API at the vault's latest checkpoint, once the node holds it, its answer naming when
    /// the checkpoint's window ends.
    async fn proof_at_latest(&self, account: AccountId) -> EntitlementProof {
        let latest = self.view(self.vault, latestSeqCall {}).await;
        let body = crate::test_support::wait_for("the node to read the vault's latest checkpoint", async {
            loop {
                let (status, body) = self.get(&format!("/v1/accounts/{account}/emissions")).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                if body["accepted_seq"] == json!(latest) {
                    return body;
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await;
        let answer = serde_json::from_value::<crate::sequencer::ClaimAnswer<EntitlementProof>>(body).unwrap();
        // The answer's own proof is the newest one past its window, which the vault pays now; the latest checkpoint's, when
        // it is newer, comes beside it, and is the one these scenarios claim once its window has passed.
        let (proof, ends) = match answer.later {
            Some(later) => (later.proof, later.payable_from),
            None => (answer.proof, answer.payable_from),
        };
        assert_eq!(proof.root, self.view(self.vault, latestRootCall {}).await, "the proof is for the posted root");
        let store = crate::checkpoints::store::address(AccountId(self.vault.into()));
        let payable_from = self.view(store, payableFromCall { seq: proof.seq }).await;
        assert_eq!(ends, Some(payable_from.to()), "the answer names when its window ends");
        proof
    }

    /// The guardian retires the signer.
    pub(super) async fn retire_signer(&self) {
        send(&self.provider, self.funder, self.vault, retireSignerCall {}.abi_encode()).await;
    }

    /// Waits for the API to say nothing of `account`'s is claimable, as the worker's next read of the
    /// vault tells it.
    pub(super) async fn claims_closed(&self, account: AccountId) {
        crate::test_support::wait_for("the node to read the vault's change of signer", async {
            loop {
                let (status, body) = self.get(&format!("/v1/accounts/{account}/emissions")).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                if body["claimable"] == json!(false) {
                    assert_eq!(body["accepted_seq"], json!(null));
                    return;
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await;
    }

    /// The timelock installs the node's own key in a new signer epoch.
    pub(super) async fn install_signer(&self) {
        let signer_pq = crate::test_support::pq_stack::key_id(self.key.pq_public_key());
        self.govern(self.vault, setSignerCall { signer: self.key.address().into(), signerPq: signer_pq }.abi_encode())
            .await;
    }

    /// The timelock calls `target` with `payload`, scheduled and executed past its one-second delay.
    pub(super) async fn govern(&self, target: Address, payload: Vec<u8>) {
        let schedule = scheduleCall {
            target,
            value: U256::ZERO,
            data: payload.clone().into(),
            predecessor: B256::ZERO,
            salt: B256::ZERO,
            delay: U256::from(1),
        };
        send(&self.provider, self.funder, self.governance, schedule.abi_encode()).await;
        let _: serde_json::Value = self.provider.request("evm_increaseTime", json!([2])).await.unwrap();
        let execute = executeCall {
            target,
            value: U256::ZERO,
            payload: payload.into(),
            predecessor: B256::ZERO,
            salt: B256::ZERO,
        };
        send(&self.provider, self.funder, self.governance, execute.abi_encode()).await;
    }
}

/// The minter call that claims `proof`.
fn claim_call(proof: &EntitlementProof) -> Vec<u8> {
    let siblings: Vec<B256> = proof.siblings.clone();
    claimEmissionsCall {
        account: proof.account.0.into(),
        entitled: U256::from(proof.entitled.0),
        checkpointSeq: proof.seq,
        siblings,
    }
    .abi_encode()
}
