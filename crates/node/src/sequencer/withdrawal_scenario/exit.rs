//! The exit against the last posted root on the actual vault: the API's proof checked as a wallet
//! checks it and matched against the log's, proofs built from the stopped node's public log alone,
//! the exit started once checkpoints stop, a claim registered and paid once, a deposit after the
//! root refunded, and the house remainder released through the timelock.

use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::event::Event;
use engine_core::merkle::ExitProof;
use engine_core::notes::NOTES_MARKET;
use engine_core::types::Side;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::exit::{ExitSubject, exit_bundle};
use crate::log::LogEntry;
use crate::sequencer::withdrawal_scenario::client::User;
use crate::sequencer::withdrawal_scenario::exit_wallet::{accepted_root, registered_claim, wallet_check};
use crate::sequencer::withdrawal_scenario::flows::{entries, last_seq};
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::{balanceOfCall, latestSeqCall};
use crate::test_support::{DEV_EXIT_SCHEDULE, DEV_STAMP_TOLERANCE, LOADED_WAIT, checkpoint_terms};

sol! {
    function exitStartedAt() external view returns (uint64);
    function exitSeq() external view returns (uint64);
    function latestPastWindow() external view returns (bool found, uint64 seq, bytes32 root, uint64 since);
    function exitClaims(address account) external view returns (uint256);
    function refundDeposit(uint256 id) external;
    function releaseHouseRemainder(address to) external;
    function schedule(address target, uint256 value, bytes data, bytes32 predecessor, bytes32 salt, uint256 delay) external;
    function execute(address target, uint256 value, bytes payload, bytes32 predecessor, bytes32 salt) external payable;
}

/// The house deposits 50 USDC and a trader 100, the trader buys BTC at 100, a holder puts 30 of its 40 USDC into
/// the senior notes and the mark moves to 150, and a checkpoint covering that mark reaches the vault before the node
/// stops. The trader's proof from the API, at a checkpoint the vault accepted, passes the verifier's reads a wallet
/// makes, previews its equity, and is the proof the public log gives at that seq. Another account then deposits 20,
/// which no posted root holds. With the proofs built from the log, the exit starts once the exit period passes; the
/// trader registers its equity at the root's mark, once, and the holder its cash and its notes, a position at entry 0
/// in their own market, at par; the late deposit is refunded to its payer, once; and after the claim window each is
/// paid its claim, once, and the timelock releases the rest, leaving the vault empty. Once registered, the wallet's
/// check of the trader's proof still previews the registered claim.
/// Error cases:
/// - any node, chain, proof or balance step differs from the above
pub(super) async fn exit_against_the_last_posted_root() -> anyhow::Result<()> {
    // The notes' coupon accrues at staking epochs' ends, so a subscription needs staking initialised: its first epoch
    // starts in 2100, which no scenario reaches, so nothing accrues or closes.
    let staking = |cfg: &mut Value| {
        cfg["genesis"]["staking"] = json!({
            "liquidity_floor": "1",
            "epoch_ms": 24 * 60 * 60 * 1000,
            "start_ms": 4_102_444_800_000_i64,
            "cooldown_ms": DEV_EXIT_SCHEDULE.1 * 1000,
        });
        Ok(())
    };
    let mut node = Node::start_with("exit-against-root", checkpoint_terms(DEV_STAMP_TOLERANCE), staking).await?;
    let trader = User::new(1)?;
    let late = User::new(2)?;
    let holder = User::new(3)?;
    node.chain.deposit(node.chain.funder, 50, true).await?;
    node.client.wait_house_cash("50").await?;
    node.chain.deposit(trader.address(), 100, false).await?;
    node.client.declare(&trader).await?;
    node.client.wait_balance(&trader, "100").await?;
    node.client.wait_mark(100).await?;
    let events = node.client.order(&trader, Side::Buy, "0.1").await?;
    ensure!(events.iter().any(|event| matches!(event, Event::Fill(_))), "the trader's buy did not fill: {events:?}");
    // A holder puts 30 of its 40 USDC into the senior notes, which `anvil.toml` opens at k = 3 over the house's
    // donated capital, once both deposits are final: a subscription takes withdrawable cash, and the capacity counts
    // final house capital alone.
    node.chain.deposit(holder.address(), 40, false).await?;
    node.client.declare(&holder).await?;
    node.client.wait_balance(&holder, "40").await?;
    node.client.wait_finalised(&holder).await?;
    node.client.wait_notes_available("30").await?;
    let events = node.client.subscribe_notes(&holder, "30").await?;
    ensure!(events.iter().any(|event| matches!(event, Event::NotesSubscribed(_))), "no subscription: {events:?}");
    node.services.set_price(150);
    node.client.wait_mark(150).await?;
    let marked = last_seq(&node.dir.join("log"))?;
    timeout(LOADED_WAIT, async {
        while node.chain.read(node.chain.vault, latestSeqCall {}).await? < marked {
            sleep(Duration::from_millis(200)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("a checkpoint covering the moved mark reaching the vault")??;
    let served = served_proof(&node, &trader).await?;
    let previewed = wallet_check(&node.chain, trader.account, &served).await?;
    let served_equity =
        served.account.as_ref().and_then(|held| held.equity()).context("the served account's equity")?;
    ensure!(
        previewed == U256::from(served_equity.raw().max(0) / 1_000),
        "the verifier previews {previewed} for the served proof, whose equity is {served_equity}"
    );
    node.stop().await?;
    // Draining may post one more checkpoint; the exit proves against whichever the vault holds last, which the
    // vault took with both halves under its signer pair.
    let posted = crate::sequencer::withdrawal_scenario::flows::hybrid_checkpoint(&node).await?.seq;
    node.chain.deposit(late.address(), 20, false).await?;

    let log = node.dir.join("log");
    let from_log = exit_bundle(&log, served.seq, ExitSubject::Account(trader.account))?;
    ensure!(from_log.account.as_ref() == Some(&served), "the API's proof is not the one the public log gives");
    let bundle = exit_bundle(&log, posted, ExitSubject::Account(trader.account))?;
    let proof = bundle.account.as_ref().context("the trader's exit proof")?;
    let account = proof.account.as_ref().context("the trader's account proof")?;
    ensure!(proof.terms.terms.deposit_cursor == 3, "the root holds the three deposits before it: {:?}", proof.terms);
    let equity = account.equity().context("a valued account")?;
    ensure!(equity > account.leaf.balance, "the open position's gain at the root's mark is part of the claim");
    let claim = U256::from(equity.raw() / 1_000);
    let calls: Vec<Vec<u8>> = bundle.calls.iter().map(|call| call.calldata.to_vec()).collect();
    let [start, register, claim_exit] = &calls[..] else { panic!("start, register, and claim: {:?}", bundle.calls) };

    node.chain.refuses(start.clone()).await?;
    warp(&node, DEV_EXIT_SCHEDULE.0).await?;
    // The exit takes the latest checkpoint whose challenge window has passed, the one the vault took last.
    let store = crate::checkpoints::store::address(engine_core::types::AccountId(node.chain.vault.into()));
    let past = node.chain.read(store, latestPastWindowCall {}).await?;
    ensure!(past.found && past.seq == posted, "the latest checkpoint past its window is {}, not {posted}", past.seq);
    node.chain.send(node.chain.payer, node.chain.vault, start.clone()).await?;
    ensure!(node.chain.read(node.chain.vault, exitStartedAtCall {}).await? != 0, "the exit did not start");
    ensure!(node.chain.read(node.chain.vault, exitSeqCall {}).await? == posted, "the exit froze another checkpoint");
    node.chain.send(node.chain.relayer, node.chain.vault, register.clone()).await?;
    let owner = trader.address();
    ensure!(
        node.chain.read(node.chain.vault, exitClaimsCall { account: owner }).await? == claim,
        "the registered claim is not the account's equity at the root's marks"
    );
    node.chain.duplicate_reverts(register.clone()).await?;
    let rechecked = wallet_check(&node.chain, trader.account, proof).await?;
    ensure!(rechecked == claim, "a wallet's check once registered previews {rechecked}, the vault registered {claim}");
    let counted = registered_claim(&node.chain, owner).await?;
    ensure!(counted == claim, "the verifier counts {counted} of the account's claim, the vault registered {claim}");
    // The holder's notes are a position at entry 0 in their own market, which the exit values with its cash.
    let held = exit_bundle(&log, posted, ExitSubject::Account(holder.account))?;
    let held_proof = held.account.as_ref().and_then(|proof| proof.account.as_ref()).context("the holder's proof")?;
    let notes = held_proof.positions.iter().find(|position| position.market == NOTES_MARKET);
    let subscribed: engine_core::Fixed = "30".parse()?;
    ensure!(notes.is_some_and(|notes| notes.position.qty == subscribed), "the holding's position: {held_proof:?}");
    ensure!(held_proof.equity() == Some("40".parse()?), "the holder's claim is its cash and its notes at par");
    let [_, register_held, claim_held] = &held.calls.iter().map(|call| call.calldata.to_vec()).collect::<Vec<_>>()[..]
    else {
        panic!("start, register, and claim: {:?}", held.calls)
    };
    node.chain.send(node.chain.relayer, node.chain.vault, register_held.clone()).await?;
    let holder_claim = node.chain.read(node.chain.vault, exitClaimsCall { account: holder.address() }).await?;
    ensure!(holder_claim == U256::from(40_000_000), "the holder registered {holder_claim}, not its 40 USDC");
    let refund = refundDepositCall { id: U256::from(3) }.abi_encode();
    node.chain.send(node.chain.relayer, node.chain.vault, refund.clone()).await?;
    ensure!(balance(&node, late.address()).await? == U256::from(20_000_000), "the late deposit was not refunded");
    node.chain.duplicate_reverts(refund).await?;
    node.chain.refuses(claim_exit.clone()).await?;

    warp(&node, DEV_EXIT_SCHEDULE.1).await?;
    node.chain.send(node.chain.relayer, node.chain.vault, claim_exit.clone()).await?;
    ensure!(balance(&node, owner).await? == claim, "the exit did not pay the proven balance");
    node.chain.duplicate_reverts(claim_exit.clone()).await?;
    node.chain.send(node.chain.relayer, node.chain.vault, claim_held.clone()).await?;
    let paid = balance(&node, holder.address()).await?;
    ensure!(paid == U256::from(40_000_000), "the exit paid the holder {paid}, not its cash and its notes");
    let treasury = Address::repeat_byte(0x7e);
    release(&node, treasury).await?;
    ensure!(
        balance(&node, treasury).await? == U256::from(150_000_000) - claim,
        "the remainder is not the house's capital and the trader's losses"
    );
    ensure!(balance(&node, node.chain.vault).await? == U256::ZERO, "the exit left collateral behind");
    ensure!(
        entries(&log)?.iter().any(|entry| matches!(entry, LogEntry::Checkpoint(cp) if cp.seq == posted)),
        "the exit root is not a checkpoint of the public log"
    );
    println!(
        "PASS: exit from the public log: equity {} at the root's mark paid once, a senior notes holding paid with its \
         cash, a deposit after the root refunded once, and the remainder released through the timelock",
        equity
    );
    Ok(())
}

/// The trader's exit proof as the API serves it, once the vault has accepted the checkpoint it is
/// at: the API answers at the exit's checkpoint, which the vault holds, or before the exit is known at the node's newest, which may still be on its way to the vault.
/// Error cases:
/// - no answer the vault has accepted arrives in time, or one does not decode
pub(super) async fn served_proof(node: &Node, trader: &User) -> anyhow::Result<ExitProof> {
    let path = format!("/v1/accounts/{}/exit", trader.address());
    timeout(LOADED_WAIT, async {
        loop {
            let proof: ExitProof = serde_json::from_value(node.client.get(&path).await?)?;
            if accepted_root(&node.chain, proof.seq).await? != B256::ZERO {
                return anyhow::Ok(proof);
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("an exit proof from the API at a checkpoint the vault accepted")?
}

/// Moves the chain's clock on by `seconds` and mines a block at it.
/// Error cases:
/// - the local RPC refuses either call
async fn warp(node: &Node, seconds: u64) -> anyhow::Result<()> {
    let _: Value = node.chain.request("evm_increaseTime", json!([seconds])).await?;
    let _: Value = node.chain.request("evm_mine", json!([])).await?;
    Ok(())
}

/// Releases the house remainder to `to` through the timelock: scheduled by its proposer, then
/// executed once its one-second delay has passed.
/// Error cases:
/// - scheduling or execution fails
async fn release(node: &Node, to: Address) -> anyhow::Result<()> {
    let data = releaseHouseRemainderCall { to }.abi_encode();
    let vault = node.chain.vault;
    let scheduled = scheduleCall {
        target: vault,
        value: U256::ZERO,
        data: data.clone().into(),
        predecessor: B256::ZERO,
        salt: B256::ZERO,
        delay: U256::from(1),
    };
    node.chain.send(node.chain.deployer, node.chain.timelock, scheduled.abi_encode()).await?;
    warp(node, 2).await?;
    let executed = executeCall {
        target: vault,
        value: U256::ZERO,
        payload: data.into(),
        predecessor: B256::ZERO,
        salt: B256::ZERO,
    };
    node.chain.send(node.chain.relayer, node.chain.timelock, executed.abi_encode()).await?;
    Ok(())
}

/// `owner`'s USDC balance.
/// Error cases:
/// - the read fails
async fn balance(node: &Node, owner: Address) -> anyhow::Result<U256> {
    node.chain.read(node.chain.token, balanceOfCall { owner }).await
}
