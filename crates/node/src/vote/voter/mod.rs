//! The voter's loop. Each poll scans the checked copy's listings on, within a bound (`scan`), then reads the vote at
//! one agreed block and follows every challenge from its opening to its end: while the commit window is open it
//! decides from the checked copy and commits, or abstains where it cannot read, committing nothing (`commit`); from
//! the moment its commitment lands until its reveal does, it pages Critical `vote_unrevealed` once less than a quarter
//! of the reveal window is left, by the last block time read, or before any this run by the host's clock, from the
//! deadline it keeps; in the reveal window it reveals the kept answer made for that challenge; once the reveal window
//! has ended it resolves the challenge, voted in or not, or closes it as soon as its checkpoint no longer stands, so no
//! hold on the vault's withdrawals waits for another caller (`ending`); once a challenge it committed to has ended, it
//! settles its own commitment, releasing its reserved stake; and once a resolution pays it, it settles each other
//! commitment whose slash pays into its pool, then claims, again whenever its share grows, following the challenge
//! until nothing is left to do there and that is final (`retire`). A claim credits its USDC share in the bond escrow,
//! which each poll pays out to the voter's account (`payout`). A step that fails warns `vote_failed` and is tried at
//! the next poll; a commitment the chain refuses is not sent again once a fresh read shows its window closed or the
//! voter without weight, and a resolution, close or settlement that reverts because another caller's landed first is
//! done (`refusals`). The store is bound to one vote contract on one chain (`store`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::utils::format_ether;
use alloy::primitives::{Address, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::config::VenuesSection;
use crate::custody::BlockRef;
use crate::vote::chain::{
    CLOSED, OPEN, RESOLVED, Rules, Terms, VoteChain, challengeCountCall, challengeOfCall, closeCall, escrowCall, read,
    resolveCall, storeCall, termsCall, voteOfCall,
};
use crate::vote::config::{VoterSection, load_venues};
use crate::vote::copy::Catalog;
use crate::vote::sources::Sources;
use crate::vote::store::{Deployment, State, Store, Unrevealed};
use crate::watch::availability::{Account, Failed};
use crate::watch::nonces::sender::Sender;

mod commit;
mod ending;
use self::ending::Settling;
mod episodes;
use self::episodes::Step;
mod payout;
mod refusals;
mod retire;
mod scan;

/// The most new challenges one poll starts to follow.
const READS_PER_POLL: u64 = 64;
/// The most resolutions, closes and settlements one poll sends.
const SENDS_PER_POLL: usize = 16;
/// How long a call is waited for.
const LAND_WAIT: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(60) };
/// How often the account's balance is read while it is not low.
const BALANCE_EVERY: Duration = Duration::from_secs(600);
/// The file in `<data_dir>/vote` that stores the voter's signed transactions until the chain passes their nonces.
const NONCES: &str = "nonces.json";

/// What one poll reads at and has sent: the agreed block and its time, the calls that went out since that block, each
/// taking a nonce, how many more resolutions, closes and settlements it may send, and the final block, once read.
struct Poll {
    at: BlockRef,
    time: u64,
    sent: u64,
    budget: usize,
    finalized: Option<Option<BlockRef>>,
}

/// The voter.
pub(crate) struct Voter<C> {
    chain: C,
    contract: Address,
    /// The voter's account, and the transactions it signed that may still hold a nonce (`<data_dir>/vote/nonces.json`).
    sender: Sender,
    min_balance: U256,
    copy: PathBuf,
    store: Store,
    state: State,
    saved: State,
    catalog: Catalog,
    /// The most bytes of the copy one poll scans.
    scan_budget: u64,
    venues: VenuesSection,
    sources: Sources,
    terms: Option<Terms>,
    /// The vote's checkpoint store and bond escrow, each read once.
    checkpoints: Option<Address>,
    escrow: Option<Address>,
    rules: BTreeMap<u64, Rules>,
    /// The polls in a row the chain refused each challenge's resolution or close, which another caller sending it
    /// first explains until it has lasted `ending::REFUSALS` polls.
    refusals: BTreeMap<u64, u32>,
    /// Each resolved challenge's committed voters, and how many have been looked at for settlement.
    settling: BTreeMap<u64, Settling>,
    /// The failing steps, each a `vote_failed` episode, and those that have succeeded in this run since they last
    /// failed: a step in neither ends, as it first succeeds, any episode an earlier run left open.
    failing: BTreeSet<(Option<u64>, Step)>,
    healthy: BTreeSet<(Option<u64>, Step)>,
    /// The agreed block time last read and when, which the unrevealed check counts from while the chain does not read.
    clock: Option<(u64, Instant)>,
    low: bool,
    balance_read: Option<Instant>,
}

impl<C: VoteChain> Voter<C> {
    /// The voter of `section`, sending from `account` through `chain`, keeping its store under `<data_dir>/vote` and
    /// reading the copy in `<data_dir>/copy`.
    /// Error cases:
    /// - the node config's venues do not load, a source's key does not read, or the store cannot be opened or read
    pub(crate) fn open(section: &VoterSection, data_dir: &Path, account: Account, chain: C) -> anyhow::Result<Self> {
        let venues = load_venues(&section.node_config).context("vote.node_config")?;
        let sources = Sources::open(&section.sources)?;
        let dir = data_dir.join("vote");
        let store = Store::open(&dir)?;
        let deployment =
            Deployment { chain_id: account.chain_id(), contract: section.contract, account: Some(account.address) };
        let state = store.state(deployment)?;
        let catalog = store.catalog();
        let named = ("the voter", "vote_held");
        let sender = Sender::open(account, (&dir, NONCES), named, (deployment.chain_id, section.contract))?;
        Ok(Self {
            chain,
            contract: section.contract,
            sender,
            min_balance: section.min_balance,
            copy: data_dir.join("copy"),
            store,
            saved: state.clone(),
            state,
            catalog,
            scan_budget: scan::SCAN_BYTES,
            venues,
            sources,
            terms: None,
            checkpoints: None,
            escrow: None,
            rules: BTreeMap::new(),
            refusals: BTreeMap::new(),
            settling: BTreeMap::new(),
            failing: BTreeSet::new(),
            healthy: BTreeSet::new(),
            clock: None,
            low: true,
            balance_read: None,
        })
    }

    /// One poll, then the unrevealed commitments' check, which runs whether or not the chain read.
    pub(crate) async fn step(&mut self) {
        match self.poll().await {
            Ok(()) => self.succeeded(None, Step::Read),
            Err(e) => self.failed(None, Step::Read, &e),
        }
        self.page_unrevealed();
    }

    /// Reads the vote at an agreed block and follows each challenge.
    /// Error cases:
    /// - the block, the terms or the challenge count has no quorum, or the progress cannot be kept
    async fn poll(&mut self) -> anyhow::Result<()> {
        let (at, time) = self.chain.agreed().await?;
        self.clock = Some((time, Instant::now()));
        let terms = match &self.terms {
            Some(terms) => terms.clone(),
            None => self.terms.insert(read(&self.chain, at, self.contract, termsCall {}).await?).clone(),
        };
        if self.checkpoints.is_none() {
            self.checkpoints = Some(read(&self.chain, at, self.contract, storeCall {}).await?);
        }
        if self.escrow.is_none() {
            self.escrow = Some(read(&self.chain, at, self.contract, escrowCall {}).await?);
        }
        // While a transaction the voter signed may still be pending, this poll sends nothing new (`Held`).
        if self.sender.tend(&self.chain, (at, time)).await? {
            debug!("a transaction the voter signed may still be pending: it sends nothing new this poll");
        }
        let count = read(&self.chain, at, self.contract, challengeCountCall {}).await?;
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        let last = count.min(self.state.next.saturating_add(READS_PER_POLL - 1));
        if last >= self.state.next {
            self.state.tracked.extend(self.state.next..=last);
            self.state.next = last + 1;
        }
        self.scan_copy().await;
        let mut poll = Poll { at, time, sent: 0, budget: SENDS_PER_POLL, finalized: None };
        // One challenge that does not read holds up none of the others.
        for id in self.state.tracked.clone() {
            match self.follow(&mut poll, &terms, id).await {
                Ok(()) => self.succeeded(Some(id), Step::Read),
                Err(e) => self.failed(Some(id), Step::Read, &e),
            }
        }
        self.pay_out(&mut poll).await;
        self.keep_state()?;
        self.check_balance(at).await;
        Ok(())
    }

    /// Acts on challenge `id` as `poll` reads it: commits, reveals, resolves or closes it, settles and claims, or stops
    /// following it once it needs nothing more of the voter.
    /// Error cases:
    /// - the challenge, the voter's commitment or the challenge's checkpoint does not read
    async fn follow(&mut self, poll: &mut Poll, terms: &Terms, id: u64) -> anyhow::Result<()> {
        let us = self.sender.account.address;
        let challenge = read(&self.chain, poll.at, self.contract, challengeOfCall { id: U256::from(id) }).await?;
        let vote = read(&self.chain, poll.at, self.contract, voteOfCall { id: U256::from(id), voter: us }).await?;
        let (opening, time) = (&challenge.opening, poll.time);
        let committed = !vote.counted.is_zero();
        let unrevealed = committed && vote.answer == 0;
        if unrevealed && opening.status == OPEN && time < opening.revealEnds {
            self.state.unrevealed.insert(id, Unrevealed::of(opening, terms));
        } else if self.state.unrevealed.contains_key(&id) {
            // A challenge closed because another dispute struck its checkpoint slashes no one.
            self.close_unrevealed(id, unrevealed && opening.status != CLOSED);
        }
        if opening.status == OPEN {
            // A resolution a reorganisation undid is looked at again from its first committed voter once it is redone.
            self.settling.remove(&id);
        }
        let standing = opening.status != OPEN || self.standing(poll.at, &challenge).await?;
        match opening.status {
            OPEN if !standing => {
                self.end(poll, id, Step::Close, closeCall { id: U256::from(id) }.abi_encode().into()).await
            }
            OPEN if time < opening.commitEnds => {
                if !committed {
                    self.commit(poll, terms, id, &challenge).await;
                }
            }
            OPEN if time < opening.revealEnds => {
                if unrevealed {
                    self.reveal(poll, id, &challenge, &vote).await;
                }
            }
            OPEN => self.end(poll, id, Step::Resolve, resolveCall { id: U256::from(id) }.abi_encode().into()).await,
            RESOLVED | CLOSED => self.wind_up(poll, id, (&challenge, &vote)).await?,
            _ => {}
        }
        Ok(())
    }

    /// Returns whether `poll` may send another resolution, close or settlement. The poll may while its budget lasts. It
    /// may not while a transaction that the voter signed may still be pending.
    fn may_send(&self, poll: &Poll) -> bool {
        poll.budget > 0 && self.sender.pending().is_none()
    }

    /// Sends the vote contract `input` from the voter's account, at the nonce `poll` has reached, and waits for it to land.
    /// Error cases:
    /// - as `send_to`'s
    async fn send(&mut self, poll: &mut Poll, input: Bytes) -> anyhow::Result<()> {
        self.send_to(poll, self.contract, input).await
    }

    /// Keeps the followed challenges, the next id and the reveal deadlines, when they moved since last kept.
    /// Error cases:
    /// - the state cannot be written
    fn keep_state(&mut self) -> anyhow::Result<()> {
        if self.state != self.saved {
            self.store.save_state(&self.state)?;
            self.saved = self.state.clone();
        }
        Ok(())
    }

    /// `send`, to the contract `to`, through the voter's stored transactions (`Sender::call`). A call that landed or
    /// reverted takes its nonce, and the poll's next call is signed above it. A call not seen to land may still be
    /// pending, and it holds back every later call until the chain passes its nonce.
    /// Error cases:
    /// - as `Sender::call`'s, `Held` among them while a transaction the voter signed may still be pending
    async fn send_to(&mut self, poll: &mut Poll, to: Address, input: Bytes) -> anyhow::Result<()> {
        let called = self.sender.call(&self.chain, (poll.at, poll.sent), to, input, LAND_WAIT).await;
        if !matches!(called, Err(Failed::Unsent(_))) {
            poll.sent += 1;
        }
        called.map(|_| ()).map_err(Failed::into_error)
    }

    /// Reads the account's balance when due, at every poll while low, and warns while it is below the minimum.
    async fn check_balance(&mut self, at: BlockRef) {
        if !self.low && self.balance_read.is_some_and(|read| read.elapsed() < BALANCE_EVERY) {
            return;
        }
        let account = self.sender.account.address;
        let balance = match self.chain.balance(at, account).await {
            Ok(balance) => balance,
            Err(e) => {
                debug!("the voter's balance could not be read: {e:#}");
                return;
            }
        };
        self.balance_read = Some(Instant::now());
        let ether = format_ether(balance);
        if balance < self.min_balance {
            self.low = true;
            let minimum = format_ether(self.min_balance);
            warn!(alert = "vote_balance_low", %account, "the voter holds {ether} ETH, below {minimum}: a vote it cannot pay gas for fails");
        } else if std::mem::take(&mut self.low) {
            info!(alert_resolved = "vote_balance_low", %account, "the voter holds {ether} ETH");
        }
    }
}
