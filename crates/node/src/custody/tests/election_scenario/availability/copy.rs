//! The availability scenario's copy step. The node in office stops answering right after a challenge of its newest
//! checkpoint opens. A member that follows a copy of the node's log answers it instead, from a relayer of its own, once
//! a third of the deadline has passed: the hold ends, the member's relayer is paid, and nothing is struck.

use std::time::Duration;

use alloy::primitives::{Address, U256};
use engine_core::types::AccountId;

use super::super::chain::AvailabilityContracts;
use super::{Chain, Node, PUBLISHED, Watcher, bondOfCall, challenge, claimableCall, hasCheckpointAtCall, holdsAtCall};
use crate::availability::Role;
use crate::availability::chain::deadlineCall;
use crate::config::CustodySection;
use crate::log::CheckpointDomain;
use crate::standby::Follower;
use crate::test_support::{SEGMENT_COMMANDS, scratch_dir, wait_for};
use crate::watch::availability::CopyView;

/// Ticks the node to a checkpoint after `after`, and returns that checkpoint's seq. The watcher, its copy held at
/// `after`, challenges it as challenge `id`. The node's responder is not stepped again, as if the node in office had
/// stopped. A member's copy is opened from the node's segments, as a member's follower opens its copy. The member's
/// responder runs as a member's node runs it, from Anvil's account 7. It sends nothing before a third of the deadline
/// has passed, and publishes the whole range after it.
pub(super) async fn member_publishes(
    (chain, store, contracts): (&Chain, Address, AvailabilityContracts),
    (node, watcher): (&mut Node, &mut Watcher),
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
    // The challenge record stores only the escrow's bond id, and a lost challenge raises the bond in force. The test
    // therefore reads the bond amount before the watcher's challenge posts it. A lost challenge forfeits that amount.
    let bond = chain.view(contracts.escrow, bondOfCall { kind: 0 }).await;
    watcher.step(chain, store, &postings, &held_short).await;
    let opened = challenge(chain, contracts.availability, id).await;
    assert_eq!((opened.seq, opened.index), (newest, 0), "the watcher's challenge of the newest checkpoint");
    println!("PASS: the watcher challenges checkpoint {newest}, and the node in office stops answering");

    // The member's process-wide responder, built and spawned as a member's node spawns it from its config, and its
    // copy handed to it as a member's open hands it.
    let relayer = chain.accounts[7];
    let cfg = member_config(chain, super::custody(chain, node), contracts, relayer);
    let (feed, fed) = tokio::sync::watch::channel(None);
    let handed = fed.clone();
    let mut tasks = tokio::task::JoinSet::new();
    crate::availability::spawn(&cfg, fed, &mut tasks).expect("the member's responder");
    follower.answer_availability(&feed);
    assert_eq!(handed.borrow().as_ref().map(|log| log.role), Some(Role::Copy), "the copy answers as a copy");
    // Several of its polls pass with nothing sent, a third of the deadline not yet passed.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let waiting = challenge(chain, contracts.availability, id).await;
    assert!(!waiting.bounded && waiting.status == super::OPEN, "the member sends nothing before a third has passed");
    let deadline = chain.view(contracts.availability, deadlineCall {}).await;
    let opened_at = opened.dueAt - deadline;
    chain.mine_at((opened_at + deadline / 3).max(chain.latest_timestamp().await + 1)).await;
    wait_for("the member's copy publishes the range", async {
        while challenge(chain, contracts.availability, id).await.status != PUBLISHED {
            assert!(tasks.try_join_next().is_none(), "the member's responder runs for the process's life");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    assert!(chain.latest_timestamp().await < opened.dueAt, "published before the deadline");
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: newest }).await, U256::ZERO, "the hold ended");
    assert!(chain.view(store, hasCheckpointAtCall { seq: newest }).await, "nothing is struck");
    let paid = chain.view(contracts.escrow, claimableCall { recipient: relayer }).await;
    assert_eq!(paid, bond, "the member's relayer is paid the forfeited bond, with no member named");
    println!(
        "PASS: a member's copy published checkpoint {newest}'s range from its own relayer a third of the way to the \
         deadline; the hold ended and nothing was struck"
    );
    drop(follower);
    assert!(handed.borrow().is_none(), "closing the member's copy takes it back from the responder");
    tasks.abort_all();
    newest
}

/// The member's node config: the scenario's custody, a checkpoint endpoint that signs for `relayer` on Anvil, the
/// LogHeads contract the responder pins its reads to, and `[availability]` from `relayer`, polled every 200 ms.
fn member_config(
    chain: &Chain,
    custody: CustodySection,
    contracts: AvailabilityContracts,
    relayer: Address,
) -> crate::config::NodeConfig {
    let mut cfg = crate::test_support::dev_config();
    cfg.custody = custody;
    let checkpoints =
        format!("rpc_url = {:?}\nrelayer = '{relayer:#x}'\nretry_interval = '40ms'\nrpc_timeout = '5s'", chain.url);
    cfg.checkpoints = Some(toml::from_str(&checkpoints).expect("the checkpoint section"));
    let log_heads = format!("contract = '{:#x}'\nrelayer = '{:#x}'", contracts.log_heads, chain.accounts[6]);
    cfg.log_heads = Some(toml::from_str(&log_heads).expect("the log heads section"));
    let availability =
        format!("contract = '{:#x}'\nrelayer = '{relayer:#x}'\npoll_interval = '200ms'", contracts.availability);
    cfg.availability = Some(toml::from_str(&availability).expect("the availability section"));
    cfg
}
