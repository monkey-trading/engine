//! The lying logs the scenario feeds the node's sequencer, as its custody watcher would feed it mirrored commands,
//! while the custody quorum's proxies are paused so that watcher reads nothing; and the checkpoint over a log whose
//! deposits the node's own checkpoint gates refuse to sign, signed with the node's key as a node without those gates
//! would sign it.

use std::path::Path;

use alloy::primitives::{Address, B256, keccak256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol_types::{SolCall, SolEvent};
use engine_core::Fixed;
use engine_core::access::receipt_access_deposit;
use engine_core::command::Command;
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::eip712::deposit_screening_hash;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::inputs::{MirroredInput, ReceiptEvent};
use engine_core::types::AccountId;

use super::super::chain::Chain;
use super::super::node::Node;
use super::{hasCheckpointCall, latestSeqCall};
use crate::access::ScreeningRequest;
use crate::checkpoints::store::{CheckpointCall, checkpointAtCall, postCheckpointCall};
use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::{Assignment, CheckpointDomain, CheckpointParent, CheckpointV3, LogEntry};
use crate::tee::EnclaveKey;

alloy::sol! {
    event Staked(address indexed account, uint256 amount);
    function latestRoot() external view returns (bytes32);
}

/// Credits a deposit of `units` USDC base units for `account` that the vault never took, at the next deposit id,
/// finalises it and moves the custody frontier past it, as a custody watcher reading a fabricated event would: the
/// engine's deposit counter then counts one past the vault's. Returns the invented deposit's id.
pub(super) async fn credit_invented_deposit(chain: &Chain, node: &Node, account: Address, units: u64) -> u64 {
    let id = node.query(super::vault_count).await;
    // A block past the custody frontier the node's paused custody watcher last recorded: a receipt at or below it is
    // one the frontier has settled.
    chain.rpc("anvil_mine", serde_json::json!(["0x1"])).await;
    let (block, block_hash) = latest_block(chain).await;
    let payer = AccountId(chain.accounts[0].into());
    let receipt = DepositReceipt {
        block,
        block_hash,
        tx_hash: B256::repeat_byte(0xfa),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account: AccountId(account.into()) },
        amount: Fixed::from_raw(i128::from(units) * 1_000),
        event: Some(ReceiptEvent { time: chain.latest_timestamp().await, from: Some(payer) }),
    };
    let access = node.state.access.clone().expect("a posting node screens");
    let deposit = receipt_access_deposit(&receipt, Some(payer));
    let request = ScreeningRequest {
        request_hash: Some(deposit_screening_hash(&deposit)),
        account: Some(AccountId(account.into())),
        payer: Some(payer),
        peer: None,
    };
    let evidence = access.screen(&request).await;
    let credited =
        node.submit(Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(payer), evidence }).await;
    assert!(!credited.iter().any(|event| matches!(event, Event::CustodyDepositRejected { .. })), "{credited:?}");
    let reference = receipt.reference();
    let observed_at_seq = node.query(move |e| e.recorded_deposit(&reference).expect("credited").updated_at_seq).await;
    let finalise = DepositUpdate::Finalise { receipt, observed_at_seq };
    node.submit(Command::CustodyDeposit(Box::new(finalise))).await;
    let frontier = CustodyCheckpoint { block, block_hash, deposit_count: id + 1 };
    node.submit(Command::CustodyFinalised(frontier)).await;
    assert_eq!(node.query(super::vault_count).await, id + 1, "the engine counts the invented deposit");
    id
}

/// Has the engine count `counted`'s `Staked` event at the place `skipped`'s holds, the next in its count, so its
/// staking counter counts as many events as it would have, with another hash.
pub(super) async fn count_in_place_of(
    chain: &Chain,
    node: &Node,
    skipped: &TransactionReceipt,
    counted: &TransactionReceipt,
) {
    let before = node.query(super::staking_count).await;
    let (log, event) = counted
        .inner
        .logs()
        .iter()
        .find_map(|log| Staked::decode_log(&log.inner).ok().map(|event| (log.clone(), event.data)))
        .expect("a Staked event");
    let skipped_time = block_time(chain, skipped.block_number.expect("mined")).await;
    let time = block_time(chain, counted.block_number.expect("mined")).await;
    assert!(skipped_time <= time);
    let input = MirroredInput { index: before + 1, time };
    let chain_ref = format!("{}:{}", counted.transaction_hash, log.log_index.expect("an index"));
    let stake = Command::Stake {
        account: AccountId(event.account.into()),
        amount: TokenUnits(event.amount.to()),
        block: counted.block_number.expect("mined"),
        chain_ref,
        input: Some(input),
    };
    node.submit(stake).await;
    assert_eq!(node.query(super::staking_count).await, before + 1, "the engine counts the later event in its place");
}

/// Posts from a relayer, in order, the checkpoints the node signed into its log in `dir`, a stopped node's, that the
/// vault does not hold yet, as anyone may relay a signed checkpoint: the node's own checkpoint worker posts none over a
/// ledger its collateral check finds diverged. Where the node signed none at or past `lie`, the seq of the lie's last
/// command, as its checkpoint gates hold one over a receipt no canonical scan of its own read, one is signed with
/// `key`, the node's own, at the log's last command (`sign_last`). Returns the seq of the first checkpoint at or past
/// `lie`.
pub(super) async fn post_lie(chain: &Chain, dir: &Path, key: &EnclaveKey, lie: u64) -> u64 {
    let latest = chain.view(chain.vault, latestSeqCall {}).await;
    let signed: Vec<crate::log::Checkpoint> = crate::test_support::log_entries(dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .collect();
    let Some(first) = signed.iter().find(|checkpoint| checkpoint.seq >= lie).map(|checkpoint| checkpoint.seq) else {
        return sign_last(chain, dir, key).await;
    };
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    for checkpoint in signed.iter().filter(|checkpoint| checkpoint.seq > latest) {
        let call = crate::checkpoints::store::post_call(checkpoint).expect("a v3 checkpoint");
        chain.send(chain.accounts[8], store, call.abi_encode()).await;
    }
    assert!(chain.view(chain.vault, latestSeqCall {}).await >= first, "the vault holds the checkpoint over the lie");
    first
}

/// Signs, with `key`, the node's own, the v3 checkpoint at the last command of the node's log in `dir`, a stopped
/// node's, over the state its replay reaches there, extending the vault's latest checkpoint, and posts it from a
/// relayer: the checkpoint the node signs once its gates no longer hold it. Its root, prefix, stamp, inputs digest and
/// seal link are the log's, its points root a placeholder no check here reads. Returns its seq.
async fn sign_last(chain: &Chain, dir: &Path, key: &EnclaveKey) -> u64 {
    assert!(chain.view(chain.vault, hasCheckpointCall {}).await, "the vault holds the node's checkpoints");
    let parent = (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    let parent = CheckpointParent { has_checkpoint: true, seq: parent.0, root: parent.1 };
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let authorities = super::super::node::earlier_signers(chain, dir).await;
    let trusted = (AccountId(key.address()), &crate::sequencer::Identities::new());
    let mut replayed = crate::sequencer::replay_path_with_authorities(
        dir,
        domain,
        trusted,
        parent,
        authorities,
        crate::log::SealChecks::RunEnds,
    )
    .expect("the node's log replays");
    let seq = replayed.engine.last_seq().expect("the log holds commands");
    let root = B256::from(replayed.engine.state_root());
    let prefix = replayed.prefix_ring.prefix_at(seq).expect("the log holds the seq");
    // The seal chain's link at the command, walked from the last checkpoint entry before it.
    let (mut link, mut stamp) = (None, None);
    for entry in crate::test_support::log_entries(dir) {
        match entry {
            LogEntry::Checkpoint(checkpoint) => link = Some(checkpoint_link(&checkpoint).expect("a checkpoint link")),
            LogEntry::Command(command) => {
                link = link.map(|previous| command_link(previous, &command).expect("a command link"));
                if command.sequenced.seq == seq {
                    stamp = Some(command.sequenced.ts);
                    break;
                }
            }
            _ => {}
        }
    }
    let assignment = Assignment { turn: 0, position: 0, release: B256::ZERO, generation: 0 };
    let v3 = CheckpointV3 {
        prefix,
        stamp: u64::try_from(stamp.expect("the command's stamp")).expect("a stamp after 1970"),
        inputs: replayed.engine.inputs_digest(),
        epoch: 1,
        assignment,
        seal_link: link.expect("a checkpoint before the seq"),
        points: keccak256(b"the points the scenario leaves unchecked"),
    };
    let signed = key.sign_checkpoint_v3(domain, seq, &root.0, parent, &v3).expect("both halves sign");
    let checkpoint = CheckpointCall {
        seq,
        root,
        hasParent: true,
        parentSeq: parent.seq,
        parentRoot: parent.root,
        prefix: v3.prefix,
        stamp: v3.stamp,
        inputs: v3.inputs,
        epoch: 1,
        turn: 0,
        position: 0,
        release: B256::ZERO,
        generation: 0,
        sealLink: v3.seal_link,
        points: v3.points,
    };
    let pq = crate::log_heads::pq_bytes(&signed.pq).expect("an ML-DSA-65 half");
    let call = postCheckpointCall {
        checkpoint,
        signature: signed.ecdsa.parse().expect("an ECDSA half"),
        pqSignature: pq.into(),
    };
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    chain.send(chain.accounts[8], store, call.abi_encode()).await;
    assert_eq!(chain.view(store, checkpointAtCall { seq }).await.inputs, v3.inputs, "the vault holds it");
    seq
}

/// The latest block's number and hash.
async fn latest_block(chain: &Chain) -> (u64, B256) {
    let block: serde_json::Value =
        chain.provider.request("eth_getBlockByNumber", ("latest", false)).await.expect("a block read");
    let number = u64::from_str_radix(block["number"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    (number, block["hash"].as_str().unwrap().parse().unwrap())
}

/// The timestamp of block `number`.
async fn block_time(chain: &Chain, number: u64) -> u64 {
    let block: serde_json::Value =
        chain.provider.request("eth_getBlockByNumber", (format!("{number:#x}"), false)).await.expect("a block read");
    u64::from_str_radix(block["timestamp"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}
