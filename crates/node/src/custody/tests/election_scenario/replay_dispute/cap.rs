//! The store's interval cap through posting outages, which `scripts/dev-replay-dispute.sh` also runs. On Anvil the
//! vault's checkpoint store takes at most `CAP` commands after a checkpoint's parent and holds stamps to a quarter of
//! an hour of block time, and a dev node posting its checkpoints there reads the cap through the custody quorum. It
//! checks:
//! 4. the node's relayer cannot pay while the node sequences more than three caps of commands: the vault keeps its
//!    latest checkpoint, and the node signs none over the cap, a main chain of full links over its first checkpoint
//!    and a fallback chain from the vault's latest beside it;
//! 5. paid again, the relayer posts the main chain link by link, the node restarted after the first link posting the
//!    rest, and no fallback link;
//! 6. a second outage outlasts the stamp tolerance of the first checkpoint past the vault's latest, which covers fewer
//!    commands than the cap: the store refuses it, the fallback chain posts with the node's next checkpoint over it, a
//!    withdrawal approved after them pays, and a restart replays the log of both chains and posts on;
//! 7. checkpoints signed with the node's key over the vault's latest pass the store's checks at exactly the cap and
//!    one command past it are refused with `IntervalTooLong`.

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{B256, Bytes};
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolError};
use engine_core::command::Command;
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::time::sleep;

use super::super::chain::Chain;
use super::super::faults::strike::payout;
use super::super::node::Node;
use super::liar::false_word;
use super::{hasCheckpointAtCall, latestSeqCall, players, posted_after};
use crate::clock::Clock;
use crate::log::{Checkpoint, CheckpointParent, LogEntry};
use crate::tee::EnclaveKey;
use crate::test_support::{DEV_STAMP_TOLERANCE, wait_for};

sol! {
    error IntervalTooLong(uint64 interval, uint64 maxInterval);
}

/// The store's interval cap: a few minutes of the scenario's commands.
const CAP: u64 = 64;
/// The store's challenge window, the least it takes, so a withdrawal pays from the next block.
const WINDOW_SECS: u64 = 1;
/// The seconds between Anvil's blocks while the backlog posts, so a restart falls between two of its links.
const BLOCK_SECS: u64 = 2;
/// The relayer's balance once paid again: 100 ETH.
const FUNDED: &str = "0x56bc75e2d63100000";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-replay-dispute.sh runs it"]
async fn dev_scenario_checkpoints_keep_to_the_cap_through_posting_outages() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let chain = Chain::start_with_interval_cap(&signing, &deployer, CAP).await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    let stored = async |seq: u64| chain.view(store, hasCheckpointAtCall { seq }).await;
    posted_after(&chain, &mut node, None).await;

    println!("==> 4. the relayer cannot pay while the node sequences more than three caps of commands");
    let anchor = outage(&chain, &node).await;
    tick(&mut node, 3 * CAP + 16).await;
    let tip = node.query(|engine| engine.last_seq()).await.expect("commands");
    assert_eq!(chain.view(chain.vault, latestSeqCall {}).await, anchor, "the vault keeps its latest checkpoint");
    assert!(tip - anchor > 3 * CAP, "more than three caps of commands: {}", tip - anchor);
    let signed = checkpoints_after(&node, anchor);
    assert!(signed.iter().all(|cp| interval(cp) <= CAP), "a checkpoint over the cap: {:?}", seqs(&signed));
    let (main, fallback) = chains(&signed, anchor);
    let intervals: Vec<(u64, u64)> = signed.iter().map(|cp| (cp.seq, interval(cp))).collect();
    assert!(interval(main[0]) < CAP, "the first checkpoint past the vault's latest covers fewer: {intervals:?}");
    assert!(main[1..].iter().all(|link| interval(link) == CAP), "each later main link a full one: {intervals:?}");
    assert!(tip - main.last().expect("a main chain").seq < CAP, "the main chain within a cap of the log's tip");
    assert!(fallback.len() >= 3, "a fallback link every cap from the vault's latest: {:?}", seqs(&fallback));
    println!(
        "PASS: {} commands past seq {anchor}, which the vault keeps; main links {:?} and fallback links {:?}, none over \
         {CAP} commands",
        tip - anchor,
        seqs(&main),
        seqs(&fallback)
    );

    println!("==> 5. paid again, the relayer posts the main chain link by link across a restart");
    chain.rpc("evm_setIntervalMining", json!([BLOCK_SECS])).await;
    pay(&chain).await;
    let at_restart = posted_past(&chain, anchor).await;
    let mut node = node.restart(&chain).await;
    let last = main.last().expect("a main chain").seq;
    posted_past(&chain, last - 1).await;
    chain.automine(true).await;
    assert!(at_restart < last, "the restart fell inside the chain, at seq {at_restart} of {last}");
    for link in &main {
        assert!(stored(link.seq).await, "the vault holds main link {}", link.seq);
    }
    for link in &fallback {
        assert!(!stored(link.seq).await, "the vault holds no fallback link, but {}", link.seq);
    }
    println!(
        "PASS: the vault took the {} main links {:?}, the vault at seq {at_restart} when the node restarted, and no \
         fallback link",
        main.len(),
        seqs(&main)
    );

    println!(
        "==> 6. a second outage outlasts the stamp tolerance of a checkpoint covering fewer commands than the cap"
    );
    let anchor = outage(&chain, &node).await;
    tick(&mut node, 2 * CAP + 16).await;
    let signed = checkpoints_after(&node, anchor);
    let (main, fallback) = chains(&signed, anchor);
    let stale = main[0];
    let intervals: Vec<(u64, u64)> = signed.iter().map(|cp| (cp.seq, interval(cp))).collect();
    assert!(interval(stale) < CAP, "the first checkpoint past the vault's latest covers fewer: {intervals:?}");
    assert!(fallback.len() >= 2, "two fallback links: {:?}", seqs(&fallback));
    let stamp = stale.v3.as_ref().expect("a v3 checkpoint").stamp;
    let past = stamp / 1000 + DEV_STAMP_TOLERANCE + 2;
    // The node's next commands are stamped past the tolerance first, so the checkpoint the move onto the fallback
    // chain writes at once is not stale too.
    node.advance_to(past as Millis * 1000).await;
    tick(&mut node, 2).await;
    chain.mine_at((past + 2).max(chain.latest_timestamp().await + 1)).await;
    pay(&chain).await;
    let tip = fallback.last().expect("a fallback chain").seq;
    let moved = posted_past(&chain, tip).await;
    let marker = checkpoints_after(&node, tip).into_iter().find(|cp| cp.seq == moved).expect("the posted checkpoint");
    assert_eq!(marker.parent, Some(parent(fallback.last().expect("a fallback chain"))), "over the fallback chain");
    assert!(!stored(stale.seq).await, "the store never took the stale checkpoint {}", stale.seq);
    for link in &fallback {
        assert!(stored(link.seq).await, "the vault holds fallback link {}", link.seq);
    }
    let paid = payout::authorize(&chain, &mut node, WINDOW_SECS).await;
    payout::claim(&chain, &paid).await;
    println!(
        "PASS: checkpoint {} went stale unposted; fallback links {:?} posted over seq {anchor} with {moved} over them, \
         {} commands; a withdrawal approved at seq {} paid against checkpoint {}",
        stale.seq,
        seqs(&fallback),
        interval(&marker),
        paid.claim.withdrawal.approvedSeq,
        paid.claim.checkpointSeq
    );
    let latest = chain.view(chain.vault, latestSeqCall {}).await;
    let mut node = node.restart(&chain).await;
    let next = posted_after(&chain, &mut node, Some(latest)).await;
    println!("PASS: a restart replays the log of both chains and posts on, at seq {next}");

    println!("==> 7. checkpoints signed with the node's key over the vault's latest, at the cap and one past it");
    // The relayer is emptied first, so the node posts nothing while the two checkpoints are built over the vault's
    // latest and checked.
    let latest = outage(&chain, &node).await;
    let now = u64::try_from(node.clock.now_ms()).expect("a time after 1970");
    let stamp = now.max(chain.latest_timestamp().await * 1000);
    let words = |seq: u64| (seq, false_word(b"over the cap", seq), false_word(b"prefix", seq));
    let at_cap = players::signed_post(&chain, &signing, words(latest + CAP), stamp).await;
    let request = TransactionRequest::default().from(chain.accounts[1]).to(store).input(at_cap.abi_encode().into());
    let taken = chain.provider.request::<_, Bytes>("eth_call", (request, "latest")).await;
    assert!(taken.is_ok(), "a checkpoint of exactly the cap passes the store's checks: {taken:?}");
    let past_cap = players::signed_post(&chain, &signing, words(latest + CAP + 1), stamp).await;
    let refusal = chain.reverted(chain.accounts[1], store, past_cap.abi_encode()).await;
    let refused = IntervalTooLong { interval: CAP + 1, maxInterval: CAP }.abi_encode();
    assert_eq!(refusal.as_ref(), refused.as_slice(), "refused with IntervalTooLong");
    println!(
        "PASS: over seq {latest}, a checkpoint {CAP} commands on passes the store's checks and one {} on is refused \
         with IntervalTooLong",
        CAP + 1
    );
}

/// Empties the node's relayer, so no checkpoint posts, and returns the vault's latest checkpoint's seq. It returns only
/// once the poster has reported that checkpoint to the node's sequencer, ahead of any command submitted after it.
/// Until the sequencer takes that report, it holds back every paced checkpoint. The outage's ticks could then reach the
/// cap before it signs one past the vault's latest, and that first checkpoint would cover exactly the cap.
async fn outage(chain: &Chain, node: &Node) -> u64 {
    chain.rpc("anvil_setBalance", json!([format!("{:#x}", chain.accounts[9]), "0x0"])).await;
    let latest = chain.view(chain.vault, latestSeqCall {}).await;
    // The status relay hands each report to the sequencer before it updates the watch.
    let mut posted = node.posted.clone();
    wait_for(&format!("the node to see the vault hold checkpoint {latest}"), async {
        while posted.borrow_and_update().is_none_or(|posted| posted < latest) {
            posted.changed().await.expect("the poster's reports");
        }
    })
    .await;
    latest
}

/// Pays the node's relayer again.
async fn pay(chain: &Chain) {
    chain.rpc("anvil_setBalance", json!([format!("{:#x}", chain.accounts[9]), FUNDED])).await;
}

/// Sequences `count` ticks a second apart on the node's clock.
async fn tick(node: &mut Node, count: u64) {
    for _ in 0..count {
        let next = node.clock.now_ms() + 1_000;
        node.advance_to(next).await;
        node.submit(Command::Tick).await;
    }
}

/// The vault's latest checkpoint's seq once it is past `seq`.
async fn posted_past(chain: &Chain, seq: u64) -> u64 {
    wait_for(&format!("the vault to take a checkpoint past {seq}"), async {
        loop {
            let latest = chain.view(chain.vault, latestSeqCall {}).await;
            if latest > seq {
                return latest;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
}

/// The checkpoints the node's log holds past `seq`, in seq order.
fn checkpoints_after(node: &Node, seq: u64) -> Vec<Checkpoint> {
    let entries = crate::test_support::log_entries(&node.dir).into_iter();
    entries
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.seq > seq => Some(cp),
            _ => None,
        })
        .collect()
}

/// The main chain and the fallback chain of `signed`, the checkpoints past the vault's latest at `anchor`: the main
/// chain from the first of them, the fallback chain from the first over `anchor` covering exactly the cap.
fn chains(signed: &[Checkpoint], anchor: u64) -> (Vec<&Checkpoint>, Vec<&Checkpoint>) {
    let main = chain_from(signed, signed.first().expect("a checkpoint past the vault's latest"));
    let over_anchor = |cp: &&Checkpoint| cp.parent.is_some_and(|parent| parent.seq == anchor);
    let first = signed.iter().filter(over_anchor).find(|cp| interval(cp) == CAP).expect("a fallback link");
    (main, chain_from(signed, first))
}

/// The chain of `signed` from `first`, each link the one signed over the link before.
fn chain_from<'a>(signed: &'a [Checkpoint], first: &'a Checkpoint) -> Vec<&'a Checkpoint> {
    let mut chain = vec![first];
    while let Some(next) = signed.iter().find(|cp| cp.parent == Some(parent(chain[chain.len() - 1]))) {
        chain.push(next);
    }
    chain
}

/// `checkpoint` as the parent of the checkpoints signed over it.
fn parent(checkpoint: &Checkpoint) -> CheckpointParent {
    let root: B256 = checkpoint.root.parse().expect("a hex root");
    CheckpointParent { has_checkpoint: true, seq: checkpoint.seq, root }
}

/// The commands `checkpoint` covers after its parent's, as the store counts them.
fn interval(checkpoint: &Checkpoint) -> u64 {
    checkpoint.parent.and_then(|parent| parent.interval_to(checkpoint.seq)).expect("a checkpoint after its parent")
}

/// The seqs of `checkpoints`.
fn seqs(checkpoints: &[impl std::borrow::Borrow<Checkpoint>]) -> Vec<u64> {
    checkpoints.iter().map(|cp| cp.borrow().seq).collect()
}
