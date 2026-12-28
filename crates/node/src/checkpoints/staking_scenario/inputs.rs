//! The scenario's log counts its inputs (`engine_core::inputs`). The node's `InitInputCounters` starts the vault's
//! deposit counter and the staking contract's counter at zero, before either contract has emitted an event the log
//! mirrors. Each receipt and each staking event the scenario mirrors then carries its block's time and its place in
//! its contract's count, built as the custody watcher builds them (`custody::evm::lifecycle::receipt` and
//! `custody::staking::count`), so every counter moves with the contract it counts.

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, MirroredInput};
use engine_core::protocol::ProtocolVersion;
use serde_json::Value;

use super::Scenario;

sol! {
    function inputCount() external view returns (uint256);
    function inputHashAt(uint256 n) external view returns (bytes32);
    function depositInputs() external view returns (address);
}

impl Scenario {
    /// Sequences the node's `InitInputCounters` on the fresh log: the vault's deposit counter and the staking
    /// contract's, each read at the latest block before the scan's first window, as the custody watcher reads them,
    /// every count zero.
    pub(super) async fn init_input_counters(&self) {
        // The log activates the latest version at the stamp of its first command after the start.
        self.submit(Command::Tick).await;
        assert_eq!(self.query(|engine| engine.protocol_version()).await, ProtocolVersion::LATEST);
        let (block, block_hash) = self.latest_block().await;
        let deposits = self.deposit_inputs().await;
        let counters = InputCounters {
            vault: Some(self.counter_at(deposits, block).await),
            staking: Some(self.counter_at(self.staking, block).await),
            ..InputCounters::default()
        };
        let zero = InputCounters {
            vault: Some(InputCounter::default()),
            staking: Some(InputCounter::default()),
            ..InputCounters::default()
        };
        assert_eq!(counters, zero, "neither contract has emitted an event the log mirrors");
        let init = InputCountersInit { block, block_hash, counters };
        let events = self.submit(Command::Admin(AdminCommand::InitInputCounters(init))).await;
        assert_eq!(events, [Event::AdminApplied]);
    }

    /// The input a staking event in `block` names, as the custody watcher numbers it: the next in the staking
    /// contract's count, which the contract counts by the end of the event's block, and the block's time.
    pub(super) async fn staking_input(&self, block: u64) -> MirroredInput {
        let counted = self.query(|engine| engine.input_counters().and_then(|counters| counters.staking)).await;
        let index = counted.expect("the log counts the staking contract").count + 1;
        let count = self.view_at(self.staking, inputCountCall {}, block).await;
        assert_eq!(count, U256::from(index), "the staking contract counts the event next, by its block");
        MirroredInput { index, time: self.block_time(block).await }
    }

    /// Asserts the log counts the vault's deposits and the staking contract's events, each to the count and running
    /// hash its contract holds at the frontier the log consumed it to: the vault's at the finalised custody frontier's
    /// block, the staking contract's at the completed scan frontier's. Returns the two counts.
    pub(super) async fn assert_counted(&self) -> (u64, u64) {
        let (counters, custody, scanned) = self
            .query(|engine| {
                let scanned = engine.staking().and_then(|staking| staking.completed_through);
                (engine.input_counters().cloned(), engine.custody_checkpoint(), scanned)
            })
            .await;
        let counters = counters.expect("the log counts its inputs");
        let custody = custody.expect("the custody frontier is finalised").block;
        let scanned = scanned.expect("the scan has completed a frontier").block;
        let deposits = self.deposit_inputs().await;
        let mut counts = Vec::new();
        for (name, counter, contract, block) in
            [("vault", counters.vault, deposits, custody), ("staking", counters.staking, self.staking, scanned)]
        {
            let counter = counter.unwrap_or_else(|| panic!("the log counts the {name}"));
            assert_eq!(self.counter_at(contract, block).await, counter, "the {name}'s counter at block {block}");
            counts.push(counter.count);
        }
        (counts[0], counts[1])
    }

    /// The timestamp, in seconds, of block `number`.
    pub(super) async fn block_time(&self, number: u64) -> u64 {
        let block = self.block(&format!("{number:#x}")).await;
        u64::from_str_radix(block["timestamp"].as_str().expect("a block time").trim_start_matches("0x"), 16)
            .expect("a block time")
    }

    /// `contract`'s count and its running hash after them, read at block `number`.
    async fn counter_at(&self, contract: Address, number: u64) -> InputCounter {
        let count: u64 = self.view_at(contract, inputCountCall {}, number).await.to();
        let hash = self.view_at(contract, inputHashAtCall { n: U256::from(count) }, number).await;
        InputCounter { count, hash }
    }

    /// The vault's deposit counter.
    async fn deposit_inputs(&self) -> Address {
        self.view(self.vault, depositInputsCall {}).await
    }

    /// The latest block's number and hash.
    async fn latest_block(&self) -> (u64, B256) {
        let block = self.block("latest").await;
        let number = block["number"].as_str().expect("a block number").trim_start_matches("0x");
        let hash = block["hash"].as_str().expect("a block hash").parse().expect("a block hash");
        (u64::from_str_radix(number, 16).expect("a block number"), hash)
    }

    /// The block `tag` names.
    async fn block(&self, tag: &str) -> Value {
        self.provider.request("eth_getBlockByNumber", (tag, false)).await.expect("the block")
    }

    /// Calls a view function at `to` in block `number`.
    async fn view_at<C: SolCall>(&self, to: Address, call: C, number: u64) -> C::Return {
        let request = TransactionRequest::default().to(to).input(call.abi_encode().into());
        let out: Bytes = self.provider.request("eth_call", (request, format!("{number:#x}"))).await.unwrap();
        C::abi_decode_returns(&out).unwrap()
    }
}
