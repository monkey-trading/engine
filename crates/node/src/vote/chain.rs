//! What the voter reads of `contracts/src/PriceVote.sol` and sends to it, through the watcher's custody quorum: the
//! challenges, every voter's commitment, the vote's terms, its checkpoint store, its bond escrow and the rule sets, each
//! voted at an agreed block or, before the voter stops following a challenge, at the final block; the voters a challenge's `Committed` events name; and its commit, reveal, resolve, close,
//! settle and claim calls, sent as the watcher's challenger sends its own (`watch::availability::call_counted`). Of the
//! bond escrow (`escrow`) it reads the USDC its claims credited it and sends the call that pays that out.

use std::collections::BTreeSet;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::custody::BlockRef;
use crate::watch::availability::chain::AvailabilityChain;

// The vote's reads and calls, as `contracts/src/PriceVote.sol` declares them, its enums as `uint8`.
sol! {
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Quote {
        uint64 seq;
        uint32 market;
        string source;
        string mid;
        uint64 ts;
        string contractCode;
    }

    // The contract's `Challenge` in three parts, as alloy's tuples stop at 24 fields: the first two are static, so
    // each encodes in place, and the three read as the contract's one struct does.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Opening {
        address challenger;
        uint64 checkpointSeq;
        uint8 status;
        uint8 outcome;
        bool quorum;
        uint64 epoch;
        uint64 postedAt;
        uint64 turn;
        uint16 position;
        uint64 snapshotBlock;
        uint64 commitEnds;
        uint64 revealEnds;
        bytes32 points;
        bytes32 subject;
        address staking;
        address member;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Tally {
        uint256 bondId;
        uint256 bond;
        uint256 rulesVersion;
        uint256 totalWeight;
        uint256 outside;
        uint256 inside;
        uint256 inconclusive;
        uint256 revealed;
        uint256 payoutWeight;
        uint256 forfeited;
        uint256 pool;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Challenge {
        Opening opening;
        Tally tally;
        Quote quote;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Vote {
        bytes32 commitment;
        uint256 counted;
        uint256 reserved;
        uint8 answer;
        bool settled;
        uint256 slashed;
        uint256 claimedMonkey;
        uint256 claimedUsdc;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Rules {
        uint32 window;
        uint16[8] toleranceBps;
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Terms {
        uint64 commit;
        uint64 reveal;
        uint16 quorumBps;
        uint16 slashBps;
    }

    function challengeCount() external view returns (uint256);
    function challengeOf(uint256 id) external view returns (Challenge memory);
    function voteOf(uint256 id, address voter) external view returns (Vote memory);
    function rulesOf(uint256 version) external view returns (Rules memory);
    function terms() external view returns (Terms memory);
    function store() external view returns (address);
    function escrow() external view returns (address);
    function commit(uint256 id, bytes32 commitment) external;
    function reveal(uint256 id, uint8 answer, bytes32 salt) external;
    function resolve(uint256 id) external;
    function close(uint256 id) external;
    function settle(uint256 id, address voter) external;
    function claim(uint256 id) external;
}

/// What the voter reads of `contracts/src/BondEscrow.sol` and sends to it: the USDC credited to a recipient, which a
/// claim in the vote credits, and the call that pays it out. Apart from the vote's calls, whose `claim` names a challenge.
pub(crate) mod escrow {
    alloy::sol! {
        function claimable(address recipient) external view returns (uint256);
        function claim(address recipient) external returns (uint256 amount);
    }
}

/// What the voter reads of `contracts/src/Staking.sol`: an account's weight at a block, which a challenge's snapshot
/// counts, to tell a commitment the chain refuses for want of weight from one it refuses for a passing cause.
pub(crate) mod staking {
    alloy::sol! {
        function weightAt(address account, uint256 blockNumber) external view returns (uint256);
    }
}

/// A challenge's `Status`: open, resolved, or closed because another dispute struck its checkpoint.
pub(crate) const OPEN: u8 = 1;
pub(crate) const RESOLVED: u8 = 2;
pub(crate) const CLOSED: u8 = 3;
/// A resolved challenge's `Outcome`.
pub(crate) const UPHELD: u8 = 1;
pub(crate) const REJECTED: u8 = 2;

/// A voter's answer, as the contract's `Answer` numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Answer {
    /// The quote lay more than its tolerance outside the reference range.
    Outside = 1,
    /// The quote lay within its tolerance of the range, or the log holds no such quote.
    Inside = 2,
    /// The quote cannot be judged.
    Inconclusive = 3,
}

/// The voter's chain access: the watcher's availability access (views, estimates, the account's nonce, fees, sends and
/// receipts), the latest agreed block, the final block and an account's balance.
pub(crate) trait VoteChain: AvailabilityChain {
    /// The latest block a strict majority of the providers agrees on, and its time in seconds.
    /// Error cases:
    /// - the providers serve another chain or hold no vault, or have no quorum on the block
    fn agreed(&self) -> impl Future<Output = anyhow::Result<(BlockRef, u64)>> + Send;

    /// The highest block a strict majority of the providers holds final, which no reorganisation undoes; none while
    /// the chain has no final block yet.
    /// Error cases:
    /// - no quorum on the final block
    fn finalized(&self) -> impl Future<Output = anyhow::Result<Option<BlockRef>>> + Send;

    /// The ether balance of `account` at the agreed block `at`, voted.
    /// Error cases:
    /// - no quorum
    fn balance(&self, at: BlockRef, account: Address) -> impl Future<Output = anyhow::Result<U256>> + Send;

    /// Every voter a provider shows committing in challenge `id` at `contract` (`Committed`), read from block `from`
    /// to the first whose time reaches `until`, the commit window's end, and no further than block `to`: each the caller
    /// checks by a voted read, so one honest provider is enough to find a voter, and the scan is complete once a strict
    /// majority of the providers read the window whole.
    /// Error cases:
    /// - no provider answers
    fn committers(
        &self,
        contract: Address,
        id: u64,
        blocks: (u64, u64, u64),
    ) -> impl Future<Output = anyhow::Result<Committers>> + Send;
}

/// The voters a challenge's `Committed` events name, and whether the scan was complete: a strict majority of the
/// providers read the whole commit window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Committers {
    pub voters: BTreeSet<Address>,
    pub complete: bool,
}

/// The view call `call` to the vote contract `to`, voted at the agreed block `at`.
/// Error cases:
/// - no quorum, or the answer does not decode
pub(crate) async fn read<C: SolCall>(
    chain: &impl VoteChain,
    at: BlockRef,
    to: Address,
    call: C,
) -> anyhow::Result<C::Return> {
    let out = chain.view(at, "price_vote", to, call.abi_encode().into()).await?;
    C::abi_decode_returns(&out).context("decoding a price vote read")
}

/// The commitment `voter` makes to `answer` in challenge `id` under `salt`, as `PriceVote.commitmentOf` computes it:
/// `keccak256(abi.encode(id, voter, uint8(answer), salt))`.
pub(crate) fn commitment_of(id: u64, voter: Address, answer: Answer, salt: B256) -> B256 {
    keccak256((U256::from(id), voter, U256::from(answer as u8), salt).abi_encode())
}

/// Whether `challenge`, resolved, pays a voter whose revealed answer is `answer` (`PriceVote._pays`): with a quorum, the
/// outside voters of an upheld challenge, the inside voters of a rejected one, and every voter that revealed in an
/// inconclusive one; without one, no voter.
pub(crate) fn pays(challenge: &Challenge, answer: u8) -> bool {
    if challenge.opening.status != RESOLVED || answer == 0 || !challenge.opening.quorum {
        return false;
    }
    match challenge.opening.outcome {
        UPHELD => answer == Answer::Outside as u8,
        REJECTED => answer == Answer::Inside as u8,
        _ => true,
    }
}

/// Whether settling `vote` in resolved `challenge` slashes it into the pool the paid voters share
/// (`PriceVote._slashBpsOf`): a commitment never revealed, or one on the losing side of an upheld or rejected challenge,
/// not yet settled.
pub(crate) fn slashes_into_pool(challenge: &Challenge, vote: &Vote) -> bool {
    let losing = match challenge.opening.outcome {
        UPHELD => Answer::Inside as u8,
        REJECTED => Answer::Outside as u8,
        _ => 0,
    };
    challenge.opening.status == RESOLVED
        && !vote.counted.is_zero()
        && !vote.settled
        && (vote.answer == 0 || vote.answer == losing)
}

/// What `vote` may claim of resolved `challenge` now, MONKEY and USDC base units, as `PriceVote.claim` computes it: its
/// counted share of the slashed pool and of the forfeited bond, less what it has claimed.
pub(crate) fn claimable(challenge: &Challenge, vote: &Vote) -> (U256, U256) {
    let Tally { payoutWeight: weight, pool, forfeited, .. } = &challenge.tally;
    if weight.is_zero() {
        return (U256::ZERO, U256::ZERO);
    }
    // Each share is at most the whole, so neither product of two uint256 amounts the contract holds overflows in
    // practice; one that would is no share at all.
    let share = |whole: &U256, claimed: U256| {
        whole.checked_mul(vote.counted).map_or(U256::ZERO, |product| (product / *weight).saturating_sub(claimed))
    };
    (share(pool, vote.claimedMonkey), share(forfeited, vote.claimedUsdc))
}
