//! The vault's checkpoint store against a running node: a checkpoint the scenario signs with the node's key, the mock
//! TEE's published one, whose stamp is more than the store's tolerance before block time, reverts while the node holds
//! its next checkpoint queued and again once that one was submitted, and the node's next checkpoint posts each time;
//! and `cast` reads every field the store keeps of the vault's latest checkpoint, each the log's v3 entry, which the
//! replay checks against itself, holds.

use std::process::Command as Process;
use std::time::Duration;

use alloy::primitives::{Address, B256};
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::checkpoints::store;
use crate::log::{Assignment, Checkpoint, CheckpointDomain, CheckpointParent, CheckpointV3, LogEntry};
use crate::sequencer::withdrawal_scenario::exit_wallet::accepted_root;
use crate::sequencer::withdrawal_scenario::flows::entries;
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::{latestSeqCall, signerEpochCall};
use crate::tee::EnclaveKey;
use crate::test_support::{DEV_STAMP_TOLERANCE, LOADED_WAIT, dev_config};

/// How far before block time the scenario's stale stamp is: a minute past the tolerance.
const STALE_BY_SECS: u64 = DEV_STAMP_TOLERANCE + 60;

/// Runs the store's stamp bound and stored-field checks against `node`, which must be sequencing.
/// Error cases:
/// - a stale checkpoint does not revert with `StampOutOfBounds`, the node's next checkpoint does not post, or a stored
///   field differs from the log's entry
pub(super) async fn stale_stamps_and_stored_fields(node: &Node) -> anyhow::Result<()> {
    let queued = wait_queued(node).await?;
    stale_reverts(node).await.context("while the node holds its next checkpoint queued")?;
    wait_posted(node, queued).await?;
    stale_reverts(node).await.context("once the node's checkpoint was submitted")?;
    let submitted = wait_queued(node).await?;
    wait_posted(node, submitted).await?;
    println!(
        "PASS: a checkpoint stamped {STALE_BY_SECS} s before block time reverts with StampOutOfBounds while the node \
         holds its next checkpoint queued and after it was submitted, and the node's next checkpoints post"
    );
    stored_fields_match(node)?;
    println!(
        "PASS: cast reads every field the checkpoint store keeps of the latest checkpoint, as the log's entry holds it"
    );
    Ok(())
}

/// Posts a checkpoint over the vault's latest, signed with the node's key, stamped `STALE_BY_SECS` before the latest
/// block's time, and requires the store to refuse it with `StampOutOfBounds`, the vault's latest unchanged.
/// Error cases:
/// - a read fails, the call does not revert with `StampOutOfBounds`, or the vault's latest moves
async fn stale_reverts(node: &Node) -> anyhow::Result<()> {
    let vault = node.chain.vault;
    let latest = node.chain.read(vault, latestSeqCall {}).await?;
    let root = accepted_root(&node.chain, latest).await?;
    let epoch = node.chain.read(vault, signerEpochCall {}).await?;
    let block: Value = node.chain.request("eth_getBlockByNumber", json!(["latest", false])).await?;
    let time = u64::from_str_radix(block["timestamp"].as_str().context("timestamp")?.trim_start_matches("0x"), 16)?;
    let parent = CheckpointParent { has_checkpoint: true, seq: latest, root: engine_core::eip712::B256::from(root.0) };
    let v3 = CheckpointV3 {
        prefix: engine_core::eip712::B256::from([0x51; 32]),
        stamp: time.saturating_sub(STALE_BY_SECS) * 1000,
        inputs: engine_core::eip712::B256::ZERO,
        epoch,
        assignment: Assignment::default(),
        seal_link: engine_core::eip712::B256::from([0x52; 32]),
        points: engine_core::eip712::B256::from([0x53; 32]),
    };
    let key = node_key()?;
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(vault.into()) };
    let (seq, state_root) = (latest + 1, [0x54; 32]);
    let (signature, pq_signature) = key.sign_checkpoint_v3(domain, seq, &state_root, parent, &v3)?.fields();
    let checkpoint = Checkpoint {
        parent: Some(parent),
        seq,
        root: format!("0x{}", hex::encode(state_root)),
        signature,
        pq_signature,
        signer: key.address_hex(),
        domain: Some(domain),
        deferred_withdrawals: true,
        v3: Some(v3),
    };
    let input = store::post_call(&checkpoint)?.abi_encode();
    let response: Value = reqwest::Client::new()
        .post(&node.chain.url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "eth_call", "params": [{
            "from": node.chain.payer,
            "to": store::address(domain.vault),
            "data": format!("0x{}", hex::encode(input)),
            "gas": "0xb71b00",
        }, "latest"]}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    // `StampOutOfBounds(uint64,uint256)`.
    let selector = hex::encode(&alloy::primitives::keccak256("StampOutOfBounds(uint64,uint256)")[..4]);
    ensure!(
        response["error"]["data"].as_str().is_some_and(|data| data.trim_start_matches("0x").starts_with(&selector)),
        "a stale checkpoint was not refused for its stamp: {response}"
    );
    ensure!(node.chain.read(vault, latestSeqCall {}).await? == latest, "the vault's latest moved");
    Ok(())
}

/// Waits for the node to hold a checkpoint the vault has not taken: a checkpoint entry in its log past the vault's
/// latest seq. Returns its seq.
/// Error cases:
/// - none comes within `LOADED_WAIT`, or a read fails
pub(super) async fn wait_queued(node: &Node) -> anyhow::Result<u64> {
    timeout(LOADED_WAIT, async {
        loop {
            let latest = node.chain.read(node.chain.vault, latestSeqCall {}).await?;
            if let Some(seq) = last_checkpoint(node)?.map(|cp| cp.seq).filter(|seq| *seq > latest) {
                return anyhow::Ok(seq);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the node held no checkpoint past the vault's latest")?
}

/// Waits for the vault to take the node's checkpoint at `seq` or a later one.
/// Error cases:
/// - it does not within `LOADED_WAIT`, or a read fails
pub(super) async fn wait_posted(node: &Node, seq: u64) -> anyhow::Result<()> {
    timeout(LOADED_WAIT, async {
        while node.chain.read(node.chain.vault, latestSeqCall {}).await? < seq {
            sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await
    .with_context(|| format!("the vault did not take the node's checkpoint {seq}"))?
}

/// Reads with `cast` every field the checkpoint store keeps of the vault's latest checkpoint, and requires each to be
/// the log's v3 entry at that seq.
/// Error cases:
/// - `cast` fails or prints another shape, the log lacks the entry, or a field differs
fn stored_fields_match(node: &Node) -> anyhow::Result<()> {
    let url = &node.chain.url;
    let vault = format!("{:#x}", node.chain.vault);
    let latest = cast(&["call", &vault, "latestSeq()(uint64)", "--rpc-url", url])?;
    let seq: u64 = latest.split_whitespace().next().context("latestSeq")?.parse()?;
    let store = format!("{:#x}", store::address(AccountId(node.chain.vault.into())));
    let signature = "checkpointAt(uint64)((bytes32,bytes32,bytes32,bytes32,bytes32,bytes32,address,uint64,uint16,uint64,\
                     uint64,uint64,uint64))";
    let printed = cast(&["call", &store, signature, &seq.to_string(), "--rpc-url", url])?;
    let fields: Vec<&str> = printed
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(", ")
        .map(|field| field.split_whitespace().next().unwrap_or_default())
        .collect();
    ensure!(fields.len() == 13, "cast printed {} fields: {printed}", fields.len());
    let cp = entries(&node.dir.join("log"))?
        .into_iter()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.seq == seq => Some(cp),
            _ => None,
        })
        .context("the log lacks the vault's latest checkpoint")?;
    let v3 = cp.v3.as_ref().context("the vault's latest checkpoint is not v3 in the log")?;
    let word = |value: engine_core::eip712::B256| format!("{value}");
    let signer: AccountId = cp.signer.parse()?;
    let expected = [
        cp.root.clone(),
        word(v3.prefix),
        word(v3.inputs),
        word(v3.seal_link),
        word(v3.points),
        word(v3.assignment.release),
        format!("{:#x}", Address::from(signer.0)),
        v3.epoch.to_string(),
        v3.assignment.position.to_string(),
        v3.stamp.to_string(),
        v3.assignment.turn.to_string(),
        v3.assignment.generation.to_string(),
    ];
    for (index, (stored, logged)) in fields.iter().zip(expected.iter()).enumerate() {
        ensure!(stored.eq_ignore_ascii_case(logged), "stored field {index} is {stored}, the log's {logged}");
    }
    let posted_at: u64 = fields[12].parse()?;
    ensure!(posted_at * 1000 >= v3.stamp.saturating_sub(DEV_STAMP_TOLERANCE * 1000), "posted at {posted_at}");
    let root: B256 = cp.root.parse()?;
    ensure!(!root.is_zero(), "a zero root");
    Ok(())
}

/// The node's checkpoint key: the mock TEE's published one.
/// Error cases:
/// - the dev config's TEE section gives no key
fn node_key() -> anyhow::Result<EnclaveKey> {
    let mut cfg = dev_config();
    cfg.tee.use_published_mock_key = true;
    EnclaveKey::for_config(&cfg.tee)
}

/// The log's last checkpoint entry.
/// Error cases:
/// - the log cannot be read
fn last_checkpoint(node: &Node) -> anyhow::Result<Option<Checkpoint>> {
    Ok(entries(&node.dir.join("log"))?.into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(cp) => Some(cp),
        _ => None,
    }))
}

/// `cast` with `args`, its standard output.
/// Error cases:
/// - `cast` does not start or exits with failure
fn cast(args: &[&str]) -> anyhow::Result<String> {
    let output = Process::new("cast").args(args).output().context("starting cast")?;
    ensure!(output.status.success(), "cast {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    Ok(String::from_utf8(output.stdout)?)
}
