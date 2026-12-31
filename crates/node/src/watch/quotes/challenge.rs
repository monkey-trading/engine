//! This module reads the `PriceVote` contract for the watcher, and sends the watcher's challenges of a false quote.
//!
//! The reads cover the current rule set, the checkpoint store that the vote judges, and the checkpoint whose range
//! holds a quote. They also cover whether the quote is challenged in its epoch, and how a challenge of it ended.
//!
//! # The guard
//!
//! Each challenge names the rule set that judged its quote. It also names the price bond that the watcher read and
//! approved, as the most that the challenge pays. The vote rejects the challenge when another rule set is current
//! (`RulesChanged`). The vote also rejects the challenge when the bond is above that most (`BondAboveMax`). A lower
//! bond passes.
//!
//! Before each send, the watcher reads the rule set, the checkpoint and the bond again at the latest block
//! (`still_holds`). It sends nothing in any of these cases:
//!
//! - another rule set is current, or the current rule set gives the quote another window or tolerance;
//! - the store holds another checkpoint at the seq;
//! - the checkpoint is past its challenge window, so the vote would reject the challenge;
//! - the bond is above the one read.
//!
//! A lower bond passes.
//!
//! Before it signs a challenge, the watcher also reads the rule set at the chain's final block (`final_terms`). The vote
//! checks a rule set by its version alone. A reorganisation of blocks that are not final could put other terms under
//! the version that the challenge names. The watcher therefore waits, signing nothing and paging nothing, until the
//! final block holds that version with the terms that judged the quote.
//!
//! An estimate that rejects the challenge is not paged when the latest block explains the rejection. Under a new rule
//! set, the next poll judges the quote again. Under a higher bond, the next poll approves that bond where the allowance
//! falls short, and challenges again (`Unheld::next_poll`).
//!
//! # Sending
//!
//! The bond is USDC that the challenger approves to the vote. Each call goes from the challenger's own account through
//! the custody providers, in the same way as the availability challenger's calls. Each signed transaction is stored in
//! `nonces.json` before it is broadcast (`send`). A challenge that is mined and reverts (`dispute::chain::Refusal`) is
//! not counted as a challenge. Its log line names what the latest block holds in place of the rule set, checkpoint or
//! bond that it named.
//!
//! A challenge sent before a restart, or one whose broadcast no provider answered, may be lost to the watcher. The
//! watcher looks for it among the challenges after the count that it stored before the send (`challenged`). One read
//! looks through at most `MAX_SEARCHED` ids, 64. A challenge found there counts as the watcher's own only when the
//! watcher's account opened it (`challenger_of`).
//!
//! This module does not decide when to challenge. The checker's `send` module does that.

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
use crate::watch::quotes::check::{Rules, Suspect};
use crate::watch::quotes::checker::Quoted;
use crate::watch::quotes::judged::CheckpointId;
use crate::watch::quotes::nonces::{Kind, Nonces, Signed};

/// How long the watcher waits for a challenger's call to land, a minute.
const LAND_WAIT: Duration = Duration::from_secs(60);
/// The escrow's number for the price bond's kind, 1.
const PRICE: u8 = 1;
/// The most challenge ids, 64, that one read looks through for a challenge that the watcher sent.
const MAX_SEARCHED: u64 = 64;

// The calls and views that the challenger makes beyond the voter's. They are those of `contracts/src/PriceVote.sol`,
// its escrow, the checkpoint store and USDC.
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

/// A checkpoint that the store holds, as a quote's challenge reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Posting {
    pub seq: u64,
    /// The root and the command prefix that the store holds for the checkpoint.
    pub root: B256,
    pub prefix: B256,
    /// The seq of the checkpoint's parent. It is `None` for the first checkpoint.
    pub parent: Option<u64>,
    /// Whether the checkpoint is past its challenge window, so that no challenge of it can be opened.
    pub settled: bool,
    pub epoch: u64,
}

/// Whether a quote is challenged in a checkpoint's epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Challenged {
    No,
    /// The challenge of this id is open.
    Open(u64),
    /// A vote decided a challenge of the quote.
    Decided,
    /// The challenge of this id ended without deciding the quote, in the way that the text says. It was inconclusive,
    /// or it closed once another dispute struck its checkpoint.
    Ended(u64, &'static str),
    /// No id from the count stored before the watcher's send up to this id is the challenge that the watcher sent. The
    /// vote counts more ids, so the challenge may be among them.
    Searching(u64),
}

/// What a challenge's preparation came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Prepared {
    /// The challenge may go out, paying at most `bond`, the price bond read and approved. `challenges` is the vote's
    /// count of challenges at the latest block. A later read looks past this count for the challenge.
    Ready { challenges: u64, bond: U256 },
    /// The chain would reject the challenge. `balance` is the challenger's USDC and `bond` is the bond, both for the
    /// page.
    Refused { balance: U256, bond: U256 },
    /// Every provider rejected the broadcast of the bond's approval, for the reasons given. The reasons go in the page.
    ApprovalRefused(String),
    /// The challenge may not go out. The latest block holds another rule set or checkpoint, or a bond above the one
    /// read.
    Changed(Unheld),
}

/// One difference between the latest block and what a challenge names, which stops the watcher sending it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unheld {
    /// Another rule set is current. `current` is that rule set's version, and `judged` is the version that judged
    /// the quote.
    Rules { current: u64, judged: u64 },
    /// The current rule set has the version `version` that judged the quote, but gives the quote another window or
    /// tolerance. A reorganisation of the chain can put other terms under the same version.
    Terms { version: u64 },
    /// The store holds another checkpoint at `seq` than the one that the judge agreed.
    Checkpoint { seq: u64 },
    /// The checkpoint at `seq` is past its challenge window by the latest block's time.
    Settled { seq: u64 },
    /// The chain's final block does not yet hold rule set `version`, the one that judged the quote, with the same
    /// window and tolerance.
    Unfinal { version: u64 },
    /// The price bond is `bond`, which is above `max_bond`, the most that the challenge pays.
    Bond { bond: U256, max_bond: U256 },
}

impl Unheld {
    /// Returns what the next poll does about the quote, for the log.
    pub(crate) fn next_poll(&self) -> &'static str {
        match self {
            Self::Rules { .. } | Self::Terms { .. } => {
                "the next poll judges the quote again under the current rule set"
            }
            Self::Checkpoint { .. } => "the next poll finds the checkpoint over the quote again",
            Self::Settled { .. } => "the next poll lets the quote go",
            Self::Unfinal { .. } => "the next poll reads the final block again",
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
            Self::Terms { version } => {
                write!(f, "rule set {version} gives the quote another window or tolerance than the one that judged it")
            }
            Self::Checkpoint { seq } => write!(f, "the store's checkpoint at {seq} is no longer the one agreed"),
            Self::Settled { seq } => write!(f, "the checkpoint at {seq} is past its challenge window"),
            Self::Unfinal { version } => {
                write!(
                    f,
                    "the chain's final block does not yet hold rule set {version} with the terms that judged the quote"
                )
            }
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
    /// The challenge went out, and whether it landed is not known, for the reason given.
    Sent(String),
    /// The challenge was mined and reverted, for the reason `why`. `unheld` is the difference between the latest block
    /// and what the challenge names, where one explains the revert.
    Reverted { why: String, unheld: Option<Unheld> },
    /// No provider answered the challenge's broadcast, for the reason given. A provider may have taken it all the same.
    Unbroadcast(String),
    /// Every provider rejected the challenge's broadcast, for the reasons given.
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
    /// Returns the checkpoint as a challenge names it.
    pub(crate) fn id(&self) -> CheckpointId {
        CheckpointId { seq: self.seq, root: self.root, prefix: self.prefix }
    }
}

impl Checkpoints {
    /// Returns the checkpoints of `store` at the agreed block `at`, whose time is `time` in seconds, with none read
    /// yet.
    pub(crate) fn at(at: BlockRef, time: u64, store: Address) -> Self {
        Self { at, time, store, read: BTreeMap::new() }
    }

    /// Returns the checkpoint at `seq`, which a poll reads once. Returns `None` when the store holds none there.
    /// Error cases:
    /// - A read fails.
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

    /// Returns the checkpoint that the store holds over a quote at `seq`, found among `candidates`, which are seqs in
    /// order. It is the first candidate that the store holds at or after `seq`, when its parent is before `seq`. A
    /// checkpoint's range ends at the first held checkpoint past the quote. No later candidate can therefore hold the
    /// quote once one is held. Returns `None` when the store holds no candidate, or when the first one held has its
    /// parent at or after `seq`.
    /// Error cases:
    /// - A read fails.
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

    /// Returns the checkpoint `id` over a quote at `seq`, while the store holds it so. Returns `None` otherwise.
    /// Error cases:
    /// - A read fails.
    pub(crate) async fn named(
        &mut self,
        chain: &impl AvailabilityChain,
        seq: u64,
        id: CheckpointId,
    ) -> anyhow::Result<Option<Posting>> {
        Ok(self.over(chain, seq, [id.seq]).await?.filter(|posting| posting.id() == id))
    }

    /// Returns what this poll's reads showed the store holding at `seq`. Returns `None` when the poll has not read the
    /// seq, or the store holds nothing there.
    pub(crate) fn shown(&self, seq: u64) -> Option<Posting> {
        self.read.get(&seq).copied().flatten()
    }
}

/// Returns the current rule set of `vote` at the agreed block `at`.
/// Error cases:
/// - A read fails.
/// - The version does not fit a `u64`.
pub(crate) async fn rules(chain: &impl AvailabilityChain, at: BlockRef, vote: Address) -> anyhow::Result<Rules> {
    let version = view(chain, at, vote, rulesVersionCall {}).await?;
    let rules = view(chain, at, vote, rulesOfCall { version }).await?;
    Ok(Rules {
        version: u64::try_from(version).context("a rule set version past u64")?,
        window_secs: rules.window,
        tolerance_bps: rules.toleranceBps,
    })
}

/// Returns the checkpoint store whose checkpoints `vote` judges, at the agreed block `at`.
/// Error cases:
/// - The read fails.
pub(crate) async fn store(chain: &impl AvailabilityChain, at: BlockRef, vote: Address) -> anyhow::Result<Address> {
    view(chain, at, vote, storeCall {}).await
}

/// Returns whether the quote `named` is challenged in `epoch` on `vote`, at the agreed block `at`. Once no challenge
/// is open, it also returns how the challenge of the quote ended. With `known` given, that is the challenge of that id,
/// last seen open. With none known, the challenge is looked for among the `MAX_SEARCHED` ids after `before`. `before`
/// is the count that the watcher stored right before it sent its own challenge, or the last id that an earlier read
/// looked through. While the vote counts more ids than one read looks through, the result is `Challenged::Searching`.
/// Returns `Challenged::No` when no challenge is found.
/// Error cases:
/// - A read fails, or a challenge id or count does not fit a `u64`.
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
        // A reorganisation may free an id, which may then name another quote's challenge. Only a challenge of this
        // subject counts.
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

/// Where a challenger's transaction is stored before it is sent, and what it is stored with. That is the quote that it
/// is signed for, the agreed block's time in seconds, and the watcher's clock in milliseconds.
pub(crate) struct Keeper<'a> {
    pub nonces: &'a mut Nonces,
    pub quote: Quoted,
    pub time: u64,
    pub now_ms: Millis,
}

/// Returns the account that opened challenge `id` on `vote`, at the agreed block `at`.
/// Error cases:
/// - The read fails.
pub(crate) async fn challenger_of(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    vote: Address,
    id: u64,
) -> anyhow::Result<Address> {
    Ok(view(chain, at, vote, challengeOfCall { id: U256::from(id) }).await?.opening.challenger)
}

/// Prepares the challenge of `suspect`'s quote in the checkpoint `checkpoint` from `account`.
///
/// It first reads the rule set at the chain's final block (`final_terms`). The vote checks a rule set by its version
/// alone, and a reorganisation of blocks that are not final can put other terms under a version. Until the final block
/// holds the rule set that judged the quote, with the same window and tolerance, it gives `Prepared::Changed` and signs
/// nothing.
///
/// When the allowance falls short, it first approves the bond to `vote`. The approval goes at the nonce voted at the
/// agreed block `at`, plus the calls that `sent` counts as gone out since. `sent` then counts the approval, landed or
/// not. `keeper` stores the approval before it is sent.
///
/// It then reads that the latest agreed block still holds the rule set that judged the quote, the checkpoint as named,
/// and a bond no higher than the one read (`still_holds`). Last, it reads the vote's count of challenges, which the
/// caller stores before it sends.
///
/// A rejected estimate that the latest block explains gives `Prepared::Changed`, which is not paged. Any other rejected
/// estimate gives `Prepared::Refused`, with the challenger's USDC balance. The vote rejects a challenge that names a
/// rule set other than the current one (`RulesChanged`). The vote also rejects a challenge when the bond is above the
/// challenge's `maxBond` (`BondAboveMax`).
/// Error cases:
/// - A read or the approval fails. An approval that every provider rejects gives `Prepared::ApprovalRefused` instead.
/// - The approval cannot be stored (`nonces::Unsaved`).
pub(crate) async fn prepare(
    chain: &impl VoteChain,
    (at, sent): (BlockRef, &mut u64),
    (vote, account, keeper): (Address, &Account, &mut Keeper<'_>),
    (checkpoint, suspect): (CheckpointId, &Suspect),
) -> anyhow::Result<Prepared> {
    let rules = suspect.rules_version;
    if !final_terms(chain, vote, suspect).await? {
        return Ok(Prepared::Changed(Unheld::Unfinal { version: rules }));
    }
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
    let call = challenge_call(checkpoint, &suspect.named(), (rules, bond));
    let estimate = chain.estimate(account.address, vote, call.into()).await?;
    let (latest, time) = chain.agreed().await?;
    if let Some(why) = still_holds(chain, (latest, time), vote, (checkpoint, suspect, bond)).await? {
        return Ok(Prepared::Changed(why));
    }
    if estimate.is_none() {
        let balance = view(chain, at, usdc, balanceOfCall { account: account.address }).await?;
        return Ok(Prepared::Refused { balance, bond });
    }
    let challenges = view(chain, latest, vote, challengeCountCall {}).await?;
    Ok(Prepared::Ready { challenges: u64::try_from(challenges).context("a challenge count past u64")?, bond })
}

/// Returns the first difference between the agreed block `latest` and what a challenge of `suspect`'s quote names, or
/// `None` when there is none. The challenge names the checkpoint `checkpoint` and the rule set that judged the quote.
/// It pays at most `max_bond`. The checkpoint must also be inside its challenge window at `time`, the latest block's
/// time in seconds. The watcher sends a challenge, and sends it again, only while this returns `None`.
/// Error cases:
/// - A read fails.
/// - The current rule set's version does not fit a `u64`.
pub(crate) async fn still_holds(
    chain: &impl AvailabilityChain,
    (latest, time): (BlockRef, u64),
    vote: Address,
    (checkpoint, suspect, max_bond): (CheckpointId, &Suspect, U256),
) -> anyhow::Result<Option<Unheld>> {
    // The vote rejects a challenge whose rule set version is not current when it lands (`RulesChanged`). The vote also
    // rejects a challenge whose bond is above its `maxBond` (`BondAboveMax`). Those two checks therefore only spare a
    // challenge that would revert.
    let current = rules(chain, latest, vote).await?;
    let judged = suspect.rules_version;
    if current.version != judged {
        return Ok(Some(Unheld::Rules { current: current.version, judged }));
    }
    // The vote checks the version alone. A reorganisation can put other terms under the same version, and the voters
    // would then judge the quote by those terms.
    if !suspect.same_terms(&current) {
        return Ok(Some(Unheld::Terms { version: judged }));
    }
    // The vote accepts a challenge in whichever checkpoint the store holds at the seq. This read keeps the challenge
    // in the checkpoint that the judge agreed.
    let store = checkpoint_store(chain);
    let stored = view(chain, latest, store, checkpointAtCall { seq: checkpoint.seq }).await?;
    if (stored.root, stored.prefix) != (checkpoint.root, checkpoint.prefix) {
        return Ok(Some(Unheld::Checkpoint { seq: checkpoint.seq }));
    }
    // The vote rejects a challenge of a checkpoint past its window. A challenge sent again after the window closes
    // would only revert, and hold every later challenge behind its nonce.
    let payable = view(chain, latest, store, payableFromCall { seq: checkpoint.seq }).await?;
    if payable <= U256::from(time) {
        return Ok(Some(Unheld::Settled { seq: checkpoint.seq }));
    }
    let escrow = view(chain, latest, vote, escrowCall {}).await?;
    let bond = view(chain, latest, escrow, bondOfCall { kind: PRICE }).await?;
    if bond > max_bond {
        return Ok(Some(Unheld::Bond { bond, max_bond }));
    }
    Ok(None)
}

/// Returns whether the chain's final block holds the rule set that judged `suspect`'s quote, with the same window and
/// tolerance. Returns false while the chain has no final block, and while the final block holds only older rule sets.
/// Error cases:
/// - A read fails.
async fn final_terms(chain: &impl VoteChain, vote: Address, suspect: &Suspect) -> anyhow::Result<bool> {
    let Some(at) = chain.finalized().await? else { return Ok(false) };
    let judged = suspect.rules_version;
    if view(chain, at, vote, rulesVersionCall {}).await? < U256::from(judged) {
        return Ok(false);
    }
    let terms = view(chain, at, vote, rulesOfCall { version: U256::from(judged) }).await?;
    Ok(suspect.same_terms(&Rules { version: judged, window_secs: terms.window, tolerance_bps: terms.toleranceBps }))
}

/// Returns the most that the stored challenge `sent` pays as its bond, as its call names it. Returns `None` for a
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

/// Sends the challenge of `suspect`'s quote in the checkpoint `checkpoint`, from `account` to `vote`. The challenge
/// names the rule set that judged the quote, and pays at most `bond`. It goes at the nonce voted at `at`, plus the
/// calls that `sent` counts as gone out since. `sent` counts this challenge once it goes out. `keeper` stores the
/// challenge before it is sent. A revert reports the difference between the latest block and what the challenge names,
/// where `still_holds` finds one.
/// Error cases:
/// - The challenge fails before it goes out, other than by every provider rejecting its broadcast or none answering.
///   That includes a challenge that cannot be stored (`nonces::Unsaved`).
pub(crate) async fn send_challenge(
    chain: &impl VoteChain,
    (at, sent): (BlockRef, &mut u64),
    (vote, account, keeper): (Address, &Account, &mut Keeper<'_>),
    (checkpoint, suspect, bond): (CheckpointId, &Suspect, U256),
) -> anyhow::Result<Opened> {
    let rules = suspect.rules_version;
    let call = challenge_call(checkpoint, &suspect.named(), (rules, bond));
    let what = (Kind::Challenge, checkpoint, rules);
    Ok(match send(chain, (at, sent), (account, keeper), what, vote, call).await {
        Ok(()) => Opened::Landed,
        Err(Failed::Sent(e)) if e.is::<Refusal>() => {
            let unheld = match chain.agreed().await {
                Ok(latest) => still_holds(chain, latest, vote, (checkpoint, suspect, bond)).await.ok().flatten(),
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

/// Sends `input` to `to` from `account`, at the nonce voted at `at` plus `sent`. The transaction is signed, then stored
/// by `keeper` as the transaction of `kind` for its quote, in the checkpoint `checkpoint` under rule set `rules`. Only
/// then is it sent. It is released only when every provider rejects it. It is counted in `sent` once it goes out,
/// whether it then lands or not. Once it goes out, it is also marked as needing no further counting. The caller counts
/// a challenge that landed or went out, and a reverted challenge counts nothing.
/// Error cases:
/// - The same cases as `call_counted`'s.
/// - The transaction cannot be stored (`nonces::Unsaved`). Nothing is then sent.
/// - What happened to the transaction cannot be stored (`nonces::Unsaved`).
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
        // A transaction that every provider rejected holds no nonce.
        Err(Failed::Unsent(e)) if e.is::<BroadcastRefused>() => keeper.nonces.forget(hash),
        Err(Failed::Unsent(_)) => Ok(()),
    };
    noted.map_err(|e| Failed::Unsent(e.context("keeping what became of the transaction")))?;
    outcome
}

/// Returns the address of the checkpoint store of `chain`'s vault, whose checkpoints the vote judges.
fn checkpoint_store(chain: &impl AvailabilityChain) -> Address {
    crate::checkpoints::store::address(engine_core::types::AccountId(chain.vault().into()))
}

/// Returns the quote `named` in the form in which the contract names it.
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

/// Returns the answer to the view `call` to `to`, voted at the agreed block `at`.
/// Error cases:
/// - No quorum answers, or the answer does not decode.
async fn view<C: SolCall>(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    to: Address,
    call: C,
) -> anyhow::Result<C::Return> {
    let out = chain.view(at, "price_vote", to, call.abi_encode().into()).await?;
    C::abi_decode_returns(&out).context("decoding a price vote read")
}
