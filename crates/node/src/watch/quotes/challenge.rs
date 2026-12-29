//! The watcher's reads of `PriceVote` and its challenges of a false quote: the rule set in force, the checkpoint whose
//! range holds a quote, and the challenge itself, bonded with USDC the challenger approves to the vote, each call made
//! from the challenger's own account through the custody providers, as the availability challenger's are.

use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;

use super::check::{Rules, Suspect};
use crate::checkpoints::store::{checkpointAtCall, parentOfCall, payableFromCall};
use crate::custody::BlockRef;
use crate::vote::chain::{escrowCall, rulesOfCall, storeCall};
use crate::watch::availability::account::call_from;
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::Account;

/// How long a challenger's call is waited for.
const LAND_WAIT: Duration = Duration::from_secs(60);
/// The escrow's kind of a price bond.
const PRICE: u8 = 1;

// The calls and views of `contracts/src/PriceVote.sol`, its escrow, the checkpoint store and USDC that the challenger
// makes beyond the voter's.
sol! {
    struct Named { uint64 seq; uint32 market; string source; string mid; uint64 ts; string contractCode; }
    function rulesVersion() external view returns (uint256);
    function usdc() external view returns (address);
    function challenge(uint64 checkpointSeq, Named quote) external returns (uint256 id);
    function subjectOf(uint64 epoch, Named quote) external pure returns (bytes32);
    function openChallenge(bytes32 subject) external view returns (uint256);
    function decided(bytes32 subject) external view returns (bool);
    function bondOf(uint8 kind) external view returns (uint256);
    function allowance(address owner, address spender) external view returns (uint256);
    function approve(address spender, uint256 amount) external returns (bool);
    function balanceOf(address account) external view returns (uint256);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
}

/// Where a suspect's challenge stands on chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// No checkpoint the vault holds covers the quote yet.
    Uncovered,
    /// The checkpoint that covers it is past its challenge window: no challenge can be opened.
    Settled(u64),
    /// A challenge of it is open, or a vote decided it.
    Taken(u64),
    /// It can be challenged in the checkpoint at this seq, whose subject is given.
    Open { checkpoint: u64, subject: B256 },
}

/// The challenge's name of `suspect`.
fn named(suspect: &Suspect) -> Named {
    Named {
        seq: suspect.seq,
        market: suspect.market,
        source: suspect.source.clone(),
        mid: suspect.mid.clone(),
        ts: suspect.ts,
        contractCode: suspect.contract.clone().unwrap_or_default(),
    }
}

/// The rule set `vote` holds in force at the agreed block `at`.
/// Error cases:
/// - a read fails, or the version is past `u64`
pub(crate) async fn rules(chain: &impl AvailabilityChain, at: BlockRef, vote: Address) -> anyhow::Result<Rules> {
    let version = view(chain, at, vote, rulesVersionCall {}).await?;
    let rules = view(chain, at, vote, rulesOfCall { version }).await?;
    Ok(Rules {
        version: u64::try_from(version).context("a rule set version past u64")?,
        window_secs: rules.window,
        tolerance_bps: rules.toleranceBps,
    })
}

/// Where `suspect`'s challenge stands at the agreed block `at`, whose time is `time` in seconds, among the checkpoints
/// `postings` names, the vault's postings the watcher's scan holds, in seq order: the first of them at or after the
/// quote whose parent the store records before it covers it.
/// Error cases:
/// - a read fails
pub(crate) async fn standing(
    chain: &impl AvailabilityChain,
    (at, time): (BlockRef, u64),
    vote: Address,
    postings: &[u64],
    suspect: &Suspect,
) -> anyhow::Result<Standing> {
    let store = view(chain, at, vote, storeCall {}).await?;
    for &checkpoint in postings.iter().filter(|seq| **seq >= suspect.seq) {
        if !view(chain, at, store, hasCheckpointAtCall { seq: checkpoint }).await? {
            continue;
        }
        let parent = view(chain, at, store, parentOfCall { seq: checkpoint }).await?;
        if parent.hasParent && parent.parentSeq >= suspect.seq {
            continue;
        }
        let payable = view(chain, at, store, payableFromCall { seq: checkpoint }).await?;
        if payable <= U256::from(time) {
            return Ok(Standing::Settled(checkpoint));
        }
        let epoch = view(chain, at, store, checkpointAtCall { seq: checkpoint }).await?.epoch;
        let subject = view(chain, at, vote, subjectOfCall { epoch, quote: named(suspect) }).await?;
        if view(chain, at, vote, openChallengeCall { subject }).await? != U256::ZERO
            || view(chain, at, vote, decidedCall { subject }).await?
        {
            return Ok(Standing::Taken(checkpoint));
        }
        return Ok(Standing::Open { checkpoint, subject });
    }
    Ok(Standing::Uncovered)
}

/// What a challenge's attempt came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The challenge landed.
    Landed,
    /// The chain would refuse it: the challenger's USDC and the bond, for the page.
    Refused { balance: U256, bond: U256 },
}

/// Challenges `suspect` in the checkpoint at `checkpoint` from `account`, first approving the bond to `vote` when the
/// allowance falls short, at the agreed block `at`.
/// Error cases:
/// - a read, the approval or the challenge's send fails, or it does not land
pub(crate) async fn open(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    (vote, account): (Address, &Account),
    checkpoint: u64,
    suspect: &Suspect,
) -> anyhow::Result<Opened> {
    let escrow = view(chain, at, vote, escrowCall {}).await?;
    let usdc = view(chain, at, vote, usdcCall {}).await?;
    let bond = view(chain, at, escrow, bondOfCall { kind: PRICE }).await?;
    let allowance = view(chain, at, usdc, allowanceCall { owner: account.address, spender: vote }).await?;
    let mut sent = 0;
    if allowance < bond {
        let approval = approveCall { spender: vote, amount: bond }.abi_encode();
        call_from(account, chain, (at, sent), usdc, approval.into(), LAND_WAIT).await.context("approving the bond")?;
        sent += 1;
    }
    let call = challengeCall { checkpointSeq: checkpoint, quote: named(suspect) }.abi_encode();
    if chain.estimate(account.address, vote, call.clone().into()).await?.is_none() {
        let balance = view(chain, at, usdc, balanceOfCall { account: account.address }).await?;
        return Ok(Opened::Refused { balance, bond });
    }
    call_from(account, chain, (at, sent), vote, call.into(), LAND_WAIT).await.context("opening the challenge")?;
    Ok(Opened::Landed)
}

/// The view `call` to `to`, voted at the agreed block `at`.
/// Error cases:
/// - no quorum, or the answer does not decode
async fn view<C: SolCall>(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    to: Address,
    call: C,
) -> anyhow::Result<C::Return> {
    let out = chain.view(at, "price_vote", to, call.abi_encode().into()).await?;
    C::abi_decode_returns(&out).context("decoding a price vote read")
}
