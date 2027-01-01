//! The availability scenario's gap steps: a watcher's copy that nothing else served a range takes it from chain, and
//! `engine replay` over the node's log without the range's whole segments takes it from the watcher's files and from
//! chain, each through the checkpoint entry the node withheld at the range's end.

use std::path::Path;

use alloy::primitives::{Address, B256};
use engine_core::types::AccountId;

use super::{Chain, Node, Watcher, custody, latestSeqCall, tick};
use crate::availability::gaps::GapLog;
use crate::checkpoints::store::checkpointAtCall;
use crate::log::{CheckpointDomain, LogReader, MANIFEST, Offset, SealChecks, SegmentInfo};
use crate::sequencer::replay::Gap;
use crate::sequencer::{replay_path_expecting, replay_path_filling};
use crate::standby::Follower;
use crate::test_support::{SEGMENT_COMMANDS, cut_after_checkpoint, published_manifest, scratch_dir, wait_for};

/// Ticks the node until the vault holds a checkpoint after `later`, and returns its seq.
pub(super) async fn next_checkpoint(chain: &Chain, node: &mut Node, later: u64) -> u64 {
    wait_for("a checkpoint after the published range", async {
        loop {
            let latest = chain.view(chain.vault, latestSeqCall {}).await;
            if latest > later {
                break latest;
            }
            tick(node).await;
        }
    })
    .await
}

/// A watcher's copy that holds the node's log through the checkpoint before the range `first` to `later` takes the
/// range from what the watcher read back, then the node's entries after it through its checkpoint at `after`, without
/// the checkpoint entry and journal the node withheld at `later`: the replica's root is the vault's at both, and the
/// copy opens again through its gap.
pub(super) async fn copy_fills(
    (chain, store): (&Chain, Address),
    (node, watcher): (&Node, &Watcher),
    signer: AccountId,
    (first, later, after): (u64, u64, u64),
) {
    let root = async |seq| chain.view(store, checkpointAtCall { seq }).await.root;
    let base = scratch_dir("availability-gap-copy");
    let copy = base.join("copy");
    copy_files(&node.dir, &copy);
    cut_after_checkpoint(&copy, first - 1);
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let open = || Follower::open(&copy, SEGMENT_COMMANDS, domain, signer, [signer].into(), None, |_| {});
    let mut follower = tokio::task::block_in_place(open).expect("the copy opens");
    let gaps = base.join("gaps.json");
    follower.fill_gaps_into(GapLog::open(&gaps).expect("the gap file opens")).expect("the copy keeps its gaps");
    let range = watcher.ranges.from(first).expect("the watcher holds the range");
    assert!(follower.fill(&range).expect("the copy takes the range"), "the copy takes the range");
    assert_eq!(follower.tip().map(|(seq, _)| seq), Some(later));
    assert_eq!(follower.state_root(), root(later).await, "the replica's root through the gap is the vault's");
    let tail = entries_after(&node.dir, later, after);
    let taken = tokio::task::block_in_place(|| follower.take_tail(Offset { seq: later, index: 0 }, &tail))
        .expect("the copy takes the node's later entries");
    assert_eq!(follower.tip().map(|(seq, _)| seq), Some(after));
    assert_eq!(follower.state_root(), root(after).await, "the replica's root after the gap is the vault's");
    let (tip, state) = (follower.tip(), follower.state_root());
    drop(follower);
    let spans = GapLog::open(&gaps).expect("the gap file opens").spans(Some(after));
    assert_eq!(spans, [(first, later)], "the copy recorded its gap");
    let reopen = || {
        Follower::open_with_gaps(
            (&copy, SEGMENT_COMMANDS, crate::log::ReplayWorkers::available()),
            (domain, signer, [signer].into()),
            (None, None, None, None, Vec::new(), None),
            (None, &[]),
            None,
            |_| Ok(()),
            &spans,
        )
    };
    let mut reopened = tokio::task::block_in_place(reopen).expect("the copy opens again through its gap");
    assert_eq!((reopened.tip(), reopened.state_root()), (tip, state), "the copy opens again to the same state");
    println!(
        "PASS: the watcher's copy took seqs {first} to {later} from chain and {taken} later entries without the \
         checkpoint entry at {later}; its roots are the vault's at {later} and {after}"
    );
}

/// `engine replay` over the node's log without the whole segments of the range `first` to `later`, which end with the
/// checkpoint entry at `later`: the log alone does not replay, and with the range from the watcher's files or read from
/// chain, as `--published` and `--custody-config` give it, it replays to the whole log's state, naming the gap.
pub(super) async fn replay_fills(
    (chain, contracts): (&Chain, super::super::chain::AvailabilityContracts),
    (node, watcher): (&Node, &Watcher),
    signer: AccountId,
    (first, later): (u64, u64),
) {
    let base = scratch_dir("availability-gap-replay");
    let (whole, withheld) = (base.join("whole"), base.join("withheld"));
    copy_files(&node.dir, &whole);
    copy_files(&whole, &withheld);
    let start = withhold_segments(&withheld, first, later);
    let domain = Some(CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) });
    let identities = Default::default();
    let replay = |dir: &Path, fill| {
        tokio::task::block_in_place(|| {
            replay_path_filling(dir, domain, Some(signer), SealChecks::RunEnds, &identities, fill)
        })
    };
    let mut expected = tokio::task::block_in_place(|| {
        replay_path_expecting(&whole, domain, Some(signer), SealChecks::RunEnds, &identities)
    })
    .expect("the whole log replays");
    let expected = (expected.engine.last_seq(), B256::from(expected.engine.state_root()));
    let alone = replay(&withheld, Vec::new()).err().expect("the log alone lacks the range's commands");
    println!("PASS: the log without seqs {start} to {later} does not replay alone: {alone:#}");
    let gap = Gap { first: start, last: later, checkpoints: vec![later], unsigned: 0 };

    let files = crate::availability::published::read_dir(&watcher.dir.join("published")).expect("the watcher's files");
    let mut replayed = replay(&withheld, files).expect("the log replays with the watcher's files");
    assert_eq!((replayed.engine.last_seq(), B256::from(replayed.engine.state_root())), expected);
    assert_eq!(replayed.gaps, std::slice::from_ref(&gap), "the replay names the gap and the checkpoint entry it lacks");

    let mut cfg = crate::test_support::dev_config();
    cfg.custody = custody(chain, node);
    cfg.custody.provider = crate::config::CustodyProvider::Evm;
    let checkpoints = format!(
        "rpc_url = {:?}\nrelayer = '{:#x}'\nretry_interval = '40ms'\nrpc_timeout = '5s'",
        chain.url, chain.accounts[9]
    );
    cfg.checkpoints = Some(toml::from_str(&checkpoints).expect("a checkpoints section"));
    let section = |contract: Address| format!("contract = '{contract:#x}'\nrelayer = '{:#x}'", chain.accounts[8]);
    cfg.availability = Some(toml::from_str(&section(contracts.availability)).expect("an availability section"));
    cfg.log_heads = Some(toml::from_str(&section(contracts.log_heads)).expect("a log heads section"));
    let ranges = crate::replay_audit::published_on_chain(&cfg).await.expect("the ranges published on chain");
    assert_eq!(ranges.iter().map(|range| (range.first_seq, range.last_seq())).collect::<Vec<_>>(), [(first, later)]);
    let mut replayed = crate::replay_audit::replay_path_with_custody_filling(
        &withheld,
        &cfg,
        (signer, &identities),
        (SealChecks::RunEnds, ranges),
    )
    .await
    .expect("the log replays with the ranges read from chain");
    assert_eq!((replayed.engine.last_seq(), B256::from(replayed.engine.state_root())), expected);
    assert_eq!(replayed.gaps, std::slice::from_ref(&gap), "the replay from chain names the same gap");
    println!("PASS: the log without seqs {start} to {later} replays from the watcher's files and from chain: {gap}");
}

/// Copies every file of the log in `from` into `to`.
pub(super) fn copy_files(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for file in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        if file.file_type().unwrap().is_file() {
            std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
        }
    }
}

/// The entries of the log in `dir` after every entry at `later` through those at `after`, as the stream gives them,
/// one JSON line each: what the node serves a copy whose last command is at `later`, without the checkpoint entry and
/// journal at `later` it withheld with the range.
fn entries_after(dir: &Path, later: u64, after: u64) -> Vec<u8> {
    let mut reader = LogReader::open(dir, Offset { seq: later + 1, index: 0 }, published_manifest(dir)).unwrap();
    let mut lines = Vec::new();
    while let Some((offset, entry)) = reader.next_entry().unwrap() {
        if offset.seq > after {
            break;
        }
        lines.extend(serde_json::to_vec(&entry).unwrap());
        lines.push(b'\n');
    }
    lines
}

/// Removes from the log in `dir` the segments whose commands all lie in `first..=last`, keeping their listings, as a
/// copy of an operator's archive that withholds them lacks them, and returns the first seq they held. The last of them
/// ends at `last`, with its checkpoint entry: the node's segments hold `SEGMENT_COMMANDS` commands each from seq 0, and
/// the scenario's checkpoint ends one.
fn withhold_segments(dir: &Path, first: u64, last: u64) -> u64 {
    let listed = std::fs::read_to_string(dir.join(MANIFEST)).unwrap();
    let mut withheld = Vec::new();
    for line in listed.lines() {
        let segment: SegmentInfo = serde_json::from_str(line).unwrap();
        if first <= segment.first_seq && segment.last_seq <= last {
            std::fs::remove_file(dir.join(&segment.file)).unwrap();
            withheld.push((segment.first_seq, segment.last_seq));
        }
    }
    assert_eq!(withheld.last().map(|(_, end)| *end), Some(last), "whole segments end at the range's checkpoint");
    withheld[0].0
}
