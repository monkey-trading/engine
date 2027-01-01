//! The strike dev scenario, which `scripts/dev-operator-faults.sh` runs after the faults scenario. On Anvil, the
//! vault's checkpoint store keeps an hour's challenge window and names the fault proof contract among its dispute
//! contracts. A, B and C register with 2,000 MONKEY self-bonds and standby keys the vault's first signer vouches for,
//! and a close adopts them. A turn is drawn, no head takes it, and a liveness promotion makes one member's standby key
//! the vault's signer in epoch 2, under which the node runs, while the others' keys rest on epoch 1. It checks:
//! 1. before any turn runs, so no log check holds it, a trader's withdrawal is approved, covered by a checkpoint,
//!    aged past the window and paid;
//! 2. a thief holding epoch 2's key signs a checkpoint over another history at a seq the node's log seals otherwise,
//!    extending the vault's latest, with a root whose one approval pays the thief, and posts it with both halves; a
//!    withdrawal proven against it is refused while its window is open;
//! 3. a watcher's proof of that checkpoint, signed as it was posted, against the node's own seal at the seq, an ECDSA
//!    half alone, strikes epoch 2: the store refuses the epoch's checkpoints inside their window, the vault's latest moves back to
//!    an epoch-1 checkpoint, the signer is retired, payments pause and the strike promotes the next member, whose key
//!    rests on epoch 1, in epoch 3; it pays nothing, and a withdrawal against the forged checkpoint finds none (the
//!    node stopped posting on `checkpoint_conflict` when the forged checkpoint landed, as a node does);
//! 4. the signed checkpoint against a v2 head of the node's real prefix at the seq, both hybrid, names the member
//!    epoch 2's assignment bound. A copier sending the proof in the block after its prover's commitment, committed in
//!    that block, claims nothing. The prover's claim slashes the member's whole self-bond. The fault proof holds half
//!    of the bond for the member's appeal and keeps the rest as the epoch's reward. A later proof of the epoch, or the
//!    copier's from a later block, takes nothing over;
//! 5. the node resumes under epoch 3's key from the vault's checkpoint, cut back by its takeover start's cut, recording
//!    the rollback before any other command, every market in its pre-open window and the notice naming the rollback;
//! 6. the paid withdrawal is not paid again;
//! 7. the pause lifts once epoch 3's first checkpoint has passed its window, and the epoch's reward, its time come,
//!    pays the prover's recipient;
//! 8. two seals epoch 3's key signed at one seq strike epoch 3, retiring the key the node runs under with nothing
//!    posted against it, and the node's checkpoint worker reads the strike and refuses client requests at once.

mod answered;
mod appealed;
pub(in crate::custody::tests::election_scenario) mod artefacts;
pub(in crate::custody::tests::election_scenario) mod payout;
mod stage;
mod submitted;
mod watched;

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, U256, keccak256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol_types::{SolCall, SolError, SolEvent};
use axum::http::StatusCode;
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::super::chain::{BOND_BURN_BPS, Chain};
use super::super::monkey;
use super::super::node::Node;
use super::heads::{abi, enclave_head, heads_rpc};
use super::{BOUNDARY_OFFSET_SECS, DAY_SECS, RULE, SET_CLOSE_SECS, SET_EFFECTIVE_SECS};
use super::{checkpointSignerCall, postV2Call, promoteCall, signerEpochCall, turnOfCall, witnessCall};
use crate::liveness::Released;
use crate::log_heads::Head;
use crate::tee::EnclaveKey;
use crate::test_support::wait_for;
use artefacts::usedNoncesCall;
use artefacts::{Artefact, ChallengeWindowOpen, CheckpointsStruck, EquivocationProven, SignerRetired};
use artefacts::{UnknownCheckpoint, WithdrawalAlreadyPaid, balanceOfCall, boundUnderCall, checkpointEpochAtCall};
use artefacts::{checkpoint, forge, seal, sealed_at, send_pending, strike_call, withdrawal_against};
use artefacts::{commitCall, epochStruckCall, hasCheckpointAtCall, latestRootCall, latestSeqCall, lockedBondCall};
use artefacts::{holdOfCall, payableFromCall, settleCall, strikePausedCall, struckEpochCall, totalSupplyCall};
use stage::BOND;

/// The store's challenge window: an hour, so the forged checkpoint is still inside it when the epoch is struck.
const WINDOW_SECS: u64 = 3_600;
/// What the forged checkpoint's approval would pay the thief: 50,000 USDC.
const STOLEN_UNITS: u64 = 50_000_000_000;
/// The members' names, by index.
const NAMES: [&str; 3] = ["A", "B", "C"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-operator-faults.sh runs it"]
async fn dev_scenario_an_equivocating_signer_is_struck_and_the_next_member_resumes() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = Chain::start_with_window(&signing, &deployer, WINDOW_SECS).await;
    // The node names the operator's ML-DSA-65 key, so its log runs the latest version, which resumes after a rollback
    // through every market's pre-open window.
    chain.hybrid_operator = true;
    let contracts = stage::schedule(&mut chain).await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let members = stage::members(&mut chain, &signing, contracts.schedule).await;
    node.advance_to((SET_CLOSE_SECS as Millis + 60) * 1000).await;
    chain.close_epoch_at(SET_CLOSE_SECS).await;
    node.wait("the rotation set to mirror", |e| e.daily_turns().sets.contains_key(&1)).await;
    println!("PASS: a close adopted A, B and C, each bonding {BOND} MONKEY with a standby key epoch 1 vouched for");

    // 1. Before any turn runs, so no log check holds it, a trader's withdrawal is paid.
    let paid = payout::pay(&chain, &mut node, WINDOW_SECS).await;
    let covering = paid.claim.checkpointSeq;
    println!("PASS: a withdrawal was approved, covered by checkpoint {covering}, aged past the window and paid");

    // A turn is drawn for B; no head takes it, and a liveness promotion makes a member's standby key epoch 2's signer,
    // under which the node runs. The other members' standby keys rest on epoch 1.
    let turn = (SET_EFFECTIVE_SECS + DAY_SECS - BOUNDARY_OFFSET_SECS) / DAY_SECS + 1;
    super::draw_for(&chain, &mut node, (contracts.receiver, contracts.schedule), turn, members.accounts[1]).await;
    let x = promote_untaken(&chain, contracts.schedule, &members).await;
    assert_eq!(chain.view(chain.vault, signerEpochCall {}).await, 2);
    let assignment = chain.view(contracts.schedule, turnOfCall { turn }).await;
    assert_eq!(assignment.candidate, members.accounts[x], "the promotion assigns the turn to the promoted member");
    let key2 = members.standbys[x].clone();
    let mut node = node.restart_as(&chain, key2.clone()).await;
    println!(
        "PASS: turn {turn}'s liveness promotion made {}'s standby key epoch 2's signer; the node runs under it",
        NAMES[x]
    );

    // The node posts an epoch-2 checkpoint and sequences on; a stopped copy of its log gives its seal and prefix at its
    // last seq, past the vault's latest checkpoint.
    let store = artefacts::store(&chain);
    wait_for("an epoch-2 checkpoint on the vault", async {
        loop {
            let latest = chain.view(chain.vault, latestSeqCall {}).await;
            if chain.view(store, checkpointEpochAtCall { seq: latest }).await == 2 {
                break;
            }
            super::tick(&mut node, 1, 100).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    super::tick(&mut node, 3, 100).await;
    let copy = node.dir.with_extension("copy");
    let node = node.restart_with(&chain, |dir| crate::test_support::copy_dir(dir, &copy)).await;
    let replayed = replay_copy(&chain, &copy, &key2).await;
    let seq = replayed.engine.last_seq().expect("the copy holds commands");
    let sealed = sealed_at(&copy, &replayed, seq);
    assert_eq!(sealed.seal.epoch, Some(2), "epoch 2's key sealed seq {seq}");

    // 2. A thief holding epoch 2's key signs a checkpoint at that seq over another history, extending the vault's
    //    latest, whose one approval pays it, and posts it with both halves.
    let parent = (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    assert!(seq > parent.0, "the node's log runs past the vault's latest checkpoint {}", parent.0);
    let release = members.releases[x];
    let held =
        crate::log::Assignment { turn, position: assignment.position, release, generation: assignment.generation };
    let (thief, stolen) = (chain.accounts[7], U256::from(STOLEN_UNITS));
    let forged = forge(&chain, (key2.as_ref(), 2), &sealed, parent, held, (thief, stolen)).await;
    artefacts::post(&chain, thief, &forged).await;
    assert_eq!(chain.view(chain.vault, latestSeqCall {}).await, seq);
    let mut theft = withdrawal_against(&chain, (key2.as_ref(), 2), (thief, stolen, 0, seq), seq).await;
    let opens = chain.view(store, payableFromCall { seq }).await;
    let reverted = chain.reverted(thief, chain.vault, theft.abi_encode()).await;
    assert_eq!(reverted.as_ref(), ChallengeWindowOpen { seq, payableFrom: opens }.abi_encode().as_slice());
    println!(
        "PASS: a thief posted epoch 2's checkpoint at seq {seq}, which the log seals otherwise; its window refuses a theft"
    );

    // The node's real prefix at the seq, in a v2 head epoch 2's key signs for the promoted member's assignment as its
    // log-head poster would, lands on `LogHeads` as the assignment's heartbeat, binding it under the epoch.
    let heads = heads_rpc(&chain, contracts.log_heads, &copy.with_extension("heads"));
    let signed_secs = chain.latest_timestamp().await + 1;
    chain.mine_at(signed_secs).await;
    let released = Released { head: Head { seq, link: sealed.prefix }, stamp: sealed.stamp, past: None };
    let keys = (release, assignment.generation);
    let enclave = (key2.as_ref(), chain.vault, 2);
    let signed_head = enclave_head(&heads, keys, released, signed_secs as Millis * 1000, enclave).await;
    let (head, signature, pq_signature) = (abi(&signed_head.0), signed_head.1.clone(), signed_head.2.clone());
    let heartbeat = postV2Call { head, signature, pqSignature: pq_signature };
    chain.send(chain.accounts[5], contracts.log_heads, heartbeat.abi_encode()).await;
    let bound = boundUnderCall { turn, position: assignment.position, epoch: 2 };
    assert!(chain.view(contracts.log_heads, bound).await, "the heartbeat binds the assignment under epoch 2");

    // 3. A watcher's proof of the posted checkpoint against the node's own seal, an ECDSA half alone, strikes epoch 2.
    let bond = chain.view(chain.staking, lockedBondCall { candidate: members.accounts[x] }).await;
    assert_eq!(bond, monkey(BOND));
    let (watcher, watcher_to) = (chain.impersonated("the watcher").await, recipient("the watcher's recipient"));
    let receipt = prove(&chain, watcher, (&checkpoint(&forged), &seal(&sealed)), watcher_to).await;
    let struck = event::<CheckpointsStruck>(&receipt);
    assert!(struck.epoch == 2 && struck.hasCheckpoint, "the strike leaves the vault a checkpoint");
    assert_eq!(struck.signer, Address::from(key2.address()), "the strike names the struck epoch's signer");
    assert_eq!(struck.retired, Address::from(key2.address()), "the strike retires that signer and pauses the vault");
    let (first, refused, latest) = (struck.firstSeq, struck.refused, struck.latestSeq);
    assert!(refused >= 2 && first <= parent.0 && latest < first, "refused {refused} from {first}, latest {latest}");
    let retired = event::<SignerRetired>(&receipt);
    assert_eq!((retired.signer, retired.signerEpoch), (Address::from(key2.address()), 2));
    let proven = event::<EquivocationProven>(&receipt);
    assert!(!proven.hybrid && proven.member.is_zero() && proven.taken.is_zero(), "an ECDSA half names no one");
    assert_eq!(chain.view(chain.vault, latestSeqCall {}).await, latest);
    assert_eq!(chain.view(store, checkpointEpochAtCall { seq: latest }).await, 1);
    assert!(latest >= covering, "the vault keeps the checkpoint the paid withdrawal proved against");
    assert!(!chain.view(store, hasCheckpointAtCall { seq }).await, "the forged checkpoint is refused");
    assert_eq!(chain.view(chain.vault, struckEpochCall {}).await, 2);
    assert!(chain.view(store, epochStruckCall { epoch: 2 }).await);
    assert!(chain.view(store, strikePausedCall {}).await, "payments pause");
    assert_eq!(chain.view(chain.vault, signerEpochCall {}).await, 3, "the strike promoted at once");
    let y = installed(&chain, &members).await;
    assert_ne!(y, x, "the promotion passes over the member that held epoch 2's keys");
    assert!(chain.view(chain.monkey, balanceOfCall { account: watcher_to }).await.is_zero());
    assert_eq!(chain.view(chain.staking, lockedBondCall { candidate: members.accounts[x] }).await, bond);
    // Even naming the epoch in force, a withdrawal against the forged checkpoint finds no checkpoint there.
    theft.withdrawal.signerEpoch = 3;
    let reverted = chain.reverted(thief, chain.vault, theft.abi_encode()).await;
    assert_eq!(reverted.as_ref(), UnknownCheckpoint {}.abi_encode().as_slice());
    println!(
        "PASS: an ECDSA-only proof struck epoch 2: {refused} checkpoints refused from seq {first}, the latest back to \
         epoch 1's {latest}, the signer retired, payments paused, {} promoted in epoch 3, nothing paid",
        NAMES[y]
    );

    // 4. The signed checkpoint against the head, both hybrid, names member x. A copier sends the prover's proof in the
    //    block after the prover's commitment, ahead of it, under a commitment of its own from that same block.
    let (a, b) = (checkpoint(&forged), artefacts::head(&signed_head, 2));
    let (prover, prover_to) = (chain.impersonated("the prover").await, recipient("the prover's recipient"));
    let (copier, copier_to) = (chain.impersonated("the copier").await, recipient("the copier's recipient"));
    let commitment = artefacts::commitment(&chain, &a, &b, prover_to).await;
    artefacts::send(&chain, prover, chain.dispute_fault_proof, commitCall { commitment }.abi_encode()).await;
    let copied = artefacts::commitment(&chain, &a, &b, copier_to).await;
    let fault_proof = chain.dispute_fault_proof;
    let supply = chain.view(chain.monkey, totalSupplyCall {}).await;
    chain.automine(false).await;
    let sent = [
        send_pending(&chain, copier, fault_proof, commitCall { commitment: copied }.abi_encode()).await,
        send_pending(&chain, copier, fault_proof, strike_call(&a, &b, copier_to)).await,
        send_pending(&chain, prover, fault_proof, strike_call(&a, &b, prover_to)).await,
    ];
    chain.automine(true).await;
    let mut receipts = Vec::new();
    for hash in sent {
        receipts.push(artefacts::receipt(&chain, hash).await);
    }
    assert!(receipts.iter().all(|mined| mined.status() && mined.block_number == receipts[0].block_number));
    assert!(receipts[1].transaction_index < receipts[2].transaction_index, "the copier's strike comes first");
    let copied = event::<EquivocationProven>(&receipts[1]);
    assert!(copied.hybrid && copied.member == members.accounts[x], "the hybrid pair names {}", NAMES[x]);
    assert!(copied.recipient.is_zero() && copied.taken.is_zero(), "the copier's commitment is from its own block");
    assert!(chain.view(chain.monkey, balanceOfCall { account: copier_to }).await.is_zero());
    let proven = event::<EquivocationProven>(&receipts[2]);
    assert_eq!((proven.member, proven.recipient, proven.taken), (members.accounts[x], prover_to, bond));
    let reward = reward_of(bond);
    let kept = chain.view(chain.monkey, balanceOfCall { account: fault_proof }).await;
    assert_eq!(kept, bond, "the reward and the held share");
    let hold = chain.view(fault_proof, holdOfCall { holdId: U256::from(1) }).await;
    assert_eq!((hold.member, hold.epoch, U256::from(hold.amount)), (members.accounts[x], 2, bond - reward), "{hold:?}");
    assert_eq!(chain.view(chain.monkey, totalSupplyCall {}).await, supply, "nothing burned while it is held");
    assert!(chain.view(chain.staking, lockedBondCall { candidate: members.accounts[x] }).await.is_zero());
    let (late, late_to) = (chain.impersonated("a later prover").await, recipient("the later prover's recipient"));
    let receipt = prove(&chain, late, (&a, &b), late_to).await;
    let later = event::<EquivocationProven>(&receipt);
    assert!(later.recipient.is_zero() && later.taken.is_zero(), "a later commitment takes nothing over");
    let again = artefacts::send(&chain, copier, fault_proof, strike_call(&a, &b, copier_to)).await;
    assert!(event::<EquivocationProven>(&again).recipient.is_zero(), "the copier's commitment is the later");
    println!(
        "PASS: the hybrid proof named {}: the copier ahead of it claimed nothing, the prover's claim slashed the whole \
         {BOND} MONKEY self-bond, held half for an appeal and kept the rest as epoch 2's reward, and neither a later \
         proof nor the copier's took it over",
        NAMES[x]
    );

    // 5. The node resumes under epoch 3's key, cut back to the vault's checkpoint with the rollback kept first.
    let (mut node, kept) = node.take_over(&chain, members.standbys[y].clone()).await;
    assert_eq!(kept.map(|kept| kept.checkpoint_seq), Some(latest), "the takeover's cut kept the rollback");
    node.wait("the rollback to record", |e| e.rollback().is_some()).await;
    let rollback = node.query(|e| e.rollback().cloned()).await.expect("a rollback");
    assert_eq!(rollback.checkpoint_seq, latest, "the log resumes from the vault's checkpoint");
    let pre_open = node.query(|e| e.markets().values().all(|market| market.pre_open.is_some())).await;
    assert!(pre_open, "every market is in its pre-open window");
    let (status, notice) = node.get("/v1/notice").await;
    assert_eq!(status, StatusCode::OK, "{notice}");
    assert_eq!(notice["rollback"]["checkpoint_seq"], json!(latest), "{notice}");
    let resumed = copy.with_extension("resumed");
    node = node.restart_with(&chain, |dir| crate::test_support::copy_dir(dir, &resumed)).await;
    let first = crate::test_support::log_entries(&resumed)
        .into_iter()
        .find_map(|entry| match entry {
            crate::log::LogEntry::Command(command) if command.sequenced.seq > latest => Some(command),
            _ => None,
        })
        .expect("a command after the checkpoint");
    assert!(matches!(first.sequenced.cmd, Command::ResumeAfterRollback(_)), "{:?}", first.sequenced.cmd);
    assert!(first.events.iter().flatten().any(|event| matches!(event, Event::RolledBack(_))), "{:?}", first.events);
    println!(
        "PASS: the node resumed under epoch 3's key from checkpoint {latest}, its first command the rollback, every \
         market in its pre-open window and the notice naming it"
    );

    // 6. The paid withdrawal is not paid again.
    let used = usedNoncesCall { account: paid.account, nonce: paid.nonce };
    assert!(chain.view(chain.vault, used).await);
    let mut claims = vec![paid.claim.clone()];
    claims.extend(payout::reissued(&node, &paid).await);
    for claim in &claims {
        let reverted = chain.reverted(chain.accounts[1], chain.vault, claim.abi_encode()).await;
        assert_eq!(reverted.as_ref(), WithdrawalAlreadyPaid {}.abi_encode().as_slice());
    }
    let reissued =
        if claims.len() > 1 { "as does the new node's authorization" } else { "and the new node issues none" };
    println!("PASS: the paid withdrawal's nonce is used: its claim reverts WithdrawalAlreadyPaid, {reissued}");

    // 7. The pause lifts once epoch 3's first checkpoint has passed its window.
    let posted_at = wait_for("epoch 3's first checkpoint on the vault", async {
        loop {
            let latest = chain.view(chain.vault, latestSeqCall {}).await;
            if chain.view(store, checkpointEpochAtCall { seq: latest }).await == 3 {
                break latest;
            }
            super::tick(&mut node, 1, 100).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert!(chain.view(store, strikePausedCall {}).await, "inside its window the pause holds");
    let opens = chain.view(store, payableFromCall { seq: posted_at }).await;
    chain.mine_at(opens.to::<u64>() + 1).await;
    assert!(!chain.view(store, strikePausedCall {}).await, "past its window the pause lifts");
    let settled = artefacts::send(&chain, chain.accounts[6], fault_proof, settleCall { epoch: 2 }.abi_encode()).await;
    assert!(settled.status());
    assert_eq!(chain.view(chain.monkey, balanceOfCall { account: prover_to }).await, reward_of(bond));
    assert!(chain.view(chain.monkey, balanceOfCall { account: copier_to }).await.is_zero());
    println!(
        "PASS: payments stayed paused until epoch 3's first checkpoint, {posted_at}, passed its window, and epoch 2's \
         reward paid the prover's recipient the half of the {BOND} MONKEY self-bond that is not held"
    );

    // 8. Two seals epoch 3's key signs at one seq strike epoch 3, the epoch the node runs under, with no checkpoint
    //    posted against it, so the node's worker still runs: it reads the strike and the API refuses client requests.
    let key3 = members.standbys[y].clone();
    let at = chain.view(chain.vault, latestSeqCall {}).await + 1;
    let one = artefacts::forged_seal(&chain, &key3, (at, 3), keccak256(b"one history"));
    let two = artefacts::forged_seal(&chain, &key3, (at, 3), keccak256(b"another history"));
    let receipt = artefacts::send(&chain, chain.accounts[6], fault_proof, strike_call(&one, &two, Address::ZERO)).await;
    let struck = event::<CheckpointsStruck>(&receipt);
    assert_eq!((struck.epoch, struck.retired), (3, Address::from(key3.address())), "the node's key retired");
    wait_for("the node to refuse client requests", async {
        loop {
            let (status, body) = node.post("/v1/orders", json!({})).await;
            if status == StatusCode::SERVICE_UNAVAILABLE {
                assert!(body.to_string().contains("struck this node's checkpoints"), "{body}");
                break;
            }
            super::tick(&mut node, 1, 100).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    println!("PASS: a strike of epoch 3 retired the node's key, and the node refuses client requests");
}

/// Replays the stopped copy of the node's log in `dir` as a start under `key`, epoch 2's, replays it: the checkpoints
/// earlier keys signed taken as the vault records them, anchored at the vault's latest checkpoint.
async fn replay_copy(chain: &Chain, dir: &std::path::Path, key: &EnclaveKey) -> crate::sequencer::Replayed {
    let (seq, root) =
        (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    let parent = crate::log::CheckpointParent { has_checkpoint: true, seq, root };
    let domain = crate::log::CheckpointDomain { chain_id: 31337, vault: AccountId(chain.vault.into()) };
    let authorities = super::super::node::earlier_signers(chain, dir).await;
    let trusted = (AccountId(key.address()), &crate::sequencer::Identities::new());
    let seals = crate::log::SealChecks::RunEnds;
    crate::sequencer::replay_path_with_authorities(dir, domain, trusted, parent, authorities, seals)
        .expect("the copy replays")
}

/// Witnesses the heartbeat rule's misses on `schedule` and promotes, as a liveness caller does past a turn no head
/// took: the index of the member whose standby key the vault's signer now is.
async fn promote_untaken(chain: &Chain, schedule: Address, members: &stage::Members) -> usize {
    let start = chain.latest_timestamp().await;
    let slot = RULE.0;
    for k in 1..=u64::from(RULE.2) {
        chain.mine_at((start / slot + k) * slot + 5).await;
        chain.send(chain.accounts[6], schedule, witnessCall {}.abi_encode()).await;
    }
    chain.mine_at((start / slot + u64::from(RULE.2) + 1) * slot + 5).await;
    chain.send(chain.accounts[6], schedule, promoteCall {}.abi_encode()).await;
    installed(chain, members).await
}

/// The index of the member whose standby key the vault's signer is.
async fn installed(chain: &Chain, members: &stage::Members) -> usize {
    let signer = chain.view(chain.vault, checkpointSignerCall {}).await;
    members.standbys.iter().position(|key| Address::from(key.address()) == signer).expect("a member's standby key")
}

/// Commits to the proof `a` and `b` paying `recipient` from `prover`, then strikes with it from the next block.
async fn prove(
    chain: &Chain,
    prover: Address,
    (a, b): (&Artefact, &Artefact),
    recipient: Address,
) -> TransactionReceipt {
    let commitment = artefacts::commitment(chain, a, b, recipient).await;
    artefacts::send(chain, prover, chain.dispute_fault_proof, commitCall { commitment }.abi_encode()).await;
    artefacts::send(chain, prover, chain.dispute_fault_proof, strike_call(a, b, recipient)).await
}

/// Returns what the earliest committed prover is paid of a slashed self-bond `bond`. That is the part the deployment's
/// share leaves unheld, with the held share rounded up as `BondHolds` rounds it.
fn reward_of(bond: U256) -> U256 {
    let held = (bond * U256::from(BOND_BURN_BPS) + U256::from(9_999)) / U256::from(10_000);
    bond - held
}

/// The first `E` event `receipt` holds.
fn event<E: SolEvent>(receipt: &TransactionReceipt) -> E {
    let found = receipt.inner.logs().iter().find_map(|log| E::decode_log(&log.inner).ok());
    found.map(|log| log.data).unwrap_or_else(|| panic!("no {} in the receipt", E::SIGNATURE))
}

/// An address no key is held for, named by `seed`: a proof's recipient.
fn recipient(seed: &str) -> Address {
    Address::from_slice(&keccak256(seed.as_bytes())[12..])
}
