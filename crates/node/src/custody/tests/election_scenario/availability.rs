//! The availability dev scenario, which `scripts/dev-availability.sh` runs. On Anvil, the vault names its holds and an
//! `Availability` contract over a bond escrow at the interim bonds, with a ten-minute challenge window and a
//! thirty-minute deadline the scenario warps past, and a dev node posts its checkpoints there. A watcher's availability
//! part reads the chain through the custody quorum, as `engine watch` does, over a copy the scenario says holds the
//! node's log through a checkpoint, and bonds its challenges from a key of its own. It checks:
//! 1. a trader's withdrawal is approved and covered by a checkpoint past its window, and its authorization signed;
//! 2. the watcher challenges the first range of the node's later checkpoint, which its copy lacks, and the challenge
//!    holds it: the authorization against the earlier checkpoint pays while the later one is held;
//! 3. the node's availability responder publishes the range in several transactions, the hold ends, and the forfeited
//!    bond pays the relayer its gas and, with no member named, the rest;
//! 4. a second challenge of the same range is refused;
//! 5. the watcher reads the range back from the chain and keeps it, it is the node's log, and `engine replay
//!    --published`'s check holds the node's log to it;
//! 6. a watcher's copy that nothing else served the range takes it from chain, then the node's later entries without
//!    the checkpoint entry the node withheld at the range's end, and its roots are the vault's at that checkpoint and
//!    the next, and it opens again through its gap;
//! 7. `engine replay` over the node's log without the range's whole segments, which end with that checkpoint entry,
//!    does not replay alone, and replays to the whole log's state with the range from the watcher's files or read from
//!    chain, naming the gap and the missing checkpoint entry;
//! 8. the node in office stops answering right after the watcher challenges its newest checkpoint, and a member
//!    following a copy of its log publishes the range from a relayer of its own once a third of the deadline has
//!    passed: the hold ends and nothing is struck;
//! 9. a checkpoint the scenario forges with the node's key, over a history its log does not hold, is challenged by the
//!    watcher at four times the bond, since two challenges were lost, and goes unanswered; past its window the hold
//!    keeps it from giving a claim root, and once the deadline passes the watcher strikes it: the forged checkpoint is
//!    refused, the signer retired, and the watcher's bond returned.

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::{SolCall, SolError};
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::chain::{Chain, mintCall};
use super::faults::strike::payout;
use super::node::Node;
use crate::availability::chain::{Challenge, Endpoint, challengeCall, challengeOfCall};
use crate::availability::published::{Ranges, check_log};
use crate::availability::{LogSource, Responder};
use crate::checkpoints::store::{CheckpointCall, checkpointAtCall, postCheckpointCall};
use crate::clock::Clock;
use crate::config::{AvailabilitySection, CheckpointSection, CustodySection};
use crate::custody::{StandbyReader, WatchReader};
use crate::log::{CheckpointDomain, CheckpointParent, CheckpointV3, LogEntry};
use crate::tee::EnclaveKey;
use crate::test_support::{SEGMENT_COMMANDS, scratch_dir, wait_for};
use crate::watch::availability::{Account, AvailabilityWatch, ChallengerSection, CopyView, Posting, Watch};

mod copy;
mod gap;

// The reads and errors the scenario checks, as `contracts/src/` declares them.
sol! {
    function holdsAt(uint64 seq) external view returns (uint256);
    function claimable(address recipient) external view returns (uint256);
    function bondOf(uint8 kind) external view returns (uint256);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
    function latestSeq() external view returns (uint64);
    function latestRoot() external view returns (bytes32);
    function checkpointSigner() external view returns (address);
    function claimRoot(uint64 seq) external view returns (bytes32);
    error CheckpointHeld(uint64 seq, uint64 held);
    error RangePublished(uint64 seq, uint32 index);
}

/// The store's challenge window: ten minutes.
const WINDOW_SECS: u64 = 600;
/// What the challenge window of the checkpoint the watcher challenges must still hold: a minute, far more than its
/// polls take.
const OPEN_WINDOW_SECS: u64 = 60;
/// How many times the forged checkpoint is posted before the scenario gives up.
const FORGE_ATTEMPTS: u32 = 10;
/// The status of an open challenge.
const OPEN: u8 = 1;
/// The status of a challenge whose range was published.
const PUBLISHED: u8 = 2;
/// The status of a challenge that struck its checkpoint.
const STRUCK: u8 = 4;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-availability.sh runs it"]
async fn dev_scenario_a_challenged_range_is_published_and_an_unanswered_one_strikes() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let chain = Chain::start_with_availability(&signing, &deployer, WINDOW_SECS).await;
    let contracts = chain.availability.expect("the availability contracts");
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let relayer = chain.accounts[8];
    let custody = custody(&chain, &node);
    let mut watcher = Watcher::start(&chain, &custody, contracts).await;

    // 1. A withdrawal covered by a checkpoint past its window, its authorization signed but not yet claimed.
    let authorized = payout::authorize(&chain, &mut node, WINDOW_SECS).await;
    let earlier = authorized.claim.checkpointSeq;
    println!("PASS: a withdrawal is approved and its authorization signed against checkpoint {earlier}");

    // 2. The node posts a later checkpoint, whose first range the watcher's copy lacks: the watcher challenges it, and
    //    the challenge holds it.
    // A checkpoint whose first range holds several commands, so its publication takes several transactions, and a
    // whole log segment ending at it, which step 7 withholds: the node's segments hold `SEGMENT_COMMANDS` commands
    // each from seq 0. The node may have posted checkpoints past `earlier` before the authorization moved the chain past
    // its window. Those are past their own windows too, where no challenge opens, so the checkpoint must be one posted
    // since, with its window still open for the watcher's polls.
    let ends_segment = |seq: u64| (seq + 1).is_multiple_of(SEGMENT_COMMANDS);
    let later = wait_for("a later checkpoint over several commands", async {
        loop {
            let latest = chain.view(chain.vault, latestSeqCall {}).await;
            let over = |parent| latest >= parent + SEGMENT_COMMANDS;
            if latest > earlier && ends_segment(latest) && parent_in_log(&node.dir, latest).is_some_and(over) {
                let posted_at = chain.view(store, checkpointAtCall { seq: latest }).await.postedAt;
                if posted_at + WINDOW_SECS > chain.latest_timestamp().await + OPEN_WINDOW_SECS {
                    break latest;
                }
            }
            tick(&mut node).await;
        }
    })
    .await;
    let copy = CopyView { head: Some(earlier), dir: node.dir.clone(), manifest: node.state.manifest.clone() };
    watcher.step(&chain, store, &[earlier, later], &copy).await;
    let id = 1;
    let opened = challenge(&chain, contracts.availability, id).await;
    assert_eq!((opened.challenger, opened.seq, opened.index), (watcher.address, later, 0), "the watcher's challenge");
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: later }).await, U256::from(1));
    payout::claim(&chain, &authorized).await;
    println!("PASS: the watcher's challenge holds checkpoint {later}; the authorization against {earlier} paid");

    // 3. The node's responder publishes the range in several transactions, and the hold ends.
    let poster = LogSource::poster(node.dir.clone(), node.state.manifest.clone());
    let mut responder = responder(&chain, &custody, contracts, relayer, tokio::sync::watch::channel(Some(poster)).1);
    wait_for("the range published", async {
        loop {
            responder.step().await.unwrap_or_else(|e| println!("a poll failed: {e:#}"));
            if challenge(&chain, contracts.availability, id).await.status == PUBLISHED {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    let transactions = published_transactions(&chain, contracts.availability, id).await;
    assert!(transactions >= 2, "published in {transactions} transactions");
    assert_eq!(chain.view(contracts.holds, holdsAtCall { seq: later }).await, U256::ZERO);
    let paid = chain.view(contracts.escrow, claimableCall { recipient: relayer }).await;
    assert_eq!(paid, U256::from(super::chain::availability::BOND), "gas and, with no member named, the rest");
    println!("PASS: the node published the range in {transactions} transactions and the hold ended");

    // 4. A second challenge of the same range is rejected, though it specifies the current bond.
    let bond = chain.view(contracts.escrow, bondOfCall { kind: 0 }).await;
    let call = challengeCall { seq: later, index: 0, maxBond: bond }.abi_encode();
    let reverted = chain.reverted(watcher.address, contracts.availability, call).await;
    assert_eq!(reverted.as_ref(), RangePublished { seq: later, index: 0 }.abi_encode().as_slice());
    println!("PASS: a second challenge of the published range is refused");

    // 5. The watcher reads the range back and keeps it, it is the node's log, and the log holds to it.
    watcher.step(&chain, store, &[earlier, later], &copy).await;
    let published = challenge(&chain, contracts.availability, id).await;
    let range = published.firstSeq..=published.endSeq;
    assert_eq!(*range.end(), later, "the range ends at the checkpoint");
    let logged: Vec<_> = crate::test_support::log_entries(&node.dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if range.contains(&command.sequenced.seq) => Some(command),
            _ => None,
        })
        .collect();
    assert_eq!(logged.len() as u64, published.endSeq + 1 - published.firstSeq, "the log holds the whole range");
    for command in &logged {
        let kept = watcher.ranges.at(command.sequenced.seq).expect("the watcher holds the published command");
        assert_eq!(&kept, command, "the published command at seq {} is the log's", command.sequenced.seq);
    }
    assert_eq!(check_log(&node.dir, &watcher.dir.join("published")).unwrap(), logged.len());
    println!("PASS: the watcher read back the range, the node's log, {} commands", logged.len());

    // 6. A watcher's copy that nothing else served the range takes it from chain, and the node's later entries.
    let signer = AccountId(signing.address());
    let after = gap::next_checkpoint(&chain, &mut node, later).await;
    gap::copy_fills((&chain, store), (&node, &watcher), signer, (published.firstSeq, later, after)).await;

    // 7. `engine replay` over the node's log without the range's whole segments takes the range from the watcher's
    //    files and from chain.
    gap::replay_fills((&chain, contracts), (&node, &watcher), signer, (published.firstSeq, later)).await;

    // 8. The node in office stops answering, and a member's copy publishes the range.
    let held = (signer, &[earlier, later, after][..], after);
    let newest = copy::member_publishes((&chain, store, contracts), (&mut node, &mut watcher, &custody), held, 2).await;

    // 9. A forged checkpoint goes unanswered and strikes once the deadline passes.
    let forged = forge(&chain, &signing, store).await;
    let bond = chain.view(contracts.escrow, bondOfCall { kind: 0 }).await;
    assert_eq!(
        bond,
        U256::from(4 * super::chain::availability::BOND),
        "the two lost challenges doubled the bond twice"
    );
    let copy = CopyView { head: Some(newest), ..copy };
    let seqs = [earlier, later, after, newest, forged];
    watcher.step(&chain, store, &seqs, &copy).await;
    let forged_id = 3;
    assert_eq!(challenge(&chain, contracts.availability, forged_id).await.seq, forged, "the watcher's challenge");
    responder.step().await.unwrap();
    assert_eq!(challenge(&chain, contracts.availability, forged_id).await.status, OPEN, "the node cannot answer it");
    // Past the forged checkpoint's window, the hold alone keeps it from paying: a claim root is refused on it.
    chain.mine_at(chain.latest_timestamp().await + WINDOW_SECS + 1).await;
    let reverted = chain.reverted(chain.accounts[1], chain.vault, claimRootCall { seq: forged }.abi_encode()).await;
    assert_eq!(reverted.as_ref(), CheckpointHeld { seq: forged, held: forged }.abi_encode().as_slice());
    let due = challenge(&chain, contracts.availability, forged_id).await.dueAt;
    chain.mine_at(due).await;
    // The watcher strikes its own challenge, unanswered at the deadline.
    watcher.step(&chain, store, &seqs, &copy).await;
    assert_eq!(challenge(&chain, contracts.availability, forged_id).await.status, STRUCK);
    assert!(!chain.view(store, hasCheckpointAtCall { seq: forged }).await, "the forged checkpoint is refused");
    assert_eq!(chain.view(chain.vault, checkpointSignerCall {}).await, Address::ZERO, "the signer retired");
    let returned = chain.view(contracts.escrow, claimableCall { recipient: watcher.address }).await;
    assert_eq!(returned, bond, "the watcher's bond returned");
    println!(
        "PASS: a forged checkpoint went unanswered and the watcher struck it at the deadline; the signer is retired"
    );
}

/// The watcher's availability part, as `engine watch` runs it, over the custody quorum: its challenger key, funded with
/// ether and USDC, and the directory its published ranges are kept in.
struct Watcher {
    watch: Watch,
    reader: WatchReader,
    ranges: Ranges,
    dir: std::path::PathBuf,
    address: Address,
}

impl Watcher {
    async fn start(chain: &Chain, custody: &CustodySection, contracts: super::chain::AvailabilityContracts) -> Self {
        let dir = scratch_dir("availability-watcher");
        std::fs::create_dir_all(&dir).unwrap();
        let key = SigningKey::from_slice(&[0x5a; 32]).expect("the watcher's key");
        let address = Account::from_key(key.clone(), 31_337).address;
        let key_file = dir.join("challenger.key");
        std::fs::write(&key_file, hex::encode(key.to_bytes())).unwrap();
        chain.rpc("anvil_setBalance", json!([format!("{address:#x}"), "0x56bc75e2d63100000"])).await;
        let usdc = mintCall { to: address, amount: U256::from(100_000_000_000u64) }.abi_encode();
        chain.send(chain.accounts[0], chain.usdc, usdc).await;
        let cfg = AvailabilityWatch {
            contract: contracts.availability,
            grace: Duration::from_secs(1),
            challenger: Some(ChallengerSection { key_file }),
            responder: None,
        };
        let ranges = Ranges::default();
        let watch = Watch::open(&cfg, &dir, 31_337, ranges.clone()).expect("the watch opens");
        let reader = WatchReader::connect(custody, contracts.log_heads).expect("a reader");
        Self { watch, reader, ranges, dir, address }
    }

    /// Two polls over the checkpoints at `seqs` as the store records them, each at a block mined past each posting's
    /// grace and the last poll's, so a copy found short at the first is past its grace at the second.
    async fn step(&mut self, chain: &Chain, store: Address, seqs: &[u64], copy: &CopyView) {
        let mut postings = Vec::new();
        let mut newest = 0;
        for &seq in seqs {
            let record = chain.view(store, checkpointAtCall { seq }).await;
            newest = newest.max(record.postedAt);
            postings.push(Posting { seq, root: record.root, missing: true });
        }
        for _ in 0..2 {
            chain.mine_at((chain.latest_timestamp().await + 2).max(newest + 2)).await;
            let observed = self.reader.observe().await.expect("the agreed block");
            self.watch.step(&self.reader, (observed.at, observed.time), &postings, Some(copy)).await;
        }
    }
}

/// The custody section the node's readers take over the scenario chain.
pub(super) fn custody(chain: &Chain, node: &Node) -> CustodySection {
    let mut custody = super::node::setup::custody_section(chain, &node.dir, crate::test_support::dev_config().custody);
    custody.vault = format!("{:#x}", chain.vault);
    custody
}

/// One tick of the node, a second on.
pub(super) async fn tick(node: &mut Node) {
    let next = node.clock.now_ms() + 1_000;
    node.advance_to(next).await;
    node.submit(engine_core::command::Command::Tick).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
}

/// The parent's seq of the checkpoint the log in `dir` holds at `seq`, if it has one.
fn parent_in_log(dir: &std::path::Path, seq: u64) -> Option<u64> {
    crate::test_support::log_entries(dir).into_iter().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == seq => {
            checkpoint.parent.filter(|parent| parent.has_checkpoint).map(|parent| parent.seq)
        }
        _ => None,
    })
}

/// Challenge `id`.
async fn challenge(chain: &Chain, availability: Address, id: u64) -> Challenge {
    chain.view(availability, challengeOfCall { id: U256::from(id) }).await
}

/// An availability responder over the chain, answering from the log `fed` holds as its role says, as a node's
/// process-wide responder does, and publishing from `relayer` through Anvil's unlocked account. Its calls carry at
/// most 2,000 bytes of pieces, so a range of a few commands takes several transactions.
fn responder(
    chain: &Chain,
    custody: &CustodySection,
    contracts: super::chain::AvailabilityContracts,
    relayer: Address,
    fed: tokio::sync::watch::Receiver<Option<LogSource>>,
) -> Responder<StandbyReader, Endpoint> {
    let reader = StandbyReader::connect_named(custody, contracts.log_heads, "availability").expect("a reader");
    let checkpoints: CheckpointSection = toml::from_str(&format!(
        "rpc_url = {:?}\nrelayer = '{relayer:#x}'\nretry_interval = '40ms'\nrpc_timeout = '5s'",
        chain.url
    ))
    .unwrap();
    let section: AvailabilitySection =
        toml::from_str(&format!("contract = '{:#x}'\nrelayer = '{relayer:#x}'", contracts.availability)).unwrap();
    let endpoint = Endpoint::new(&checkpoints, &section, 31_337).expect("an endpoint");
    Responder::following(reader, endpoint, (section.contract, relayer), fed, Duration::from_millis(200))
        .with_call_bytes(2_000)
}

/// How many transactions published challenge `id`'s range, as its `PiecesPublished` logs count them.
async fn published_transactions(chain: &Chain, availability: Address, id: u64) -> usize {
    let topic = keccak256("PiecesPublished(uint256,address,uint64,uint32)");
    let filter = json!([{
        "address": format!("{availability:#x}"),
        "fromBlock": "0x0",
        "toBlock": "latest",
        "topics": [format!("{topic:#x}"), format!("{:#x}", B256::from(U256::from(id)))],
    }]);
    let logs = chain.rpc_result("eth_getLogs", filter).await;
    let hashes: std::collections::BTreeSet<&str> = logs
        .as_array()
        .expect("logs")
        .iter()
        .map(|log| log["transactionHash"].as_str().expect("a transaction hash"))
        .collect();
    hashes.len()
}

/// Posts a checkpoint signed with the node's key over a history its log does not hold, extending the vault's latest
/// a few seqs on, and returns its seq. The node keeps posting its own checkpoints, so one may land between the read of
/// the latest and the forged post, which then reverts: the post is made again over the new latest.
async fn forge(chain: &Chain, key: &EnclaveKey, store: Address) -> u64 {
    for _ in 0..FORGE_ATTEMPTS {
        let (seq, call) = forged(chain, key, store).await;
        let request = TransactionRequest::default().from(chain.accounts[2]).to(store).input(call.abi_encode().into());
        if crate::checkpoints::scenario::transact(&chain.provider, request).await.status() {
            return seq;
        }
    }
    panic!("the forged checkpoint did not land in {FORGE_ATTEMPTS} attempts");
}

/// The forged checkpoint over the vault's latest, and its seq.
async fn forged(chain: &Chain, key: &EnclaveKey, store: Address) -> (u64, postCheckpointCall) {
    let (parent_seq, parent_root) =
        (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    let parent_stamp = chain.view(store, checkpointAtCall { seq: parent_seq }).await.stamp;
    let seq = parent_seq + 5;
    let v3 = CheckpointV3 {
        prefix: keccak256(b"another history's prefix"),
        stamp: parent_stamp.max(chain.latest_timestamp().await * 1000),
        inputs: B256::ZERO,
        epoch: 1,
        assignment: Default::default(),
        seal_link: keccak256(b"another history's seal link"),
        points: keccak256(b"another history's points"),
    };
    let root = keccak256(b"another history's root");
    let parent = CheckpointParent { has_checkpoint: true, seq: parent_seq, root: parent_root };
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let signed = key.sign_checkpoint_v3(domain, seq, &root.0, parent, &v3).expect("both halves sign");
    let checkpoint = CheckpointCall {
        seq,
        root,
        hasParent: true,
        parentSeq: parent_seq,
        parentRoot: parent_root,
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
    (seq, call)
}
