//! On-chain steps of the staking scenario: claiming MONKEY entitlements and USDC distributions
//! against posted checkpoint roots, mirroring staking events into the engine, and reading balances
//! back.

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::rpc::types::{Log, TransactionReceipt, TransactionRequest};
use alloy::sol_types::SolCall;
use engine_core::Fixed;
use engine_core::command::Command;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::merkle::{DistributionProof, EntitlementProof};
use engine_core::staking::UsdcUnits;
use engine_core::types::AccountId;

use super::{balanceOfCall, latestRootCall, latestSeqCall};
use crate::checkpoints::scenario::transact;
use crate::checkpoints::staking_scenario::{claimDistributionCall, claimEmissionsCall};
use crate::checkpoints::store::payableFromCall;
use crate::clock::Clock;

use super::Scenario;

impl Scenario {
    /// Fetches `account`'s entitlement proof from the API once the vault has posted its checkpoint,
    /// and has the relayer claim it; returns the MONKEY minted.
    pub(super) async fn claim_emissions(&self, account: AccountId) -> U256 {
        self.checkpoint_posted().await;
        let body = self.answer_at_latest(&format!("/v1/accounts/{account}/emissions")).await;
        let proof = serde_json::from_value::<crate::sequencer::ClaimAnswer<EntitlementProof>>(body).unwrap().proof;
        assert_eq!(proof.root, self.view(self.vault, latestRootCall {}).await, "the proof is for the posted root");
        self.past_window(proof.seq).await;
        let before = self.monkey_balance(account).await;
        self.send_tx(self.relayer, self.minter, emissions_call(&proof)).await;
        self.monkey_balance(account).await - before
    }

    /// The claim answer at `path` once the node has read the vault's latest checkpoint, which the
    /// worker reports after the post is mined.
    async fn answer_at_latest(&self, path: &str) -> serde_json::Value {
        let latest = self.view(self.vault, latestSeqCall {}).await;
        crate::test_support::wait_for("the node to read the vault's latest checkpoint", async {
            loop {
                let (status, body) = self.get(path).await;
                assert_eq!(status, hyper::StatusCode::OK, "{body}");
                if body["accepted_seq"] == serde_json::json!(latest) {
                    return body;
                }
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
        })
        .await
    }

    /// Sequences one more command and waits for the checkpoint after it to post.
    pub(super) async fn later_checkpoint(&self) {
        self.submit(Command::Tick).await;
        self.checkpoint_posted().await;
    }

    /// Has the relayer claim `proof`; returns the USDC paid.
    pub(super) async fn claim_distribution_proof(&self, proof: &DistributionProof) -> U256 {
        let before = self.usdc_balance(proof.account.0.into()).await;
        self.send_tx(self.relayer, self.vault, distribution_call(proof)).await;
        assert_eq!(self.usdc_balance(self.relayer).await, U256::ZERO, "the relayer receives nothing");
        self.usdc_balance(proof.account.0.into()).await - before
    }

    /// The selector the vault reverts with when the relayer claims `account`'s current proof.
    pub(super) async fn refused_distribution_claim(&self, account: AccountId) -> [u8; 4] {
        let proof = self.posted_distribution_proof(account).await;
        self.refused_distribution_proof(&proof).await
    }

    /// The selector the vault reverts with when the relayer claims `proof`.
    pub(super) async fn refused_distribution_proof(&self, proof: &DistributionProof) -> [u8; 4] {
        let call =
            TransactionRequest::default().from(self.relayer).to(self.vault).input(distribution_call(proof).into());
        let error = self.provider.request::<_, Bytes>("eth_call", (call, "latest")).await.unwrap_err();
        let data = error.as_error_resp().and_then(|payload| payload.as_revert_data()).expect("a revert");
        data[..4].try_into().unwrap()
    }

    /// `account`'s distribution proof from the API against the root the vault holds, once the
    /// worker's next read of the vault has told the node it holds it and its challenge window has passed.
    pub(super) async fn posted_distribution_proof(&self, account: AccountId) -> DistributionProof {
        self.checkpoint_posted().await;
        let proof = self.distribution_proof_at_latest(account).await;
        self.past_window(proof.seq).await;
        proof
    }

    /// `account`'s distribution proof at a checkpoint posted for it now, as soon as the node holds it, so inside the
    /// checkpoint's challenge window: an earlier checkpoint's may have passed.
    pub(super) async fn just_posted_distribution_proof(&self, account: AccountId) -> DistributionProof {
        self.later_checkpoint().await;
        self.distribution_proof_at_latest(account).await
    }

    /// `account`'s distribution proof from the API at the vault's latest checkpoint, once the node holds it, its answer
    /// naming when the checkpoint's window ends.
    async fn distribution_proof_at_latest(&self, account: AccountId) -> DistributionProof {
        let body = self.answer_at_latest(&format!("/v1/accounts/{account}/distributions")).await;
        let answer = serde_json::from_value::<crate::sequencer::ClaimAnswer<DistributionProof>>(body).unwrap();
        // The answer's own proof is the newest one past its window, which the vault pays now; the latest checkpoint's, when
        // it is newer, comes beside it, and is the one these scenarios claim once its window has passed.
        let (proof, ends) = match answer.later {
            Some(later) => (later.proof, later.payable_from),
            None => (answer.proof, answer.payable_from),
        };
        assert_eq!(proof.root, self.view(self.vault, latestRootCall {}).await, "the proof is for the posted root");
        let payable_from = self
            .view(crate::checkpoints::store::address(AccountId(self.vault.into())), payableFromCall { seq: proof.seq });
        assert_eq!(ends, Some(payable_from.await.to()), "the answer names when its window ends");
        proof
    }

    /// Waits until the challenge window of the vault's checkpoint `seq` has passed.
    pub(super) async fn past_window(&self, seq: u64) {
        crate::test_support::past_window(&self.provider, AccountId(self.vault.into()), seq).await;
    }

    /// Mirrors a stake transaction's `Staked` event into the engine under its chain reference.
    pub(super) async fn mirror_stake(&self, receipt: TransactionReceipt, account: AccountId, amount: TokenUnits) {
        let (chain_ref, block) = self.chain_ref(&receipt).await;
        let input = Some(self.staking_input(block).await);
        let events = self.submit(Command::Stake { account, amount, block, chain_ref, input }).await;
        assert!(matches!(events[..], [Event::Staked { .. }]), "{events:?}");
    }

    /// Completes the staking mirror's scan through Anvil's latest block, stamped with its time, as the
    /// custody watcher does for a finalised range: from `V75` an epoch closes only once that time has
    /// passed its end. Anvil's clock follows the scenario's (`advance_to`), so a scan after the clock
    /// passes an epoch's end passes it too; and as from `V121` a scan's block time is not after its
    /// command's stamp, the scenario's clock first moves to a block Anvil stamped ahead of it.
    pub(super) async fn mirror_progress(&self) {
        self.scan_to_latest(true).await;
    }

    /// As `mirror_progress`, once the chain's clock has passed the checkpoint store's tolerance of the node's stamps:
    /// the scenario's clock moves without waiting for the node's checkpoints to post, which the store would refuse.
    pub(super) async fn mirror_progress_unposted(&self) {
        self.scan_to_latest(false).await;
    }

    /// Completes the scan through Anvil's latest block, first waiting for the node's checkpoints to post when `post`.
    async fn scan_to_latest(&self, post: bool) {
        let block: serde_json::Value =
            self.provider.request("eth_getBlockByNumber", ("latest", false)).await.expect("the latest block");
        let field = |name: &str| block[name].as_str().unwrap_or_else(|| panic!("the block's {name}")).to_owned();
        let number = u64::from_str_radix(field("number").trim_start_matches("0x"), 16).expect("a block number");
        let time = u64::from_str_radix(field("timestamp").trim_start_matches("0x"), 16).expect("a block time");
        let block_ms = i64::try_from(time).expect("a block time in range") * 1_000;
        if block_ms > self.clock.now_ms() {
            if post {
                self.advance_to(block_ms).await;
            } else {
                self.move_clock(block_ms).await;
            }
        }
        let progress = Command::StakingProgress {
            block: number,
            block_hash: field("hash").parse::<B256>().expect("a block hash"),
            block_time: Some(i64::try_from(time).expect("a block time in range") * 1_000),
            named_turn: None,
        };
        let events = self.submit(progress).await;
        assert!(!events.iter().any(|e| matches!(e, Event::AdminRejected { .. })), "{events:?}");
    }

    /// Mirrors an unstake transaction's `UnstakeCompleted` event into the engine under its chain
    /// reference.
    pub(super) async fn mirror_unstake(&self, receipt: TransactionReceipt, account: AccountId, amount: TokenUnits) {
        let (chain_ref, block) = self.chain_ref(&receipt).await;
        let input = Some(self.staking_input(block).await);
        let events = self.submit(Command::Unstake { account, amount, block, chain_ref, input }).await;
        assert!(matches!(events[..], [Event::Unstaked { .. }]), "{events:?}");
    }

    /// The engine's chain reference for the staking transaction's single event log, and the block
    /// it finalised in.
    async fn chain_ref(&self, receipt: &TransactionReceipt) -> (String, u64) {
        let log = self.event_log(receipt);
        (
            format!("{}:{}", receipt.transaction_hash, log.log_index.expect("a mined log has an index")),
            receipt.block_number.expect("a mined receipt has a block"),
        )
    }

    /// The single log a staking transaction emits, from the staking contract.
    fn event_log<'a>(&self, receipt: &'a TransactionReceipt) -> &'a Log {
        let logs: Vec<_> = receipt.logs().iter().filter(|log| log.address() == self.staking).collect();
        assert_eq!(logs.len(), 1, "a staking transaction emits exactly one event");
        logs[0]
    }

    /// Sends a transaction from a local Anvil account and returns its receipt.
    pub(super) async fn transact(&self, from: Address, to: Address, input: Vec<u8>) -> TransactionReceipt {
        transact(&self.provider, TransactionRequest::default().from(from).to(to).input(input.into())).await
    }

    /// Sends a transaction from a local Anvil account, asserting it succeeds.
    pub(super) async fn send_tx(&self, from: Address, to: Address, input: Vec<u8>) {
        let receipt = self.transact(from, to, input).await;
        assert!(receipt.status(), "transaction reverted");
    }

    /// One Anvil control RPC, asserted to succeed.
    pub(super) async fn local_rpc(&self, method: &str, params: serde_json::Value) {
        let response: serde_json::Value = reqwest::Client::new()
            .post(&self.url)
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(response.get("error").is_none(), "{response}");
    }

    /// The engine's staking state.
    pub(super) async fn staking_state(&self) -> Option<engine_core::staking::Staking> {
        self.query(|e| e.staking().cloned()).await
    }

    /// Every staked balance, as the replayed engine must also hold it.
    pub(super) async fn staked_balances(&self) -> std::collections::BTreeMap<AccountId, TokenUnits> {
        self.query(|e| e.staked_balances().clone()).await
    }

    /// `account`'s staked MONKEY.
    pub(super) async fn staked(&self, account: AccountId) -> TokenUnits {
        self.query(move |e| e.staked(account)).await
    }

    /// `account`'s cumulative USDC distribution.
    pub(super) async fn distribution(&self, account: AccountId) -> UsdcUnits {
        self.query(move |e| e.distribution(account)).await
    }

    /// House NAV now.
    pub(super) async fn house_nav(&self) -> Fixed {
        self.query(|e| e.house_nav()).await
    }

    /// Cumulative custody liabilities the vault must hold, in USDC base units: genesis house
    /// capital plus the dev deposits credited so far.
    pub(super) fn liabilities(&self) -> U256 {
        U256::from(((self.genesis.house_capital + self.deposits).raw() / 1_000) as u64)
    }

    /// `account`'s MONKEY balance.
    pub(super) async fn monkey_balance(&self, account: AccountId) -> U256 {
        self.view(self.monkey, balanceOfCall { account: account.0.into() }).await
    }

    /// `account`'s USDC balance.
    pub(super) async fn usdc_balance(&self, account: Address) -> U256 {
        self.view(self.usdc, balanceOfCall { account }).await
    }

    /// Calls a view function at `to`.
    pub(super) async fn view<C: SolCall>(&self, to: Address, call: C) -> C::Return {
        let request = TransactionRequest::default().to(to).input(call.abi_encode().into());
        let out: Bytes = self.provider.request("eth_call", (request, "latest")).await.unwrap();
        C::abi_decode_returns(&out).unwrap()
    }
}

/// The minter call that claims `proof`.
fn emissions_call(proof: &EntitlementProof) -> Vec<u8> {
    let siblings: Vec<B256> = proof.siblings.clone();
    claimEmissionsCall {
        account: proof.account.0.into(),
        entitled: U256::from(proof.entitled.0),
        checkpointSeq: proof.seq,
        siblings,
    }
    .abi_encode()
}

/// The vault call that claims `proof`.
fn distribution_call(proof: &DistributionProof) -> Vec<u8> {
    let siblings: Vec<B256> = proof.siblings.clone();
    claimDistributionCall {
        account: proof.account.0.into(),
        entitled: U256::from(proof.entitled.0),
        checkpointSeq: proof.seq,
        siblings,
    }
    .abi_encode()
}
