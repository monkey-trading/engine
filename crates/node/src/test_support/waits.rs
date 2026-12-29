//! Waits a test bounds: a dropped read's blocking work, work on a loaded runner, and trusted time kept fresh; and a
//! local chain's vault timings and clock, which the checkpoint store holds each checkpoint's stamp to.

use std::time::Duration;

use alloy::primitives::Address;
use alloy::rpc::client::RpcClient;
use alloy::sol_types::SolCall;
use engine_core::types::{AccountId, Millis};
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::timeout;

use crate::checkpoints::store::{address, payableFromCall};
use crate::sequencer::Request;
use crate::test_support::trusted_now;

/// Polls `read` once, so that it takes one of `permits` and starts blocking work that cannot finish
/// yet, then drops it: the blocking work must keep the permit until `release` lets it end. It
/// releases before asserting, so a failure never leaves the work blocked.
pub async fn assert_a_dropped_read_keeps_its_permit(permits: &Semaphore, read: impl Future, release: impl FnOnce()) {
    let free = permits.available_permits();
    let mut read = Box::pin(read);
    let waiting = (&mut read).now_or_never().is_none();
    drop(read);
    let held = free - permits.available_permits();
    release();
    assert!(waiting, "the read waits on its blocking work");
    assert_eq!(held, 1, "the blocking work still holds the permit");
    let every = u32::try_from(free).expect("few permits");
    let back = timeout(Duration::from_secs(10), permits.acquire_many(every)).await;
    drop(back.expect("the permit comes back once the work ends").expect("the semaphore is open"));
}

/// How long a test waits for work that finishes in seconds on an idle machine. A wait ends the
/// moment its condition holds, so the ceiling only bounds a hang on a loaded runner.
pub const LOADED_WAIT: Duration = Duration::from_secs(180);
/// The vault's exit period, claim window and deposit staleness, in seconds, for local scenarios
/// that do not exercise the exit: thirty days each, longer than any of them waits.
pub const DEV_EXIT_SCHEDULE: (u64, u64, u64) = (2_592_000, 2_592_000, 2_592_000);
/// The dispute contracts a scenario vault that strikes nothing names: none.
pub const NO_DISPUTES: Vec<Address> = Vec::new();
/// The stamp tolerance of the checkpoint terms the vault's store takes: the seconds a checkpoint's stamp may lie
/// from the block's time, fifteen minutes, as at launch.
pub const DEV_STAMP_TOLERANCE: u64 = 900;
/// The checkpoint store's longest stamp tolerance, thirty days, for scenarios that move their chain and their nodes'
/// clocks apart by days to reach elections, turns, votes and timelocks, as no live chain and trusted time do: their
/// store takes a stamp that far from block time, as theirs is not the bound they test.
pub const WARPED_STAMP_TOLERANCE: u64 = 30 * 86_400;

/// The vault's second-to-last constructor argument, its checkpoint store's terms, in `CheckpointStore.Terms`'s order:
/// the stamp tolerance and the challenge window in seconds, the cap's share of the vault's USDC in basis points, the
/// age a checkpoint stops being young in seconds, the vault's holds, zero for none, and the most commands a checkpoint
/// covers.
pub type CheckpointTerms = (u64, u64, u16, u64, Address, u64);

/// The interval cap production's checkpoint store takes: 16^5 commands.
pub const MAX_INTERVAL: u64 = 1 << 20;

/// The checkpoint store's terms for local scenarios that do not exercise the window or the cap, with a stamp
/// tolerance of `tolerance` seconds: a challenge window of a second, the least the store takes, so a payment pays
/// from the next block, and a cap of the whole vault, which binds no payment it can cover, on payments against
/// checkpoints younger than a day, no holds, and production's interval cap.
pub const fn checkpoint_terms(tolerance: u64) -> CheckpointTerms {
    (tolerance, 1, 10_000, 86_400, Address::ZERO, MAX_INTERVAL)
}

/// The challenge window of the claim scenarios' vaults, ten seconds: a claim checked as the trading server first
/// reads the checkpoint the vault just posted is inside it, and `past_window` waits it out.
pub const CLAIM_SCENARIO_WINDOW: u64 = 10;

/// Moves the Anvil chain at `chain` forward to `ms`, a scenario's sequenced time, rounded up to a whole second, and
/// mines a block there, after which Anvil's blocks carry times from there on, as a live chain's follow the trusted
/// time a node stamps by, so the checkpoint store takes the node's checkpoints. A chain already past it stays as it
/// is: block times only rise.
pub async fn follow_clock(chain: &RpcClient, ms: Millis) {
    let latest: Value = chain.request("eth_getBlockByNumber", ("latest", false)).await.unwrap();
    let time = latest["timestamp"].as_str().expect("the latest block's time").trim_start_matches("0x");
    let time = u64::from_str_radix(time, 16).expect("a block time");
    let at = u64::try_from(ms).expect("a time after the Unix epoch").div_ceil(1000);
    if at > time {
        let _: Value = chain.request("evm_setNextBlockTimestamp", json!([at])).await.unwrap();
        let _: Value = chain.request("evm_mine", json!([])).await.unwrap();
    }
}

/// Mines empty blocks on the Anvil chain at `chain`, a moment apart, until the latest is stamped at or past the end of
/// the challenge window of the checkpoint the vault at `vault` holds at `seq`, so a withdrawal or claim proven against
/// it pays from the next block on.
pub async fn past_window(chain: &RpcClient, vault: AccountId, seq: u64) {
    let data = format!("0x{}", hex::encode(payableFromCall { seq }.abi_encode()));
    let answer: String =
        chain.request("eth_call", json!([{ "to": address(vault), "data": data }, "latest"])).await.unwrap();
    let answer = hex::decode(answer.trim_start_matches("0x")).expect("a hex answer");
    let payable_from: u64 = payableFromCall::abi_decode_returns(&answer).expect("a time").to();
    assert!(payable_from != 0, "the vault holds no checkpoint at seq {seq}");
    wait_for("the checkpoint's challenge window to pass", async {
        loop {
            let latest: Value = chain.request("eth_getBlockByNumber", ("latest", false)).await.unwrap();
            let time = latest["timestamp"].as_str().expect("the latest block's time").trim_start_matches("0x");
            if u64::from_str_radix(time, 16).expect("a block time") >= payable_from {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _: Value = chain.request("evm_mine", json!([])).await.unwrap();
        }
    })
    .await;
}

/// Awaits `condition` for up to `LOADED_WAIT`, panicking with `what` it waited for on a miss.
pub async fn wait_for<T>(what: &str, condition: impl Future<Output = T>) -> T {
    timeout(LOADED_WAIT, condition).await.unwrap_or_else(|_| panic!("gave up after {LOADED_WAIT:?} waiting for {what}"))
}

/// Hands the sequencer a fresh system-clock time sample every second until it stops, so a test that
/// outlasts the sequencer's no-sample grace on a loaded machine is not refused its stamps. It holds
/// only a weak sender, so it never keeps the sequencer's queue open.
pub async fn keep_time_fresh(tx: mpsc::WeakSender<Request>) {
    let mut every = tokio::time::interval(Duration::from_secs(1));
    loop {
        every.tick().await;
        let Some(tx) = tx.upgrade() else { return };
        if tx.send(Request::TimeSample(trusted_now())).await.is_err() {
            return;
        }
    }
}
