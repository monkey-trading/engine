//! A new signing key's start, end to end, in the window after the vault took a rebuilt link and before it took the
//! checkpoint over it. The node runs on a vault whose checkpoint store's cap is a couple of hundred commands. As in the
//! rebuild leg, it stops at an interval's end, and its restart rebuilds the link there and posts it. The chain then
//! stops making blocks, so the link is not final and the checkpoint over it waits. Then the node fails.
//!
//! The timelock installs a new enclave's key. The new key's start cuts the log back to the link's command and keeps the
//! link after it. Its first checkpoint over the link posts, and the withdrawal approved before the stop pays under the
//! new key. The log replays across the change of key.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use serde_json::{Value, json};
use sha2::Digest as _;
use tokio::time::{sleep, timeout};

use crate::log::{CheckpointDomain, LogEntry, ReplayWorkers, SealChecks};
use crate::sequencer::Expected;
use crate::sequencer::replay::replay_path_with_attested_expecting;
use crate::sequencer::withdrawal_scenario::client::User;
use crate::sequencer::withdrawal_scenario::flows::{entries, last_seq, pay};
use crate::sequencer::withdrawal_scenario::guardian::payout_at_epoch;
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::latestSeqCall;
use crate::test_support::LOADED_WAIT;

/// The checkpoint store's interval cap, as the rebuild leg's: the node closes an interval within seconds.
const CAP: u64 = 200;

/// The stand-in launch measurement of the release the new key runs.
const DIGEST: [u8; 48] = [0xc3; 48];

/// Runs the leg on a node of its own.
/// Error cases:
/// - the node does not stop at an interval's end, rebuilds no link, or the vault does not take it
/// - the new key's start does not cut the log back to the link, serve, post a checkpoint over the link or pay the
///   withdrawal, or the log does not replay across the change of key
pub(super) async fn a_new_key_starts_from_a_link() -> anyhow::Result<()> {
    let (tolerance, window, cap, young, holds, _) =
        crate::test_support::checkpoint_terms(crate::test_support::DEV_STAMP_TOLERANCE);
    let terms = (tolerance, window, cap, young, holds, CAP);
    let mut node = Node::start_with("link-takeover", terms, |_| Ok(())).await?;
    let (outgoing, outgoing_pq) = (node.chain.signer, node.chain.signer_pq.clone());
    let trader = User::new(1)?;
    node.chain.deposit(trader.address(), 100, false).await?;
    node.client.declare(&trader).await?;
    node.client.wait_balance(&trader, "100").await?;
    node.client.wait_finalised(&trader).await?;
    node.wait_withdrawals_enabled(last_seq(&node.dir.join("log"))?).await?;

    // From here nothing the node signs posts: a withdrawal waits, and the node stops at an interval's end, as in the
    // rebuild leg.
    let relayer = node.chain.relayer;
    let funded: Value = node.chain.request("eth_getBalance", json!([relayer, "latest"])).await?;
    let _: Value = node.chain.request("anvil_setBalance", json!([relayer, "0x0"])).await?;
    let request = node.client.withdrawal(&trader, "10").await?;
    node.client.request_withdrawal(&request).await?;
    std::fs::write(node.dir.join("interval.arm"), b"")?;
    let reached = node.dir.join("interval.reached");
    let boundary = wait_for(|| Ok(std::fs::read_to_string(&reached).ok().and_then(|text| text.parse::<u64>().ok())))
        .await
        .context("the node did not reach an interval's end")?;
    node.crash().await?;
    std::fs::remove_file(node.dir.join("interval.arm"))?;
    std::fs::remove_file(&reached)?;

    // The restart rebuilds the link and posts it. The worker posts the checkpoint over it only once the link is final,
    // so with no block made after the link's, the operator fails in the window between them.
    let _: Value = node.chain.request("anvil_setBalance", json!([relayer, funded])).await?;
    let log = node.dir.join("log");
    let withhold = node.dir.join("interval.withhold");
    std::fs::write(&withhold, b"")?;
    node.restart().await?;
    wait_for(|| Ok((last_seq(&log)? > boundary + 1).then_some(()))).await.context("nothing past the interval")?;
    std::fs::remove_file(&withhold)?;
    let paused = node.chain.mining.clone();
    let blocks = timeout(LOADED_WAIT, async {
        while node.chain.read(node.chain.vault, latestSeqCall {}).await? < boundary {
            sleep(Duration::from_millis(50)).await;
        }
        anyhow::Ok(paused.write().await)
    })
    .await
    .context("the vault never took the link")??;
    node.crash().await?;
    drop(blocks);
    ensure!(node.chain.read(node.chain.vault, latestSeqCall {}).await? == boundary, "the vault holds the link last");
    let link = entries(&log)?.into_iter().find_map(|entry| match entry {
        LogEntry::Link(link) if link.work.checkpoint.seq == boundary => Some(link.work.checkpoint),
        _ => None,
    });
    let link = link.context("the log holds no link at the interval's end")?;
    println!("PASS: the vault took the link at seq {boundary} and not the checkpoint over it, and the operator failed");

    // A new enclave's release: the timelock names it, finalizing the link before it, and installs its key.
    let mut config: toml::Table = toml::from_str(&std::fs::read_to_string(&node.config)?)?;
    let tee = config.get_mut("tee").and_then(toml::Value::as_table_mut).context("the config's [tee]")?;
    tee.insert("use_published_mock_key".into(), false.into());
    let sealing = toml::Value::try_from(json!({
        "dir": node.dir.join("keys").to_string_lossy(),
        "handover": { "listen": "127.0.0.1:0" },
    }))?;
    tee.insert("sealing".into(), sealing);
    std::fs::write(&node.config, toml::to_string(&config)?)?;
    let config_sha256: [u8; 32] = sha2::Sha256::digest(std::fs::read(&node.config)?).into();
    node.chain.set_current_release(&DIGEST, config_sha256).await?;
    node.spawn_keys(Some("new-key"), Some(DIGEST)).await?;
    let (enclave, pq) = attested(&mut node).await?;
    ensure!(enclave != outgoing, "the new key is the outgoing one");
    node.chain.install_signer(enclave, &pq).await?;
    (node.chain.signer, node.chain.signer_pq) = (enclave, pq.clone());
    node.wait_api().await?;

    // The start cut the log back to the link's command and kept the link after it, then went on. The cut keeps the
    // entries the outgoing log held after the command, such as its batch's MAC, so the link stands as the checkpoint
    // at its seq where only those lie between it and its command.
    let held = entries(&log)?;
    let at = held.iter().position(|entry| matches!(entry, LogEntry::Link(kept) if kept.work.checkpoint == link));
    let at = at.context("the new key's log lacks the link")?;
    let command = held[..at].iter().rposition(|entry| matches!(entry, LogEntry::Command(_)));
    let command = command.context("no command before the link")?;
    ensure!(
        matches!(&held[command], LogEntry::Command(command) if command.sequenced.seq == boundary),
        "the link does not follow its command"
    );
    let between = |entry: &LogEntry| match entry {
        LogEntry::Checkpoint(checkpoint) => checkpoint.seq == boundary && checkpoint.root == link.root,
        _ => true,
    };
    ensure!(held[command + 1..at].iter().all(between), "a checkpoint at another seq or root before the link");
    let over = |entry: &LogEntry| match entry {
        LogEntry::Checkpoint(cp) => cp.seq > boundary && cp.signer.parse::<AccountId>().is_ok_and(|by| by == outgoing),
        _ => false,
    };
    ensure!(!held.iter().any(over), "a checkpoint of the outgoing key's past the link is still in the log");
    let text = std::fs::read_to_string(node.dir.join("node.log"))?;
    ensure!(!text.contains("log_tail_unauthenticated"), "the new key's start refused the log's tail");
    timeout(LOADED_WAIT, async {
        while node.chain.read(node.chain.vault, latestSeqCall {}).await? <= boundary {
            node.check_running()?;
            sleep(Duration::from_millis(200)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the new key's first checkpoint never posted")??;
    let mut stream = node.client.stream().await?;
    let payout = payout_at_epoch(&mut stream, trader.account, 10, 2).await?;
    pay(&node, &payout).await?;
    drop(stream);
    node.stop().await?;
    println!("PASS: a new key started from the link, posted its checkpoint over it, and paid the withdrawal");

    // The log replays across the change of key, each key held to its ML-DSA identity. Where no `pq` seal of the
    // outgoing key's follows the link's command, the link stands for that key's seal there.
    let domain = Some(CheckpointDomain { chain_id: 31337, vault: AccountId(node.chain.vault.into()) });
    let attested = BTreeSet::from([outgoing, enclave]);
    let identities = BTreeMap::from([(outgoing, Expected::Key(outgoing_pq)), (enclave, Expected::Key(pq))]);
    let seals = (SealChecks::Every(ReplayWorkers::available()), Vec::new());
    let replayed = replay_path_with_attested_expecting(&log, domain, attested.clone(), seals, &identities)?;
    ensure!(replayed.checkpoint_signers == attested, "the replay did not name both keys");
    println!("PASS: the log replays across the change of key, both keys held to their ML-DSA identities");
    Ok(())
}

/// Polls `ready` every 100 ms until it gives a value, for up to `LOADED_WAIT`.
/// Error cases:
/// - `ready` fails, or gives nothing before the deadline
async fn wait_for<T>(mut ready: impl FnMut() -> anyhow::Result<Option<T>>) -> anyhow::Result<T> {
    timeout(LOADED_WAIT, async {
        loop {
            if let Some(value) = ready()? {
                return anyhow::Ok(value);
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("deadline")?
}

/// The address and ML-DSA key the new-key start attests, polled from its attestation route, the only one it serves
/// until the timelock installs its key.
/// Error cases:
/// - the node exits, or serves no attestation before the deadline
async fn attested(node: &mut Node) -> anyhow::Result<(AccountId, engine_wire::PqPublicKey)> {
    timeout(LOADED_WAIT, async {
        loop {
            if let Ok(value) = node.client.get("/v1/attestation").await {
                let enclave = value["enclave_address"].as_str().context("attested enclave")?.parse()?;
                let pq = value["pq_public_key"].as_str().context("attested ML-DSA key")?;
                return anyhow::Ok((enclave, engine_wire::PqPublicKey::from_base64(pq)?));
            }
            node.check_running()?;
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("the new key's start served no attestation")?
}
