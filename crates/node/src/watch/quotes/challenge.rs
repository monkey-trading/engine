//! The watcher's reads of `PriceVote` and its challenges of a false quote: the rule set in force, the checkpoint store
//! the vote judges, the checkpoint whose range holds a quote, whether the quote is challenged in its epoch, and the
//! challenge itself, bonded with USDC the challenger approves to the vote, each call made from the challenger's own
//! account through the custody providers, as the availability challenger's are.

use std::collections::BTreeMap;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;

use crate::checkpoints::store::{checkpointAtCall, parentOfCall, payableFromCall};
use crate::custody::BlockRef;
use crate::vote::chain::{escrowCall, rulesOfCall, storeCall};
use crate::vote::decide::Named;
use crate::watch::availability::account::{Failed, call_counted};
use crate::watch::availability::chain::AvailabilityChain;
use crate::watch::prove::account::Account;
use crate::watch::quotes::check::Rules;

/// How long a challenger's call is waited for.
const LAND_WAIT: Duration = Duration::from_secs(60);
/// The escrow's kind of a price bond.
const PRICE: u8 = 1;

// The calls and views of `contracts/src/PriceVote.sol`, its escrow, the checkpoint store and USDC that the challenger
// makes beyond the voter's.
sol! {
    struct QuoteName { uint64 seq; uint32 market; string source; string mid; uint64 ts; string contractCode; }
    function rulesVersion() external view returns (uint256);
    function usdc() external view returns (address);
    function challenge(uint64 checkpointSeq, QuoteName quote) external returns (uint256 id);
    function subjectOf(uint64 epoch, QuoteName quote) external pure returns (bytes32);
    function openChallenge(bytes32 subject) external view returns (uint256);
    function decided(bytes32 subject) external view returns (bool);
    function bondOf(uint8 kind) external view returns (uint256);
    function allowance(address owner, address spender) external view returns (uint256);
    function approve(address spender, uint256 amount) external returns (bool);
    function balanceOf(address account) external view returns (uint256);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
}

/// A checkpoint the store holds, as a quote's challenge reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Posting {
    pub seq: u64,
    /// The root the store keeps for it.
    pub root: B256,
    /// Its parent's seq, none for the first.
    pub parent: Option<u64>,
    /// Whether it is past its challenge window, so no challenge of it can be opened.
    pub settled: bool,
    pub epoch: u64,
}

/// Whether a quote is challenged in a checkpoint's epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Challenged {
    No,
    /// A challenge of it is open.
    Open,
    /// A vote decided a challenge of it.
    Decided,
}

/// What a challenge's attempt came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The challenge landed.
    Landed,
    /// The chain would refuse it: the challenger's USDC and the bond, for the page.
    Refused { balance: U256, bond: U256 },
}

/// The store's checkpoints as one poll reads them at its agreed block, each read once.
pub(crate) struct Checkpoints {
    at: BlockRef,
    /// The agreed block's time, in seconds.
    time: u64,
    store: Address,
    read: BTreeMap<u64, Option<Posting>>,
}

impl Checkpoints {
    /// The checkpoints of `store` at the agreed block `at`, whose time is `time` in seconds.
    pub(crate) fn at(at: BlockRef, time: u64, store: Address) -> Self {
        Self { at, time, store, read: BTreeMap::new() }
    }

    /// The checkpoint at `seq`; none when the store holds none there.
    /// Error cases:
    /// - a read fails
    async fn held(&mut self, chain: &impl AvailabilityChain, seq: u64) -> anyhow::Result<Option<Posting>> {
        if let Some(held) = self.read.get(&seq) {
            return Ok(*held);
        }
        let (at, store) = (self.at, self.store);
        let held = if view(chain, at, store, hasCheckpointAtCall { seq }).await? {
            let parent = view(chain, at, store, parentOfCall { seq }).await?;
            let payable = view(chain, at, store, payableFromCall { seq }).await?;
            let stored = view(chain, at, store, checkpointAtCall { seq }).await?;
            let parent = parent.hasParent.then_some(parent.parentSeq);
            let settled = payable <= U256::from(self.time);
            Some(Posting { seq, root: stored.root, parent, settled, epoch: stored.epoch })
        } else {
            None
        };
        self.read.insert(seq, held);
        Ok(held)
    }

    /// The first of `candidates`, each a checkpoint's seq and root, in the order given, that covers a quote at `seq`:
    /// one the store holds at or after it, at that root, whose parent is before it.
    /// Error cases:
    /// - a read fails
    pub(crate) async fn covering(
        &mut self,
        chain: &impl AvailabilityChain,
        seq: u64,
        candidates: impl IntoIterator<Item = (u64, B256)>,
    ) -> anyhow::Result<Option<Posting>> {
        for (checkpoint, root) in candidates.into_iter().filter(|(checkpoint, _)| *checkpoint >= seq) {
            let Some(held) = self.held(chain, checkpoint).await? else { continue };
            if held.root == root && held.parent.is_none_or(|parent| parent < seq) {
                return Ok(Some(held));
            }
        }
        Ok(None)
    }

    /// Whether this poll's reads showed the store holding the checkpoint at `seq` at `root` past its window.
    pub(crate) fn shown_settled(&self, seq: u64, root: B256) -> bool {
        self.read.get(&seq).copied().flatten().is_some_and(|held| held.root == root && held.settled)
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

/// The checkpoint store whose checkpoints `vote` judges, at the agreed block `at`.
/// Error cases:
/// - the read fails
pub(crate) async fn store(chain: &impl AvailabilityChain, at: BlockRef, vote: Address) -> anyhow::Result<Address> {
    view(chain, at, vote, storeCall {}).await
}

/// Whether the quote `named` is challenged in `epoch` on `vote`, at the agreed block `at`.
/// Error cases:
/// - a read fails
pub(crate) async fn challenged(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    vote: Address,
    epoch: u64,
    named: &Named,
) -> anyhow::Result<Challenged> {
    let subject = view(chain, at, vote, subjectOfCall { epoch, quote: quote_name(named) }).await?;
    if view(chain, at, vote, openChallengeCall { subject }).await? != U256::ZERO {
        return Ok(Challenged::Open);
    }
    Ok(if view(chain, at, vote, decidedCall { subject }).await? { Challenged::Decided } else { Challenged::No })
}

/// Challenges the quote `named` in the checkpoint at `checkpoint` from `account`, first approving the bond to `vote`
/// when the allowance falls short, at the nonce voted at the agreed block `at` and the calls `sent` counts as gone out
/// since, which counts each call this sends, landed or not.
/// Error cases:
/// - a read, the approval or the challenge's send fails, or it does not land
pub(crate) async fn open(
    chain: &impl AvailabilityChain,
    (at, sent): (BlockRef, &mut u64),
    (vote, account): (Address, &Account),
    checkpoint: u64,
    named: &Named,
) -> anyhow::Result<Opened> {
    let escrow = view(chain, at, vote, escrowCall {}).await?;
    let usdc = view(chain, at, vote, usdcCall {}).await?;
    let bond = view(chain, at, escrow, bondOfCall { kind: PRICE }).await?;
    let allowance = view(chain, at, usdc, allowanceCall { owner: account.address, spender: vote }).await?;
    if allowance < bond {
        let approval = approveCall { spender: vote, amount: bond }.abi_encode();
        send(chain, (at, &mut *sent), account, usdc, approval).await.context("approving the bond")?;
    }
    let call = challengeCall { checkpointSeq: checkpoint, quote: quote_name(named) }.abi_encode();
    if chain.estimate(account.address, vote, call.clone().into()).await?.is_none() {
        let balance = view(chain, at, usdc, balanceOfCall { account: account.address }).await?;
        return Ok(Opened::Refused { balance, bond });
    }
    send(chain, (at, sent), account, vote, call).await.context("opening the challenge")?;
    Ok(Opened::Landed)
}

/// Sends `input` to `to` from `account` at the nonce voted at `at` and `sent` more, counting it in `sent` once it went
/// out, whether it then lands or not.
/// Error cases:
/// - as `call_counted`'s
async fn send(
    chain: &impl AvailabilityChain,
    (at, sent): (BlockRef, &mut u64),
    account: &Account,
    to: Address,
    input: Vec<u8>,
) -> anyhow::Result<()> {
    let outcome = call_counted(account, chain, (at, *sent), to, input.into(), LAND_WAIT).await;
    match outcome {
        Ok(()) => {
            *sent += 1;
            Ok(())
        }
        Err(Failed::Sent(e)) => {
            *sent += 1;
            Err(e)
        }
        Err(Failed::Unsent(e)) => Err(e),
    }
}

/// The contract's name of the quote `named`.
fn quote_name(named: &Named) -> QuoteName {
    QuoteName {
        seq: named.seq,
        market: named.market,
        source: named.source.clone(),
        mid: named.mid.clone(),
        ts: named.ts,
        contractCode: named.contract.clone(),
    }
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
