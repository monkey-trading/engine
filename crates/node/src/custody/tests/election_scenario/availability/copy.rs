//! The availability scenario's copy step. The node in office stops answering right after a challenge of its newest
//! checkpoint opens. A member that follows a copy of the node's log answers it instead, from a relayer of its own, once
//! a third of the deadline has passed: the hold ends, the member's relayer is paid, and nothing is struck.

use std::time::Duration;

use alloy::primitives::{Address, U256};
use engine_core::types::AccountId;

use super::super::chain::AvailabilityContracts;
use super::{Chain, Node, PUBLISHED, Watcher, challenge, claimableCall, hasCheckpointAtCall, holdsAtCall, responder};
use crate::availability::Role;
use crate::availability::chain::deadlineCall;
use crate::config::CustodySection;
use crate::log::CheckpointDomain;
use crate::standby::Follower;
use crate::test_support::{SEGMENT_COMMANDS, scratch_dir, wait_for};
use crate::watch::availability::CopyView;

/// Ticks the node to a checkpoint after `after`, which the watcher, its copy held at `after`, challenges as challenge
/// `id`. The node's responder is not stepped again, as if the node in office had stopped. A member's copy, opened from
/// the node's segments as a member's follower opens its copy, answers through a responder in the copy role from
/// Anvil's account 7: nothing before a third of the deadline, the whole range after it. Returns the checkpoint's seq.
pub(super) async fn member_publishes(
    (chain, store, contracts): (&Chain, Address, AvailabilityContracts),
    (node, watcher, custody): (&mut Node, &mut Watcher, &CustodySection),
    (signer, seqs, after): (AccountId, &[u64], u64),
    id: u64,
) -> u64 {
    let newest = super::gap::next_checkpoint(chain, node, after).await;
    let dir = scratch_dir("availability-member-copy");
    super::gap::copy_files(&node.dir, &dir);
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let open = || Follower::open(&dir, SEGMENT_COMMANDS, domain, signer, [signer].into(), None, |_| {});
    let mut follower = tokio::task::block_in_place(open).expect("the member's copy opens");
    assert!(follower.tip().is_some_and(|(seq, _)| seq >= newest), "the member's copy holds the checkpoint");
    let held_short = CopyView { head: Some(after), dir: node.dir.clone(), manifest: node.state.manifest.clone() };
    let postings: Vec<u64> = seqs.iter().copied().chain([newest]).collect();
    watcher.step(chain, store, &postings, &held_short).await;
    let opened = challenge(chain, contracts.availability, id).await;
    assert_eq!((opened.seq, opened.index), (newest, 0), "the watcher's challenge of the newest checkpoint");
    println!("PASS: the watcher challenges checkpoint {newest}, and the node in office stops answering");

    // The member's process-wide responder, which its open copy is handed to as a member's open hands it.
    let relayer = chain.accounts[7];
    let (feed, fed) = tokio::sync::watch::channel(None);
    follower.answer_availability(&feed);
    assert_eq!(fed.borrow().as_ref().map(|log| log.role), Some(Role::Copy), "the copy answers as a copy");
    let handed = fed.clone();
    let mut member = responder(chain, custody, contracts, relayer, fed);
    member.step().await.expect("a poll");
    let waiting = challenge(chain, contracts.availability, id).await;
    assert!(!waiting.bounded && waiting.status == super::OPEN, "the member sends nothing before a third has passed");
    let deadline = chain.view(contracts.availability, deadlineCall {}).await;
    let opened_at = opened.dueAt - deadline;
    chain.mine_at((opened_at + deadline / 3).max(chain.latest_timestamp().await + 1)).await;
    wait_for("the member's copy publishes the range", async {
        loop {
            member.step().await.unwrap_or_else(|e| println!("a poll failed: {e:#}"));
            if challenge(chain, contracts.availability, id).await.status == PUBLISHED {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    assert!(chain.latest_timestamp().await < opened.dueAt, "published before the deadline");
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: newest }).await, U256::ZERO, "the hold ended");
    assert!(chain.view(store, hasCheckpointAtCall { seq: newest }).await, "nothing is struck");
    let paid = chain.view(contracts.escrow, claimableCall { recipient: relayer }).await;
    assert_eq!(paid, opened.bond, "the member's relayer is paid the bond, with no member named");
    println!(
        "PASS: a member's copy published checkpoint {newest}'s range from its own relayer a third of the way to the \
         deadline; the hold ended and nothing was struck"
    );
    drop(follower);
    assert!(handed.borrow().is_none(), "closing the member's copy takes it back from the responder");
    newest
}
