//! A checkpoint chain that lacks an interval's link, end to end. The node runs on a vault whose checkpoint store's cap
//! is a couple of hundred commands. Its relayer cannot pay while a withdrawal is approved, so nothing it signs posts.
//! The node then stops between the command that closes an interval and the checkpoint entry there. The restart
//! withholds every checkpoint, as its wait for its first reconciliation does, until its log is past the interval's end,
//! so the next passes the cap. The node rebuilds the link from its log, logs it and posts it, the withdrawal pays, and
//! the log replays.

use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::checkpoints::store;
use crate::log::LogEntry;
use crate::sequencer::withdrawal_scenario::client::User;
use crate::sequencer::withdrawal_scenario::flows::{entries, last_seq, pay, replay};
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::hasCheckpointAtCall;
use crate::sequencer::withdrawal_scenario::stamps::wait_posted;
use crate::test_support::LOADED_WAIT;

/// The checkpoint store's interval cap: a couple of hundred commands, so the node closes an interval within seconds.
/// Its first checkpoint, where the day's snapshot stands, is then final some times over before the cap after it, so no
/// fallback checkpoint names the log's start as its parent, which a start from that snapshot cannot follow.
const CAP: u64 = 200;

/// Runs the leg on a node of its own.
/// Error cases:
/// - the node does not stop at an interval's end, its log then holds a checkpoint there, it rebuilds no link or logs
///   none, the vault does not take the link, the withdrawal does not pay, or the log does not replay
pub(super) async fn a_missing_link_is_rebuilt() -> anyhow::Result<()> {
    let (tolerance, window, cap, young, holds, _) =
        crate::test_support::checkpoint_terms(crate::test_support::DEV_STAMP_TOLERANCE);
    // With daily snapshots, as a release runs, so the rebuild starts from the day's first checkpoint's snapshot.
    let snapshots = |cfg: &mut Value| {
        let dir = cfg["node"]["log_dir"].as_str().map(std::path::Path::new).and_then(std::path::Path::parent);
        let dir = dir.context("the node's dir")?.join("daily-snapshots");
        cfg["daily_snapshots"] = json!({ "dir": dir.to_string_lossy() });
        Ok(())
    };
    let terms = (tolerance, window, cap, young, holds, CAP);
    let mut node = Node::start_with("interval-links", terms, snapshots).await?;
    let trader = User::new(1)?;
    node.chain.deposit(trader.address(), 100, false).await?;
    node.client.declare(&trader).await?;
    node.client.wait_balance(&trader, "100").await?;
    node.client.wait_finalised(&trader).await?;
    node.wait_withdrawals_enabled(last_seq(&node.dir.join("log"))?).await?;

    // From here nothing the node signs posts, and the withdrawal waits for a checkpoint.
    let relayer = node.chain.relayer;
    let funded: Value = node.chain.request("eth_getBalance", json!([relayer, "latest"])).await?;
    let _: Value = node.chain.request("anvil_setBalance", json!([relayer, "0x0"])).await?;
    let request = node.client.withdrawal(&trader, "10").await?;
    node.client.request_withdrawal(&request).await?;
    std::fs::write(node.dir.join("interval.arm"), b"")?;
    let reached = node.dir.join("interval.reached");
    let boundary = timeout(LOADED_WAIT, async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&reached)
                && let Ok(seq) = text.parse::<u64>()
            {
                return seq;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the node did not reach an interval's end")?;
    node.crash().await?;
    std::fs::remove_file(node.dir.join("interval.arm"))?;
    std::fs::remove_file(&reached)?;
    let log = node.dir.join("log");
    ensure!(last_seq(&log)? == boundary, "the log goes on past the interval's last command");
    let checkpointed =
        |entry: &LogEntry| matches!(entry, LogEntry::Checkpoint(checkpoint) if checkpoint.seq == boundary);
    ensure!(!entries(&log)?.iter().any(checkpointed), "the log holds the checkpoint at the interval's end");
    println!("PASS: the node stopped between seq {boundary}, which closes an interval, and its checkpoint entry");

    let _: Value = node.chain.request("anvil_setBalance", json!([relayer, funded])).await?;
    let withhold = node.dir.join("interval.withhold");
    std::fs::write(&withhold, b"")?;
    node.restart().await?;
    timeout(LOADED_WAIT, async {
        while last_seq(&log)? <= boundary + 1 {
            sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the restarted node sequenced nothing past the interval's end")??;
    std::fs::remove_file(&withhold)?;
    let linked = |entry: &LogEntry| matches!(entry, LogEntry::Link(link) if link.work.checkpoint.seq == boundary);
    timeout(LOADED_WAIT, async {
        while !entries(&log)?.iter().any(linked) {
            sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the node logged no rebuilt link at the interval's end")??;
    wait_posted(&node, boundary).await?;
    let store = store::address(engine_core::types::AccountId(node.chain.vault.into()));
    ensure!(
        node.chain.read(store, hasCheckpointAtCall { seq: boundary }).await?,
        "the vault holds no checkpoint at the interval's end"
    );
    let text = std::fs::read_to_string(node.dir.join("node.log"))?;
    ensure!(text.contains("interval_links_rebuilding"), "the node paged no interval_links_rebuilding");
    ensure!(
        text.contains("rebuild goes on from the daily snapshot"),
        "the rebuild did not start from a daily snapshot"
    );
    println!(
        "PASS: after a restart past the cap, the node rebuilt the link at seq {boundary}, logged it, and it posts"
    );

    // The restart went on from a daily snapshot before the anchor, so its stream serves nothing before the snapshot. The
    // authorization is signed once the link and the checkpoint over it are final, after the interval's end.
    let mut stream = node.client.stream_from(boundary).await?;
    let payout = stream.payout(trader.account, 10).await?;
    pay(&node, &payout).await?;
    replay(&node)?;
    // As `engine replay` checks a published log's links: the root, prefix, inputs digest and stamp its commands give at
    // the link's seq.
    ensure!(
        crate::replay_audit::links::check(&log)? == 1,
        "the log holds one rebuilt link, checked against its commands"
    );
    node.stop().await?;
    println!("PASS: the withdrawal approved before the stop pays, and the log with its link replays");

    // The vault has finalized the checkpoint over the link: a start's signed chain from the vault's anchor runs
    // through the link, which the log holds after the commands since its seq.
    node.restart().await?;
    node.client.wait_balance(&trader, "90").await?;
    node.stop().await?;
    println!("PASS: a restart over a finalized link starts");
    Ok(())
}
