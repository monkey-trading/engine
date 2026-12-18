//! The chain's view of the challenge window: the latest block's time, the checkpoint store's times of a checkpoint,
//! and the revert data a refused withdrawal names.

use alloy::primitives::Address;
use alloy::sol;
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::checkpoints::store::{self, payableFromCall, uncappedFromCall};
use crate::sequencer::withdrawal_scenario::rpc::Chain;
use crate::test_support::LOADED_WAIT;

// The errors the vault raises through its checkpoint store, as `contracts/src/Vault.sol` declares them.
sol! {
    error ChallengeWindowOpen(uint64 seq, uint256 payableFrom);
    error YoungCheckpointCapReached(uint64 seq, uint256 uncappedFrom);
}

impl Chain {
    /// The latest block's time, in Unix seconds.
    /// Error cases:
    /// - the read fails or the block has no time
    pub async fn latest_time(&self) -> anyhow::Result<u64> {
        let block: Value = self.request("eth_getBlockByNumber", json!(["latest", false])).await?;
        let time = block["timestamp"].as_str().context("the latest block's time")?.trim_start_matches("0x");
        Ok(u64::from_str_radix(time, 16)?)
    }

    /// The checkpoint store's times of checkpoint `seq`: when its challenge window ends and when it stops being
    /// young.
    /// Error cases:
    /// - a read fails, or the store holds no checkpoint at `seq`
    pub async fn checkpoint_times(&self, seq: u64) -> anyhow::Result<(u64, u64)> {
        let store: Address = store::address(AccountId(self.vault.into()));
        let payable_from: u64 = self.read(store, payableFromCall { seq }).await?.try_into()?;
        let uncapped_from: u64 = self.read(store, uncappedFromCall { seq }).await?.try_into()?;
        ensure!(payable_from != 0, "the checkpoint store holds no checkpoint at seq {seq}");
        Ok((payable_from, uncapped_from))
    }

    /// Waits until a block stamped at or past `time` is mined.
    /// Error cases:
    /// - a read fails, or no such block is mined past the deadline
    pub async fn wait_time(&self, time: u64) -> anyhow::Result<()> {
        timeout(LOADED_WAIT, async {
            while self.latest_time().await? < time {
                sleep(std::time::Duration::from_millis(200)).await;
            }
            anyhow::Ok(())
        })
        .await
        .with_context(|| format!("no block stamped at {time} was mined"))?
    }

    /// The latest mined block's number and time in Unix seconds.
    /// Error cases:
    /// - the read fails or the block has no number or time
    pub async fn latest_block(&self) -> anyhow::Result<(u64, u64)> {
        let block: Value = self.request("eth_getBlockByNumber", json!(["latest", false])).await?;
        let hex = |name: &str| {
            let text = block[name].as_str().with_context(|| format!("the latest block's {name}"))?;
            anyhow::Ok(u64::from_str_radix(text.trim_start_matches("0x"), 16)?)
        };
        Ok((hex("number")?, hex("timestamp")?))
    }

    /// The revert data of calling the vault with `input` from the payer as of mined block `block`, which Anvil runs
    /// at that block's own time: the answer holds whatever the runner's clock reads meanwhile, as a call at `latest`,
    /// which Anvil runs at the time of the call, does not.
    /// Error cases:
    /// - the call does not revert, or its error carries no data
    pub async fn revert_data_at(&self, input: Vec<u8>, block: u64) -> anyhow::Result<Vec<u8>> {
        let call = json!([
            { "from": self.payer, "to": self.vault, "data": format!("0x{}", hex::encode(input)) },
            format!("0x{block:x}")
        ]);
        let response: Value = self
            .client
            .post(&self.url)
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "eth_call", "params": call }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let data =
            response["error"]["data"].as_str().with_context(|| format!("the call did not revert: {response}"))?;
        Ok(hex::decode(data.trim_start_matches("0x"))?)
    }
}
