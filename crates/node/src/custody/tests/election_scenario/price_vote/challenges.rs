//! The scenario's quotes and challenges: a BTC-USD price the node sequences from Coinbase and Kraken, the checkpoint the
//! vault holds over it, and a challenge of its Coinbase quote, which the voter must read back from `challengeOf` as the
//! contract's `Challenged` event and the store's record name it.

use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use engine_core::command::Command;
use engine_core::price::SourceQuote;
use engine_core::types::MarketId;

use super::super::availability::tick;
use super::super::chain::Chain;
use super::super::chain::price_vote::PERIOD_SECS;
use super::super::node::Node;
use crate::checkpoints::store::{checkpointAtCall, parentOfCall};
use crate::clock::Clock;
use crate::log::LogEntry;
use crate::test_support::{log_entries, wait_for};
use crate::vote::chain::{Challenge, OPEN, Opening, Quote, Tally, challengeOfCall, escrowCall};

// The vote's calls and event the scenario makes and reads, and the views of the vault, its store, the holds, the
// escrow, the staking contract and the tokens it checks, as `contracts/src/` declares them.
sol! {
    #[derive(Debug, PartialEq, Eq)]
    struct Named { uint64 seq; uint32 market; string source; string mid; uint64 ts; string contractCode; }
    function challenge(uint64 checkpointSeq, Named quote, uint256 expectedRules, uint256 maxBond)
        external
        returns (uint256 id);
    function rulesVersion() external view returns (uint256);
    event Challenged(
        uint256 indexed id,
        uint64 indexed checkpointSeq,
        address indexed challenger,
        Named quote,
        uint256 bondId,
        uint256 bond,
        uint256 rulesVersion,
        uint64 snapshotBlock,
        uint64 commitEnds,
        uint64 revealEnds
    );
    function subjectOf(uint64 epoch, Named quote) external pure returns (bytes32);
    function holdsAt(uint64 seq) external view returns (uint256);
    function claimable(address recipient) external view returns (uint256);
    function bondOf(uint8 kind) external view returns (uint256);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
    function latestSeq() external view returns (uint64);
    function checkpointSigner() external view returns (address);
    function totalDeposited() external view returns (uint256);
    function balanceOf(address account) external view returns (uint256);
    function stakes(address account) external view returns (uint256);
    function reserved(address account) external view returns (uint256);
}

/// The market the scenario prices: BTC-USD, listed as crypto in the dev genesis.
const BTC: MarketId = 1;
/// The escrow's kind of a price bond.
pub(super) const PRICE: u8 = 1;

/// Sequences a BTC-USD price at `mid` from Coinbase and Kraken, two minutes on, so its reference window holds no
/// earlier quote's, and returns its Coinbase quote as a challenge names it.
pub(super) async fn price(node: &mut Node, mid: &str) -> Named {
    let ts = node.clock.now_ms() + 120_000;
    node.advance_to(ts).await;
    let quotes = ["coinbase", "kraken"].map(|source| SourceQuote {
        source: source.into(),
        mid: mid.parse().expect("a mid"),
        ts,
        contract: None,
    });
    node.submit(Command::Prices { market: BTC, quotes: quotes.to_vec() }).await;
    // The node answers once the command is durable in its log.
    let seq = log_entries(&node.dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Command(command) if matches!(&command.sequenced.cmd, Command::Prices { .. }) => {
                (command.sequenced.ts == ts).then_some(command.sequenced.seq)
            }
            _ => None,
        })
        .expect("the log holds the price");
    let ts = u64::try_from(ts).expect("a time after the epoch");
    Named { seq, market: BTC, source: "coinbase".into(), mid: mid.into(), ts, contractCode: String::new() }
}

/// Ticks the node until the vault holds a checkpoint whose range holds command `seq`, and returns its seq: the first
/// checkpoint of the log at or after `seq` that the vault holds, whose parent there is before `seq`.
pub(super) async fn covering(chain: &Chain, node: &mut Node, seq: u64) -> u64 {
    let store = crate::checkpoints::store::address(engine_core::types::AccountId(chain.vault.into()));
    wait_for("a checkpoint over the quote", async {
        while chain.view(chain.vault, latestSeqCall {}).await < seq {
            tick(node).await;
        }
    })
    .await;
    for entry in log_entries(&node.dir) {
        let LogEntry::Checkpoint(checkpoint) = entry else { continue };
        if checkpoint.seq < seq || !chain.view(store, hasCheckpointAtCall { seq: checkpoint.seq }).await {
            continue;
        }
        let parent = chain.view(store, parentOfCall { seq: checkpoint.seq }).await;
        assert!(parent.parentSeq < seq, "the checkpoint at {} holds command {seq}", checkpoint.seq);
        return checkpoint.seq;
    }
    panic!("the vault holds no checkpoint of the log over command {seq}");
}

/// Has `challenger` challenge `quote` in the checkpoint at `checkpoint`, and checks the voter reads the challenge as
/// opened: `challengeOf`, decoded as the voter decodes it, is what the `Challenged` event, the block it landed in and
/// the store's record of the checkpoint say, under rule set 1, weighed over `total_weight`. Returns its id. The
/// challenge specifies the rule set version and the price bond that the challenger reads just before it sends.
pub(super) async fn open(
    chain: &Chain,
    (vote, challenger): (Address, Address),
    checkpoint: u64,
    quote: &Named,
    total_weight: U256,
) -> u64 {
    let rules = chain.view(vote, rulesVersionCall {}).await;
    let escrow = chain.view(vote, escrowCall {}).await;
    let bond = chain.view(escrow, bondOfCall { kind: PRICE }).await;
    let call = challengeCall { checkpointSeq: checkpoint, quote: quote.clone(), expectedRules: rules, maxBond: bond };
    let receipt = chain.send(challenger, vote, call.abi_encode()).await;
    let event = receipt
        .inner
        .logs()
        .iter()
        .find_map(|log| Challenged::decode_log(&log.inner).ok())
        .expect("the vote emits Challenged");
    let id = u64::try_from(event.id).expect("a challenge id");
    let block = receipt.block_number.expect("a mined challenge");
    let opened = chain.timestamp_at(&format!("{block:#x}")).await;
    let store = crate::checkpoints::store::address(engine_core::types::AccountId(chain.vault.into()));
    let record = chain.view(store, checkpointAtCall { seq: checkpoint }).await;
    let subject = subjectOfCall { epoch: record.epoch, quote: quote.clone() };
    let subject = chain.view(vote, subject).await;
    assert_eq!(event.quote, *quote, "the event names the quote challenged");
    assert_eq!(
        (event.snapshotBlock, event.commitEnds),
        (block - 1, opened + PERIOD_SECS),
        "the vote's snapshot and commit end"
    );
    let expected = Challenge {
        opening: Opening {
            challenger,
            checkpointSeq: checkpoint,
            status: OPEN,
            epoch: record.epoch,
            postedAt: record.postedAt,
            turn: record.turn,
            position: record.position,
            snapshotBlock: event.snapshotBlock,
            commitEnds: event.commitEnds,
            revealEnds: event.revealEnds,
            points: record.points,
            subject,
            staking: chain.staking,
            ..Opening::default()
        },
        tally: Tally {
            bondId: event.bondId,
            bond: event.bond,
            rulesVersion: event.rulesVersion,
            totalWeight: total_weight,
            ..Tally::default()
        },
        quote: Quote {
            seq: quote.seq,
            market: quote.market,
            source: quote.source.clone(),
            mid: quote.mid.clone(),
            ts: quote.ts,
            contractCode: quote.contractCode.clone(),
        },
    };
    assert_eq!(event.revealEnds, event.commitEnds + PERIOD_SECS, "the reveal's end");
    assert_eq!(event.rulesVersion, U256::from(1), "the first rule set");
    assert_eq!(challenge_of(chain, vote, id).await, expected, "the voter reads the challenge as it was opened");
    id
}

/// Challenge `id`, as the voter decodes it.
pub(super) async fn challenge_of(chain: &Chain, vote: Address, id: u64) -> Challenge {
    chain.view(vote, challengeOfCall { id: U256::from(id) }).await
}
