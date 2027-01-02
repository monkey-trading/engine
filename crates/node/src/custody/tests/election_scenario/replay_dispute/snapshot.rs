//! Runs the dev scenario in which the watcher's disputes start from a daily snapshot. The script
//! `scripts/dev-replay-dispute.sh` runs it. On Anvil, the vault identifies the replay dispute game as one of its
//! dispute contracts, and a dev node posts checkpoints. The chain's clock then passes their challenge window, so
//! those checkpoints settle. The node posts one more checkpoint, whose window stays open.
//!
//! A checkpoint with a false root, signed with the node's key at a later command, is then posted. The scenario writes
//! daily snapshots from the node's log at the last three settled checkpoints and at the unsettled one, each signed with
//! the node's key. It alters the newest settled snapshot after signing it. A stand-in origin serves the snapshots
//! through the trading server's archive route.
//!
//! The watcher's dispute part, with the stand-in as its origin, must pass over the unsettled snapshot. It must reject
//! and page the altered one, and pin the state of the newest snapshot the vault vouches for. Its follower must store
//! no state before that snapshot, and the watcher must challenge the false checkpoint.

use std::sync::Arc;
use std::time::Instant;

use engine_core::Engine;
use engine_core::command::Command;
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::super::chain::Chain;
use super::super::node::Node;
use super::{WINDOW_SECS, challenge, latestSeqCall, players, posted_after};
use crate::checkpoints::store::{checkpointAtCall, latestPastWindowCall};
use crate::clock::Clock;
use crate::daily_snapshots::{MANIFEST, Signing, read_manifest, serve_snapshots};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::challengeCountCall;
use crate::log::{CheckpointDomain, LogEntry};
use crate::sequencer::replay::ranges::fixture::snapshot_log;
use crate::tee::EnclaveKey;
use crate::test_support::{capture_alerts, log_entries, scratch_dir};
use crate::watch::dispute::Snapshots;

/// The ticks the node sequences past its last posted checkpoint before the forged one. Any number past that checkpoint
/// serves. Thirty ticks span three of the scenario node's checkpoint intervals of ten commands.
const TICKS_PAST: u64 = 30;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-replay-dispute.sh runs it"]
async fn dev_scenario_the_watcher_starts_its_disputes_from_a_verified_snapshot() {
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = Chain::start_with_availability(&signing, &deployer, WINDOW_SECS).await;
    // Disputes cover logs in protocol version `V116` and later, so the node names the operator's ML-DSA-65 key.
    chain.hybrid_operator = true;
    let dispute = chain.deploy_dispute().await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let custody = players::custody(&chain, &node);
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));

    println!("==> the node posts checkpoints, and the chain's clock passes their challenge window");
    let mut posted = None;
    for _ in 0..4 {
        posted = Some(posted_after(&chain, &mut node, posted).await);
    }
    chain.mine_at(chain.latest_timestamp().await + WINDOW_SECS + 1).await;
    // One more checkpoint, posted once the chain's clock passed the others' window, stays inside its own window.
    let unsettled = posted_after(&chain, &mut node, posted).await;
    // The node's relayer runs dry, so it posts no checkpoint the forged one would have to follow.
    let poster = chain.accounts[9];
    chain.rpc("anvil_setBalance", json!([format!("{poster:#x}"), "0x0"])).await;
    let settled = chain.view(store, latestPastWindowCall {}).await;
    assert!(settled.found, "a checkpoint is settled");
    assert!(settled.seq < unsettled, "the last checkpoint at {unsettled} is not settled");
    assert_eq!(chain.view(chain.vault, latestSeqCall {}).await, unsettled, "the vault's latest checkpoint");
    // The last three checkpoints the vault holds at or before the settled one.
    let mut held = Vec::new();
    for entry in log_entries(&node.dir).into_iter().rev() {
        let LogEntry::Checkpoint(checkpoint) = entry else { continue };
        let record = chain.view(store, checkpointAtCall { seq: checkpoint.seq }).await;
        if checkpoint.seq <= settled.seq && !record.signer.is_zero() && !held.contains(&checkpoint.seq) {
            held.push(checkpoint.seq);
        }
        if held.len() == 3 {
            break;
        }
    }
    let [newest, verified, older] = <[u64; 3]>::try_from(held).expect("three checkpoints the vault holds");
    println!("    settled through seq {}; snapshots at {older}, {verified}, {newest} and {unsettled}", settled.seq);

    println!("==> a checkpoint with a false root, past the settled one, is posted");
    for _ in 0..TICKS_PAST {
        let next = node.clock.now_ms() + 1_000;
        node.advance_to(next).await;
        node.submit(Command::Tick).await;
    }
    let (seq, stamp) = log_entries(&node.dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Command(command) => Some((command.sequenced.seq, command.sequenced.ts)),
            _ => None,
        })
        .expect("the node's last command");
    let honest = LogClaims::new(&node.dir).command_claims(&[seq + 1]).expect("the log's claim").remove(0);
    let false_root = super::false_word(b"forged root past a snapshot", seq);
    let stamp = u64::try_from(stamp).expect("a stamp after 1970");
    players::forge(&chain, &signing, (seq, false_root, honest.prefix), stamp).await;

    println!("==> a stand-in origin serves daily snapshots, the newest settled one altered after it was signed");
    let archive = scratch_dir("replay-dispute-snapshot-archive");
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let snapshotted = [older, verified, newest, unsettled];
    let written = snapshot_log(
        Engine::new(),
        &node.dir,
        (&archive, &Signing { key: signing.clone(), domain }),
        |checkpoint, _| snapshotted.contains(&checkpoint.seq),
    )
    .expect("the snapshots are written");
    assert_eq!(written, 4, "a snapshot at each of the four checkpoints");
    alter_served(&archive, newest);
    let origin = serve_snapshots(&archive, None).await;

    println!("==> the watcher's disputes start from the newest snapshot the vault vouches for, and challenge");
    let (_guard, mut alerts) = capture_alerts();
    let client = crate::standby::archive::archive_client(false).expect("an archive client");
    let fetched = scratch_dir("replay-dispute-snapshot-fetched");
    let snapshots = Snapshots::new(fetched.clone(), client, vec![origin], None);
    let watcher = players::Watcher::start(&chain, &custody, dispute).await;
    let mut watcher = players::Watcher { disputes: watcher.disputes.with_snapshots(snapshots), ..watcher };
    let differs = [(seq, false_root)];
    let started = Instant::now();
    watcher.step(&chain, &differs, &node.dir).await;
    let took = started.elapsed();
    let states = watcher.disputes.states();
    assert_eq!(states.pinned(), Some(verified + 1), "the state of the newest snapshot the vault vouches for");
    let (stored, _) = states.held();
    assert!(stored.iter().all(|&position| position > verified + 1), "no state before the snapshot: {stored:?}");
    let kept: Vec<u64> = read_manifest(&fetched).unwrap().iter().map(|listing| listing.seq).collect();
    assert_eq!(kept, [verified], "the watcher keeps the snapshot it took alone");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let refused: Vec<_> = paged.iter().filter(|alert| alert["alert"] == "snapshot_start_refused").collect();
    assert_eq!(refused.len(), 1, "the altered snapshot alone is paged: {paged:?}");
    assert_eq!(refused[0]["level"], "WARN");
    assert!(refused[0]["message"].contains("not the state its signature covers"), "{refused:?}");

    let id = u64::try_from(chain.view(dispute.game, challengeCountCall {}).await).unwrap();
    assert!(id > 0, "a challenge opened");
    let opened = challenge(&chain, dispute, id).await;
    assert_eq!((opened.challenger, opened.seq), (watcher.address, seq), "the watcher's challenge of the forged root");
    println!(
        "PASS: the altered snapshot at {newest} refused; the disputes started from seq {verified} and challenged seq \
         {seq} in {:.1}s",
        took.as_secs_f64()
    );
}

// ── Helpers ──

/// Alters the engine's next order id in the snapshot at `seq` that `origin` lists, and lists the file's new length
/// and SHA-256. A fetch then accepts the file, and the check of the state that its signature covers rejects it.
fn alter_served(origin: &std::path::Path, seq: u64) {
    let mut listed = read_manifest(origin).unwrap();
    let listing = listed.iter_mut().find(|listing| listing.seq == seq).expect("the snapshot's listing");
    let path = origin.join(&listing.file);
    let text = std::fs::read_to_string(&path).unwrap();
    let altered = text.replacen("\"next_order_id\":", "\"next_order_id\":9", 1);
    assert_ne!(altered, text, "the engine's next order id to alter");
    std::fs::write(&path, &altered).unwrap();
    listing.bytes = altered.len() as u64;
    listing.sha256 = hex::encode(crate::daily_snapshots::sha256(altered.as_bytes()));
    let lines: String = listed.iter().map(|listing| serde_json::to_string(listing).unwrap() + "\n").collect();
    std::fs::write(origin.join(MANIFEST), lines).unwrap();
}
