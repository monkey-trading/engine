//! The watcher's reads of `PriceVote` and its challenges of a false quote: the current rule set, the checkpoint store
//! the vote judges, the checkpoint whose range holds a quote, whether the quote is challenged in its epoch and how a
//! challenge of it ended, and the challenge itself, bonded with USDC the challenger approves to the vote.
//!
//! Each challenge names the rule set that judged its quote. It also names the bond that the watcher read and approved,
//! as the most that the challenge pays. The vote rejects the challenge when another rule set is current. The vote also
//! rejects the challenge when the bond is above that most. A lower bond passes.
//!
//! Each call is made from the challenger's own account through the custody providers. The availability challenger
//! sends its calls in the same way.

use std::collections::BTreeMap;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::Millis;

use crate::checkpoints::store::{checkpointAtCall, parentOfCall, payableFromCall};
use crate::custody::BlockRef;
use crate::dispute::chain::Refusal;
use crate::vote::chain::{
    CLOSED, OPEN, RESOLVED, VoteChain, challengeCountCall, challengeOfCall, escrowCall, rulesOfCall, storeCall,
};
use crate::vote::decide::Named;
use crate::watch::availability::account::{Failed, Unbroadcast, broadcast, sign_call};
use crate::watch::availability::chain::{AvailabilityChain, BroadcastRefused};
use crate::watch::prove::account::{Account, Sent};
use crate::watch::quotes::check::Rules;
use crate::watch::quotes::checker::Quoted;
use crate::watch::quotes::judged::CheckpointId;
use crate::watch::quotes::nonces::{Kind, Nonces, Signed};

/// How long a challenger's call is waited for.
const LAND_WAIT: Duration = Duration::from_secs(60);
/// The escrow's kind of a price bond.
const PRICE: u8 = 1;
/// The most challenge ids one read looks through for a challenge the watcher sent.
const MAX_SEARCHED: u64 = 64;

// The calls and views of `contracts/src/PriceVote.sol`, its escrow, the checkpoint store and USDC that the challenger
// makes beyond the voter's.
sol! {
    struct QuoteName { uint64 seq; uint32 market; string source; string mid; uint64 ts; string contractCode; }
    function rulesVersion() external view returns (uint256);
    function usdc() external view returns (address);
    function challenge(uint64 checkpointSeq, QuoteName quote, uint256 expectedRules, uint256 maxBond)
        external
        returns (uint256 id);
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
    /// The root and command prefix the store keeps for it.
    pub root: B256,
    pub prefix: B256,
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
    /// The challenge of this id is open.
    Open(u64),
    /// A vote decided a challenge of it.
    Decided,
    /// The challenge of this id ended, as named, without deciding the quote: inconclusive, or closed once another
    /// dispute struck its checkpoint.
    Ended(u64, &'static str),
    /// None of the ids after the count kept before the watcher's send, through this one, is the challenge it sent, and
    /// the vote counts more: it may be among them.
    Searching(u64),
}

/// What a challenge's preparation came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Prepared {
    /// It may go out, paying at most `bond`, the price bond read and approved: the vote's count of challenges at the
    /// latest block, which a read after it looks past for it.
    Ready { challenges: u64, bond: U256 },
    /// The chain would refuse it: the challenger's USDC and the bond, for the page.
    Refused { balance: U256, bond: U256 },
    /// Every provider refused the broadcast of the bond's approval, for the reasons given, for the page.
    ApprovalRefused(String),
    /// It may not go out. The latest block holds another rule set or checkpoint, or a bond above the one read.
    Changed(Unheld),
}

/// One difference between the latest block and what a challenge names, which stops the watcher sending it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unheld {
    /// Another rule set is current. `current` is that rule set's version, and `judged` is the version that judged
    /// the quote.
    Rules { current: U256, judged: u64 },
    /// The store holds another checkpoint at `seq` than the one that the judge agreed.
    Checkpoint { seq: u64 },
    /// The price bond is `bond`, which is above `max_bond`, the most that the challenge pays.
    Bond { bond: U256, max_bond: U256 },
}

impl Unheld {
    /// Returns what the next poll does about the quote, for the log.
    pub(crate) fn next_poll(&self) -> &'static str {
        match self {
            Self::Rules { .. } => "the next poll judges the quote again under the current rule set",
            Self::Checkpoint { .. } => "the next poll finds the checkpoint over the quote again",
            Self::Bond { .. } => {
                "the next poll approves the higher bond where the allowance falls short, and challenges again"
            }
        }
    }
}

impl std::fmt::Display for Unheld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rules { current, judged } => {
                write!(f, "the current rule set is {current}, and rule set {judged} judged the quote")
            }
            Self::Checkpoint { seq } => write!(f, "the store's checkpoint at {seq} is no longer the one agreed"),
            Self::Bond { bond, max_bond } => {
                write!(f, "the price bond is {bond}, above the {max_bond} the challenge pays")
            }
        }
    }
}

/// What a challenge sent came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The challenge landed.
    Landed,
    /// The challenge went out, and whether it landed is not known, as said.
    Sent(String),
    /// The challenge was mined and reverted, for the reason `why`. `unheld` is the difference between the latest block
    /// and what the challenge names, where one explains the revert.
    Reverted { why: String, unheld: Option<Unheld> },
    /// Its broadcast no provider answered, as said, though one may have taken it.
    Unbroadcast(String),
    /// The providers refused its broadcast, for the reasons given.
    Refused(String),
}

/// The store's checkpoints as one poll reads them at its agreed block, each read once.
pub(crate) struct Checkpoints {
    at: BlockRef,
    /// The agreed block's time, in seconds.
    time: u64,
    store: Address,
    read: BTreeMap<u64, Option<Posting>>,
}

impl Posting {
    /// The checkpoint as a challenge names it.
    pub(crate) fn id(&self) -> CheckpointId {
        CheckpointId { seq: self.seq, root: self.root, prefix: self.prefix }
    }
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
            Some(Posting { seq, root: stored.root, prefix: stored.prefix, parent, settled, epoch: stored.epoch })
        } else {
            None
        };
        self.read.insert(seq, held);
        Ok(held)
    }

    /// The checkpoint the store holds over a quote at `seq`, found among `candidates`, seqs in order: the first the
    /// store holds at or after `seq`, when its parent is before `seq`. Its range ends at the first held checkpoint past
    /// the quote, so no later candidate can hold the quote once one is held.
    /// Error cases:
    /// - a read fails
    pub(crate) async fn over(
        &mut self,
        chain: &impl AvailabilityChain,
        seq: u64,
        candidates: impl IntoIterator<Item = u64>,
    ) -> anyhow::Result<Option<Posting>> {
        for checkpoint in candidates.into_iter().filter(|checkpoint| *checkpoint >= seq) {
            if let Some(held) = self.held(chain, checkpoint).await? {
                return Ok(held.parent.is_none_or(|parent| parent < seq).then_some(held));
            }
        }
        Ok(None)
    }

    /// The checkpoint `id`, over a quote at `seq`, while the store holds it so.
    /// Error cases:
    /// - a read fails
    pub(crate) async fn named(
        &mut self,
        chain: &impl AvailabilityChain,
        seq: u64,
        id: CheckpointId,
    ) -> anyhow::Result<Option<Posting>> {
        Ok(self.over(chain, seq, [id.seq]).await?.filter(|posting| posting.id() == id))
    }

    /// What this poll's reads showed the store holding at `seq`, once read and held.
    pub(crate) fn shown(&self, seq: u64) -> Option<Posting> {
        self.read.get(&seq).copied().flatten()
    }
}

/// The current rule set of `vote` at the agreed block `at`.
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

/// Whether the quote `named` is challenged in `epoch` on `vote`, at the agreed block `at`, and how the challenge of it
/// ended once none is open: the one of id `known`, last seen open, or with none known, one after `before`, the count
/// the watcher kept right before it sent its own or the last id an earlier read looked through, looked for among the
/// `MAX_SEARCHED` ids after it, and `Challenged::Searching` while the vote counts more.
/// Error cases:
/// - a read fails
pub(crate) async fn challenged(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    vote: Address,
    (epoch, named): (u64, &Named),
    (known, before): (Option<u64>, Option<u64>),
) -> anyhow::Result<Challenged> {
    let subject = view(chain, at, vote, subjectOfCall { epoch, quote: quote_name(named) }).await?;
    let open = view(chain, at, vote, openChallengeCall { subject }).await?;
    if open != U256::ZERO {
        return Ok(Challenged::Open(u64::try_from(open).context("a challenge id past u64")?));
    }
    if view(chain, at, vote, decidedCall { subject }).await? {
        return Ok(Challenged::Decided);
    }
    let (ids, more) = match (known, before) {
        (Some(id), _) => (id..=id, false),
        (None, Some(before)) => {
            let count = view(chain, at, vote, challengeCountCall {}).await?;
            let count = u64::try_from(count).context("a challenge count past u64")?;
            let last = count.min(before.saturating_add(MAX_SEARCHED));
            (before.saturating_add(1)..=last, last < count)
        }
        (None, None) => return Ok(Challenged::No),
    };
    let last = *ids.end();
    for id in ids {
        // An id a reorganisation freed may name another quote's challenge since: only one of this subject is the one.
        let opening = view(chain, at, vote, challengeOfCall { id: U256::from(id) }).await?.opening;
        if opening.subject != subject {
            continue;
        }
        match opening.status {
            OPEN => return Ok(Challenged::Open(id)),
            RESOLVED => return Ok(Challenged::Ended(id, "resolved without deciding the quote")),
            CLOSED => return Ok(Challenged::Ended(id, "closed, another dispute having struck its checkpoint")),
            _ => {}
        }
    }
    Ok(if more { Challenged::Searching(last) } else { Challenged::No })
}

/// Where a challenger's transaction is kept before it goes out, and what with: the quote it is signed for, the agreed
/// block's time in seconds and the watcher's clock in milliseconds.
pub(crate) struct Keeper<'a> {
    pub nonces: &'a mut Nonces,
    pub quote: Quoted,
    pub time: u64,
    pub now_ms: Millis,
}

/// The account that opened challenge `id` on `vote`, at the agreed block `at`.
/// Error cases:
/// - the read fails
pub(crate) async fn challenger_of(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    vote: Address,
    id: u64,
) -> anyhow::Result<Address> {
    Ok(view(chain, at, vote, challengeOfCall { id: U256::from(id) }).await?.opening.challenger)
}

/// Prepares the challenge of the quote `named` in the checkpoint `checkpoint` from `account`: approves the bond to
/// `vote` when the allowance falls short, at the nonce voted at the agreed block `at` and the calls `sent` counts as
/// gone out since, which counts the approval, landed or not, kept by `keeper` before it goes out; then reads that the
/// latest agreed block still holds the rule set `rules`, the version the quote was judged under, the checkpoint as
/// named and a bond no higher than the one read (`still_holds`), and the vote's count of challenges, which the caller
/// keeps before it sends.
///
/// A refused estimate that the latest block explains gives `Prepared::Changed`, which is not paged. The vote rejects a
/// challenge that names a rule set other than the current one (`RulesChanged`). The vote also rejects a challenge when
/// the bond is above the challenge's `maxBond` (`BondAboveMax`).
/// Error cases:
/// - a read or the approval fails, but for an approval every provider refuses (`Prepared::ApprovalRefused`)
/// - the approval cannot be kept (`nonces::Unsaved`)
pub(crate) async fn prepare(
    chain: &impl VoteChain,
    (at, sent): (BlockRef, &mut u64),
    (vote, account, keeper): (Address, &Account, &mut Keeper<'_>),
    (checkpoint, rules): (CheckpointId, u64),
    named: &Named,
) -> anyhow::Result<Prepared> {
    let escrow = view(chain, at, vote, escrowCall {}).await?;
    let usdc = view(chain, at, vote, usdcCall {}).await?;
    let bond = view(chain, at, escrow, bondOfCall { kind: PRICE }).await?;
    let allowance = view(chain, at, usdc, allowanceCall { owner: account.address, spender: vote }).await?;
    if allowance < bond {
        let approval = approveCall { spender: vote, amount: bond }.abi_encode();
        let what = (Kind::Approval, checkpoint, rules);
        match send(chain, (at, &mut *sent), (account, &mut *keeper), what, usdc, approval).await {
            Ok(()) => {}
            Err(Failed::Unsent(e)) if e.is::<BroadcastRefused>() => {
                return Ok(Prepared::ApprovalRefused(format!("approving the bond: {e:#}")));
            }
            Err(e) => return Err(e.into_error().context("approving the bond")),
        }
    }
    let call = challenge_call(checkpoint, named, (rules, bond));
    let estimate = chain.estimate(account.address, vote, call.into()).await?;
    let (latest, _) = chain.agreed().await?;
    if let Some(why) = still_holds(chain, latest, vote, (checkpoint, rules, bond)).await? {
        return Ok(Prepared::Changed(why));
    }
    if estimate.is_none() {
        let balance = view(chain, at, usdc, balanceOfCall { account: account.address }).await?;
        return Ok(Prepared::Refused { balance, bond });
    }
    let challenges = view(chain, latest, vote, challengeCountCall {}).await?;
    Ok(Prepared::Ready { challenges: u64::try_from(challenges).context("a challenge count past u64")?, bond })
}

/// Returns the first difference between the agreed block `latest` and what a challenge names, or `None` when there is
/// none. The challenge names the rule set `rules` and the checkpoint `checkpoint` that judged its quote. It pays at
/// most `max_bond`. The watcher sends a challenge, and sends it again, only while this returns `None`.
/// Error cases:
/// - a read fails
pub(crate) async fn still_holds(
    chain: &impl AvailabilityChain,
    latest: BlockRef,
    vote: Address,
    (checkpoint, rules, max_bond): (CheckpointId, u64, U256),
) -> anyhow::Result<Option<Unheld>> {
    // The vote rejects a challenge whose rule set is not current when it lands (`RulesChanged`). The vote also rejects
    // a challenge whose bond is above its `maxBond` (`BondAboveMax`). These two reads therefore only spare a challenge
    // that would revert.
    let current = view(chain, latest, vote, rulesVersionCall {}).await?;
    if current != U256::from(rules) {
        return Ok(Some(Unheld::Rules { current, judged: rules }));
    }
    // The vote accepts a challenge in whichever checkpoint the store holds at the seq. This read keeps the challenge
    // in the checkpoint that the judge agreed.
    let stored = view(chain, latest, checkpoint_store(chain), checkpointAtCall { seq: checkpoint.seq }).await?;
    if (stored.root, stored.prefix) != (checkpoint.root, checkpoint.prefix) {
        return Ok(Some(Unheld::Checkpoint { seq: checkpoint.seq }));
    }
    let escrow = view(chain, latest, vote, escrowCall {}).await?;
    let bond = view(chain, latest, escrow, bondOfCall { kind: PRICE }).await?;
    if bond > max_bond {
        return Ok(Some(Unheld::Bond { bond, max_bond }));
    }
    Ok(None)
}

/// Returns the most that the kept challenge `sent` pays as its bond, as its call names it. Returns `None` for a
/// transaction whose call is not a challenge.
pub(crate) fn max_bond_of(sent: &Sent) -> Option<U256> {
    let (_, input) = Account::call_of(sent)?;
    Some(challengeCall::abi_decode(&input).ok()?.maxBond)
}

/// Returns the call that challenges the quote `named` in the checkpoint `checkpoint`. The call names rule set `rules`,
/// which judged the quote. It also names `bond`, the price bond that was read and approved, as the most it pays.
fn challenge_call(checkpoint: CheckpointId, named: &Named, (rules, bond): (u64, U256)) -> Vec<u8> {
    let quote = quote_name(named);
    challengeCall { checkpointSeq: checkpoint.seq, quote, expectedRules: U256::from(rules), maxBond: bond }.abi_encode()
}

/// Sends the challenge of the quote `named` in the checkpoint `checkpoint`, judged under rule set `rules`, paying at
/// most `bond`, from `account` to `vote`, at the nonce voted at `at` and the calls `sent` counts as gone out since,
/// which counts this one once it went out, kept by `keeper` before it goes out. A revert reports the difference between
/// the latest block and what the challenge names, where `still_holds` finds one.
/// Error cases:
/// - it fails before it went out, as when it cannot be kept (`nonces::Unsaved`)
pub(crate) async fn send_challenge(
    chain: &impl VoteChain,
    (at, sent): (BlockRef, &mut u64),
    (vote, account, keeper): (Address, &Account, &mut Keeper<'_>),
    (checkpoint, rules, bond): (CheckpointId, u64, U256),
    named: &Named,
) -> anyhow::Result<Opened> {
    let call = challenge_call(checkpoint, named, (rules, bond));
    let what = (Kind::Challenge, checkpoint, rules);
    Ok(match send(chain, (at, sent), (account, keeper), what, vote, call).await {
        Ok(()) => Opened::Landed,
        Err(Failed::Sent(e)) if e.is::<Refusal>() => {
            let unheld = match chain.agreed().await {
                Ok((latest, _)) => still_holds(chain, latest, vote, (checkpoint, rules, bond)).await.ok().flatten(),
                Err(_) => None,
            };
            Opened::Reverted { why: format!("{e:#}"), unheld }
        }
        Err(Failed::Sent(e)) => Opened::Sent(format!("{e:#}")),
        Err(Failed::Unsent(e)) if e.is::<Unbroadcast>() => Opened::Unbroadcast(format!("{e:#}")),
        Err(Failed::Unsent(e)) if e.is::<BroadcastRefused>() => Opened::Refused(format!("{e:#}")),
        Err(Failed::Unsent(e)) => return Err(e.context("opening the challenge")),
    })
}

/// Sends `input` to `to` from `account` at the nonce voted at `at` and `sent` more: signed, kept by `keeper` as the
/// transaction of `kind` for its quote, in the checkpoint `checkpoint` under rule set `rules`, and only then sent. It
/// is let go only where every provider refuses it; it is counted in `sent` once it went out, whether it then lands or
/// not; and a challenge is noted counted where it landed or went out, as the caller counts those, or reverted.
/// Error cases:
/// - as `call_counted`'s, and the transaction cannot be kept (`nonces::Unsaved`), which sends nothing
async fn send(
    chain: &impl AvailabilityChain,
    (at, sent): (BlockRef, &mut u64),
    (account, keeper): (&Account, &mut Keeper<'_>),
    (kind, checkpoint, rules): (Kind, CheckpointId, u64),
    to: Address,
    input: Vec<u8>,
) -> Result<(), Failed> {
    let signed = sign_call(account, chain, (at, *sent), to, input.into()).await.map_err(Failed::Unsent)?;
    let hash = signed.hash;
    let challenges = if kind == Kind::Challenge { vec![hash] } else { Vec::new() };
    let (quote, kept_at) = (keeper.quote.clone(), keeper.time);
    let kept = Signed {
        sent: signed.clone(),
        kind,
        quote,
        checkpoint,
        rules,
        kept_at,
        challenges,
        counted: false,
        refused: None,
    };
    keeper.nonces.keep(account.address, kept).map_err(|e| Failed::Unsent(e.context("keeping the transaction")))?;
    keeper.nonces.sent_at(keeper.now_ms);
    let outcome = broadcast(chain, &signed, LAND_WAIT).await.map(|_| ());
    let noted = match &outcome {
        Ok(()) | Err(Failed::Sent(_)) => {
            *sent += 1;
            keeper.nonces.note(hash, |kept| kept.counted = true)
        }
        // A transaction every provider refused holds no nonce.
        Err(Failed::Unsent(e)) if e.is::<BroadcastRefused>() => keeper.nonces.forget(hash),
        Err(Failed::Unsent(_)) => Ok(()),
    };
    noted.map_err(|e| Failed::Unsent(e.context("keeping what became of the transaction")))?;
    outcome
}

/// The checkpoint store of `chain`'s vault, whose checkpoints the vote judges.
fn checkpoint_store(chain: &impl AvailabilityChain) -> Address {
    crate::checkpoints::store::address(engine_core::types::AccountId(chain.vault().into()))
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
