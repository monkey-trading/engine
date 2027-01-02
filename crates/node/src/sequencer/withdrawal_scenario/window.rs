//! The challenge window and the cap on payments against young checkpoints, on a vault with a short window, a cap
//! of a tenth of its USDC and checkpoints young for two minutes: a withdrawal refused inside its checkpoint's window and
//! paid once it has passed, and one past the cap refused until its checkpoint is no longer young and then paid, the
//! payouts read naming both times of each. For the first withdrawal, the test checks that those times are the
//! checkpoint store's times for the withdrawal's checkpoint.
//!
//! The test reads each rejection at a mined block whose timestamp it has checked:
//!
//! - The vault checks an authorization's issue time before it checks the challenge window. The first rejection's block
//!   therefore has a timestamp no earlier than the authorization's issue time. The block's timestamp is also before
//!   the end of the checkpoint's challenge window.
//! - The second rejection's block has a timestamp no earlier than the end of its checkpoint's challenge window. The
//!   block's timestamp is also before that checkpoint stops being young.

use alloy::primitives::{Address, U256};
use alloy::sol_types::{SolCall, SolError};
use anyhow::{Context, ensure};

use crate::sequencer::SignedWithdrawal;
use crate::sequencer::withdrawal_scenario::client::User;
use crate::sequencer::withdrawal_scenario::flows::{last_seq, pay};
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::{ChallengeWindowOpen, YoungCheckpointCapReached};
use crate::test_support::{DEV_STAMP_TOLERANCE, LOADED_WAIT};

/// The vault's challenge window: long enough that an authorization signed once its checkpoint is final arrives
/// inside it on a loaded runner too.
const WINDOW: u64 = 60;
/// The cap's share of the vault's USDC per rolling 24 hours, in basis points.
const CAP_BPS: u16 = 1_000;
/// How long after its posting a checkpoint is young: a minute past the window, which a refusal at the end of the window
/// has to fit in.
const YOUNG_FOR: u64 = 120;

/// Shows the window and the cap on a node and a vault of their own.
/// Error cases:
/// - any node or chain step, or an assertion, fails
pub(super) async fn window_and_cap() -> anyhow::Result<()> {
    let mut node = Node::start_with(
        "challenge-window",
        (DEV_STAMP_TOLERANCE, WINDOW, CAP_BPS, YOUNG_FOR, Address::ZERO, crate::test_support::MAX_INTERVAL),
        |_| Ok(()),
    )
    .await?;
    let trader = User::new(1)?;
    node.chain.deposit(trader.address(), 100, false).await?;
    node.client.declare(&trader).await?;
    node.client.wait_balance(&trader, "100").await?;
    node.client.wait_finalised(&trader).await?;
    node.wait_withdrawals_enabled(last_seq(&node.dir.join("log"))?).await?;
    let mut stream = node.client.stream().await?;

    // The least withdrawal, 10 of the vault's 100 USDC, within the cap of a tenth: refused inside the window, which
    // the payouts read names, and paid once it has passed.
    node.client.request_withdrawal(&node.client.withdrawal(&trader, "10").await?).await?;
    let first = stream.payout(trader.account, 10).await?;
    let (payable_from, uncapped_from) = named_times(&node, &trader, first.nonce).await?;
    let seq = checkpoint_seq(&first)?;
    ensure!(node.chain.checkpoint_times(seq).await? == (payable_from, uncapped_from), "the read names the store's");
    // The refusal is read as of a mined block stamped from the authorization's issue time, which the vault checks
    // first (`InvalidWithdrawalTime` before it), to the end of the window, so neither a runner's pace nor a block
    // that trails the node's clock decides which error the vault names.
    node.chain.wait_time(first.authorization.as_ref().context("a typed authorization")?.issued_at).await?;
    let (block, time) = node.chain.latest_block().await?;
    ensure!(
        time < payable_from,
        "the authorization arrived after its window ended: block {block} at {time}, window ends {payable_from}"
    );
    let open = ChallengeWindowOpen { seq, payableFrom: U256::from(payable_from) }.abi_encode();
    let refused = node.chain.revert_data_at(node.chain.claim(&first)?.abi_encode(), block).await?;
    ensure!(
        refused == open,
        "inside the window: reverted with 0x{}, expected 0x{}",
        hex::encode(&refused),
        hex::encode(&open)
    );
    node.chain.wait_time(payable_from).await?;
    pay(&node, &first).await?;
    println!("PASS: a withdrawal waits for its checkpoint's {WINDOW} s challenge window, then pays");

    // 15 more takes the payments against young checkpoints past a tenth of the vault's USDC now plus what they
    // took, 10: refused until its checkpoint is a day old, here two minutes, and then paid.
    node.client.request_withdrawal(&node.client.withdrawal(&trader, "15").await?).await?;
    let second = stream.payout(trader.account, 15).await?;
    let (payable_from, uncapped_from) = named_times(&node, &trader, second.nonce).await?;
    let seq = checkpoint_seq(&second)?;
    node.chain.wait_time(payable_from).await?;
    let (block, time) = node.chain.latest_block().await?;
    ensure!(
        time < uncapped_from,
        "the checkpoint stopped being young first: block {block} at {time}, young until {uncapped_from}"
    );
    let capped = YoungCheckpointCapReached { seq, uncappedFrom: U256::from(uncapped_from) }.abi_encode();
    let refused = node.chain.revert_data_at(node.chain.claim(&second)?.abi_encode(), block).await?;
    ensure!(
        refused == capped,
        "past the cap: reverted with 0x{}, expected 0x{}",
        hex::encode(&refused),
        hex::encode(&capped)
    );
    node.chain.wait_time(uncapped_from).await?;
    pay(&node, &second).await?;
    println!("PASS: a withdrawal past the cap on young checkpoints waits until its checkpoint is no longer young");
    node.stop().await
}

/// The checkpoint `signed` proves against.
/// Error cases:
/// - it carries no typed authorization
fn checkpoint_seq(signed: &SignedWithdrawal) -> anyhow::Result<u64> {
    Ok(signed.authorization.as_ref().context("a typed authorization")?.checkpoint_seq)
}

/// The times the payouts read names for `user`'s approval at `nonce` once the node has read them from the store:
/// when its checkpoint's window ends, and when the checkpoint is no longer young.
/// Error cases:
/// - the read never names both past its deadline
async fn named_times(node: &Node, user: &User, nonce: u64) -> anyhow::Result<(u64, u64)> {
    let path = format!("/v1/accounts/{}/payouts", user.account);
    let named = tokio::time::timeout(LOADED_WAIT, async {
        loop {
            if let Ok(read) = node.client.get(&path).await {
                let payout = read["payouts"].as_array().into_iter().flatten().find(|payout| payout["nonce"] == nonce);
                let time = |name: &str| payout.and_then(|payout| payout[name].as_u64());
                if let (Some(payable_from), Some(uncapped_from)) = (time("payable_from"), time("uncapped_from")) {
                    return (payable_from, uncapped_from);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await;
    named.with_context(|| format!("the payouts read never named the times of {} nonce {nonce}", user.account))
}
