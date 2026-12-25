//! A checkpoint of the node's own that the vault refuses for good, end to end: on a vault whose checkpoint store holds
//! stamps to a minute of block time, the node's relayer cannot pay while its next checkpoint waits, until the
//! finalized block's time is past that checkpoint's stamp by more than the minute. The node then supersedes it, pages
//! `checkpoint_superseded` and signs the next over its parent, which posts at the nonce the refused one held, and a
//! restart posts on without it.

use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::checkpoints::store;
use crate::log::{Checkpoint, CheckpointParent, LogEntry};
use crate::sequencer::withdrawal_scenario::exit_wallet::accepted_root;
use crate::sequencer::withdrawal_scenario::flows::entries;
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::{hasCheckpointAtCall, latestSeqCall};
use crate::sequencer::withdrawal_scenario::stamps::wait_posted;
use crate::test_support::LOADED_WAIT;

/// The store's tolerance, the least a vault takes: a minute.
const TOLERANCE: u64 = 60;

/// Runs the leg on a node of its own.
/// Error cases:
/// - the refused checkpoint is posted, its successor is not signed over its parent or does not post, the node pages
///   no `checkpoint_superseded`, or a restart does not post on
pub(super) async fn a_refused_checkpoint_is_superseded() -> anyhow::Result<()> {
    let mut node =
        Node::start_with("supersession", crate::test_support::checkpoint_terms(TOLERANCE), |_| Ok(())).await?;
    wait_posted(&node, 1).await?;
    let relayer = node.chain.relayer;
    let funded: Value = node.chain.request("eth_getBalance", json!([relayer, "latest"])).await?;
    let _: Value = node.chain.request("anvil_setBalance", json!([relayer, "0x0"])).await?;
    let parent = settled(&node).await?;
    let refused = first_after(&node, parent.seq).await?;
    ensure!(refused.parent == Some(parent), "the waiting checkpoint is not over the vault's latest");
    let stamp = refused.v3.as_ref().context("the node signs v3 checkpoints")?.stamp;
    finalized_past(&node, stamp / 1000 + TOLERANCE).await?;
    let _: Value = node.chain.request("anvil_setBalance", json!([relayer, funded])).await?;
    wait_posted(&node, refused.seq + 1).await?;
    let next = first_after(&node, refused.seq).await?;
    ensure!(next.parent == Some(parent), "the checkpoint after the refused one is not over its parent");
    ensure!(!stored(&node, refused.seq).await?, "the vault took the refused checkpoint");
    let log = std::fs::read_to_string(node.dir.join("node.log"))?;
    ensure!(log.contains("checkpoint_superseded"), "the node paged no checkpoint_superseded");
    println!(
        "PASS: a checkpoint of the node's own refused for good, its stamp past the store's minute of finalized block \
         time while its relayer could not pay, is superseded, and the next, over its parent, posts"
    );
    node.stop().await?;
    node.restart().await?;
    let latest = node.chain.read(node.chain.vault, latestSeqCall {}).await?;
    wait_posted(&node, latest + 1).await?;
    ensure!(!stored(&node, refused.seq).await?, "the vault took the refused checkpoint after a restart");
    node.stop().await?;
    println!("PASS: a restart posts on, never the refused checkpoint");
    Ok(())
}

/// The vault's latest checkpoint once nothing more of the relayer's is pending and it stays for two seconds.
/// Error cases:
/// - it does not settle within `LOADED_WAIT`, or a read fails
async fn settled(node: &Node) -> anyhow::Result<CheckpointParent> {
    let read = || async {
        let vault = node.chain.vault;
        let seq = node.chain.read(vault, latestSeqCall {}).await?;
        let root = accepted_root(&node.chain, seq).await?;
        let nonce = |tag: &'static str| {
            node.chain.request::<String>("eth_getTransactionCount", json!([node.chain.relayer, tag]))
        };
        let pending = nonce("latest").await? != nonce("pending").await?;
        anyhow::Ok((CheckpointParent { has_checkpoint: true, seq, root: root.0.into() }, pending))
    };
    timeout(LOADED_WAIT, async {
        loop {
            let (before, pending) = read().await?;
            sleep(Duration::from_secs(2)).await;
            if !pending && read().await?.0 == before {
                return anyhow::Ok(before);
            }
        }
    })
    .await
    .context("the vault's latest checkpoint did not settle")?
}

/// The first checkpoint the node's log holds past `seq`, once it holds one.
/// Error cases:
/// - none comes within `LOADED_WAIT`, or the log cannot be read
async fn first_after(node: &Node, seq: u64) -> anyhow::Result<Checkpoint> {
    timeout(LOADED_WAIT, async {
        loop {
            let found = entries(&node.dir.join("log"))?.into_iter().find_map(|entry| match entry {
                LogEntry::Checkpoint(cp) if cp.seq > seq => Some(cp),
                _ => None,
            });
            if let Some(cp) = found {
                return anyhow::Ok(cp);
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| format!("the node signed no checkpoint past {seq}"))?
}

/// Waits for the finalized block's time to pass `secs`.
/// Error cases:
/// - it does not within `LOADED_WAIT`, or a read fails
async fn finalized_past(node: &Node, secs: u64) -> anyhow::Result<()> {
    timeout(LOADED_WAIT, async {
        loop {
            let block: Value = node.chain.request("eth_getBlockByNumber", json!(["finalized", false])).await?;
            let time = block["timestamp"].as_str().context("the finalized block's time")?.trim_start_matches("0x");
            if u64::from_str_radix(time, 16)? > secs {
                return anyhow::Ok(());
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .context("the finalized block's time did not pass the refused checkpoint's stamp and the tolerance")?
}

/// Whether the vault's checkpoint store holds a checkpoint at `seq`.
/// Error cases:
/// - the read fails
async fn stored(node: &Node, seq: u64) -> anyhow::Result<bool> {
    let store = store::address(engine_core::types::AccountId(node.chain.vault.into()));
    node.chain.read(store, hasCheckpointAtCall { seq }).await
}
